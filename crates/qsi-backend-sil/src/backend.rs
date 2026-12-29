// e200 fork only. Not an upstream QEMU file.

//! [`SilBackend`]: the HAL traits on one `qsi-client` connection.
//!
//! | HAL operation | Protocol v2 | Fidelity (plan Phase 6) |
//! | --- | --- | --- |
//! | [`DigitalIo::drive`] / [`DigitalIo::release`] | `DRIVE` strong, weak, release | edge-resolved, fault-coupled, at board nets |
//! | [`DigitalIo::sample`] | `SAMPLE` | the node as resolved by the board model |
//! | [`DigitalIo::schedule`] | `DRIVE` with `t` | exact virtual time |
//! | [`DigitalIo::take_edges`] | `OBSERVE`, `EDGE_BATCH` | edge-resolved |
//! | [`AnalogIo::drive_voltage`] | `DRIVE` analog | ideal source, no impedance |
//! | [`AnalogIo::measure`] | `SAMPLE` with `adc` | ideal converter |
//! | [`AnalogIo::waveform`], [`PwmIo::generate`] | `WAVE` | played by the bridge's virtual timer |
//! | [`PwmIo::measure_pwm`] | `CONTINUE` + `OBSERVE` | edge-resolved; lockstep only |
//! | [`PwmIo::configure_peripheral`] | none | unsupported (`PWM_CONFIG`) |
//! | [`SilBackend::fault`] | `FAULT` | net faults |
//!
//! The board's fidelity limits apply: ideal drivers within a class, no
//! rise time, thresholds at 35 % / 65 % of the I/O supply, and pads a
//! peripheral owns read as `periph`.

use crate::convert::{client_error, observations, pad_state};
use crate::inventory;
use qsi_capture::{measure_channel, CaptureEvent};
use qsi_client::{Address, Client, Event, FaultKind, Hello, Observe};
use qsi_hal::{
    AnalogIo, AnalogMeasurement, BackendInfo, Capability, CapabilitySet, DigitalDrive, DigitalIo,
    DigitalLevel, Edge, EndpointKind, HalError, LabBackend, Microvolts, Nanos, Observation, Owner,
    PadState, Pin, PwmIo, PwmMeasurement, PwmSignal, ResourceTable, SessionMode, Signal,
    SignalName, SimTime, Transition, Waveform, When,
};
use qsi_protocol::{Drive, Wave, WaveShape};
use std::collections::VecDeque;
use std::time::Duration;

/// How to reach the bridge and what to say in `HELLO`.
#[derive(Clone, Debug)]
pub struct SilConfig {
    /// Where QEMU listens for the harness.
    pub socket: Address,
    /// The `HELLO` to send.
    pub hello: Hello,
    /// Host time to wait for the socket to appear (a connection timeout,
    /// not a stimulus).
    pub connect_timeout: Duration,
    /// Host time to wait for any one reply before giving up.
    pub reply_timeout: Duration,
}

impl SilConfig {
    /// A lockstep session with this quantum.
    ///
    /// ```
    /// use qsi_backend_sil::SilConfig;
    /// use qsi_hal::Nanos;
    /// use qsi_client::Address;
    /// let qemu: Address = "tcp:127.0.0.1:5744".parse().unwrap();
    /// let c = SilConfig::lockstep(qemu, Nanos::from_ms(1));
    /// assert_eq!(c.hello.quantum_ns, Some(1_000_000));
    /// ```
    pub fn lockstep(socket: impl Into<Address>, quantum: Nanos) -> Self {
        Self {
            socket: socket.into(),
            hello: Hello::lockstep(quantum.as_ns()),
            connect_timeout: Duration::from_secs(5),
            reply_timeout: Duration::from_secs(30),
        }
    }

    /// A free-running session.
    ///
    /// ```
    /// let qemu: qsi_client::Address = "tcp:127.0.0.1:5744".parse().unwrap();
    /// let c = qsi_backend_sil::SilConfig::free(qemu);
    /// assert_eq!(c.hello.mode.as_deref(), Some("free"));
    /// ```
    pub fn free(socket: impl Into<Address>) -> Self {
        Self {
            socket: socket.into(),
            hello: Hello::default(),
            connect_timeout: Duration::from_secs(5),
            reply_timeout: Duration::from_secs(30),
        }
    }
}

/// The SIL backend: one harness connection, its inventory, its resource
/// table and the observations received so far.
pub struct SilBackend {
    client: Client,
    info: BackendInfo,
    caps: CapabilitySet,
    table: ResourceTable,
    log: VecDeque<Observation>,
    now: SimTime,
}

impl SilBackend {
    /// The underlying client, for operations the HAL does not cover.
    /// Drives sent through it bypass the resource table.
    pub fn client(&mut self) -> &mut Client {
        &mut self.client
    }

    /// The resource table.
    pub fn resources(&self) -> &ResourceTable {
        &self.table
    }

    /// Inject a net fault at `when`. A fault overrides drivers the way a
    /// fixture does, so it needs no claim. `analog_mv` is required by
    /// [`FaultKind::AnalogOutOfRange`] only.
    ///
    /// # Errors
    ///
    /// [`HalError::Unsupported`] without the `fault` feature (or without
    /// a deferred queue for a timed fault), and bridge refusals.
    pub async fn fault(
        &mut self,
        signal: &Signal,
        kind: FaultKind,
        analog_mv: Option<i64>,
        when: When,
    ) -> Result<(), HalError> {
        self.caps.require(Capability::FaultInject)?;
        if when != When::Now {
            self.caps.require(Capability::FaultSchedule)?;
        }
        self.flush_releases().await?;
        let reply = self
            .client
            .fault(&signal.endpoint, kind, analog_mv, ns(when))
            .await
            .map_err(client_error)?;
        self.note_t(reply.t);
        self.collect();
        Ok(())
    }

    /// Inject a fault at `when` and schedule its release (`none`) after
    /// `duration`, both in virtual time.
    ///
    /// # Errors
    ///
    /// As [`SilBackend::fault`]; [`HalError::InvalidArgument`] for
    /// [`When::Now`] in a free-running session, where the start time is
    /// not known exactly.
    pub async fn fault_for(
        &mut self,
        signal: &Signal,
        kind: FaultKind,
        analog_mv: Option<i64>,
        when: When,
        duration: Nanos,
    ) -> Result<(), HalError> {
        let start = match when {
            When::At(t) => t,
            When::Now if self.info.mode == SessionMode::Lockstep => self.now,
            When::Now => {
                return Err(HalError::InvalidArgument(
                    "a fault duration needs an absolute start time in a free-running session"
                        .into(),
                ))
            }
        };
        let end = start.after(duration)?;
        self.fault(signal, kind, analog_mv, when).await?;
        self.fault(signal, FaultKind::None, None, When::At(end))
            .await
    }

    /// Send the electrical release of pins dropped while driven.
    async fn flush_releases(&mut self) -> Result<(), HalError> {
        for signal in self.table.take_released() {
            let drive = match signal.kind {
                EndpointKind::Button => Drive::Raw(0),
                _ => Drive::Release,
            };
            let reply = self
                .client
                .drive(&signal.endpoint, drive, None)
                .await
                .map_err(client_error)?;
            self.note_t(reply.t);
        }
        Ok(())
    }

    /// Move buffered client events into the observation log.
    fn collect(&mut self) {
        for event in self.client.drain_pending() {
            let (obs, t) = observations(event);
            self.note_t(t);
            self.log.extend(obs);
        }
    }

    fn note_t(&mut self, t: Option<i64>) {
        if let Some(t) = t {
            if t > self.now.as_ns() {
                self.now = SimTime::from_ns(t);
            }
        }
    }

    fn wire_drive(signal: &Signal, drive: DigitalDrive) -> Result<Drive, HalError> {
        let level = |l: DigitalLevel| l.bit();
        match signal.kind {
            EndpointKind::Button => match drive {
                DigitalDrive::PushPull(l) => Ok(Drive::Raw(i64::from(level(l)))),
                DigitalDrive::Release => Ok(Drive::Raw(0)),
                DigitalDrive::OpenDrainLow | DigitalDrive::Weak(_) => Err(HalError::NotDrivable {
                    signal: signal.to_string(),
                    reason: "a button is pressed (high) or released (low or release)".into(),
                }),
            },
            EndpointKind::Potentiometer => Err(HalError::NotDrivable {
                signal: signal.to_string(),
                reason: "a potentiometer takes its travel (0 to 4095), not a logic level".into(),
            }),
            EndpointKind::Led | EndpointKind::Part { .. } => Err(HalError::NotDrivable {
                signal: signal.to_string(),
                reason: "the bridge does not take drives on this part".into(),
            }),
            _ => Ok(match drive {
                DigitalDrive::PushPull(l) => Drive::Strong(level(l)),
                DigitalDrive::Weak(l) => Drive::Weak(level(l)),
                DigitalDrive::OpenDrainLow => Drive::Strong(0),
                DigitalDrive::Release => Drive::Release,
            }),
        }
    }

    fn check_net_pin(&self, pin: &Pin) -> Result<(), HalError> {
        self.table.check(pin)?;
        match pin.signal().kind {
            EndpointKind::Net | EndpointKind::Pad | EndpointKind::Connector { .. } => Ok(()),
            _ => Err(HalError::NotDrivable {
                signal: pin.signal().to_string(),
                reason: "analog stimuli go onto board nets and signal connector pins".into(),
            }),
        }
    }

    async fn sample_raw(&mut self, signal: &Signal) -> Result<Observe, HalError> {
        self.caps.require(Capability::DigitalSample)?;
        self.flush_releases().await?;
        let obs = self
            .client
            .sample(&signal.endpoint)
            .await
            .map_err(client_error)?;
        self.note_t(Some(obs.t));
        self.collect();
        Ok(obs)
    }

    async fn wave(
        &mut self,
        pin: &Pin,
        shape: WaveShape,
        release: bool,
        when: When,
    ) -> Result<(), HalError> {
        self.flush_releases().await?;
        let reply = self
            .client
            .wave(&pin.signal().endpoint, &Wave { shape, release }, ns(when))
            .await
            .map_err(client_error)?;
        pin.set_driven(true);
        self.note_t(reply.t);
        self.collect();
        Ok(())
    }
}

fn ns(when: When) -> Option<i64> {
    when.time().map(SimTime::as_ns)
}

impl LabBackend for SilBackend {
    type Config = SilConfig;

    async fn connect(config: SilConfig) -> Result<Self, HalError> {
        let mut client =
            Client::connect_timeout(&config.socket, config.connect_timeout, config.reply_timeout)
                .await
                .map_err(client_error)?;
        let inv = client.hello(config.hello).await.map_err(client_error)?;
        let info = inventory::info(&inv.ready);
        let caps = inventory::capabilities(&inv.ready);
        let now = match client.last_sync() {
            Some(Event::Sync { t, .. }) => SimTime::from_ns(*t),
            _ => SimTime::ZERO,
        };
        let mut backend = Self {
            client,
            info,
            caps,
            table: ResourceTable::new(),
            log: VecDeque::new(),
            now,
        };
        backend.collect();
        Ok(backend)
    }

    fn info(&self) -> &BackendInfo {
        &self.info
    }

    fn capabilities(&self) -> &CapabilitySet {
        &self.caps
    }

    fn resolve(&self, name: &SignalName) -> Result<Signal, HalError> {
        let inv = self
            .client
            .inventory()
            .ok_or_else(|| HalError::Unexpected("no READY inventory".into()))?;
        inventory::resolve(inv, name)
    }

    fn pads(&self) -> Vec<Signal> {
        self.client
            .inventory()
            .map(inventory::pads)
            .unwrap_or_default()
    }

    fn owner(&self, label: &str) -> Owner {
        self.table.owner(label)
    }

    fn claim(&self, owner: &Owner, signal: &Signal) -> Result<Pin, HalError> {
        self.table.claim(owner, signal.clone())
    }

    async fn reset(&mut self) -> Result<SimTime, HalError> {
        self.caps.require(Capability::Reset)?;
        // Pins dropped before the reset need no release: RESET lets go of
        // every harness stimulus.
        drop(self.table.take_released());
        let reply = self.client.reset_plant().await.map_err(client_error)?;
        if reply.kind != "RESET_DONE" {
            return Err(HalError::Unexpected(format!(
                "expected RESET_DONE, got {}",
                reply.kind
            )));
        }
        let t = reply.t.unwrap_or(self.now.as_ns());
        self.note_t(Some(t));
        self.collect();
        self.log.push_back(Observation::Reset {
            t: SimTime::from_ns(t),
            cause: reply.str("cause").unwrap_or("harness").to_string(),
        });
        Ok(SimTime::from_ns(t))
    }

    fn now(&self) -> SimTime {
        self.now
    }

    async fn synchronize(&mut self, until: Option<SimTime>) -> Result<SimTime, HalError> {
        self.caps.require(Capability::Lockstep)?;
        self.flush_releases().await?;
        let sync = self
            .client
            .step(until.map(SimTime::as_ns))
            .await
            .map_err(client_error)?;
        self.collect();
        match sync {
            Event::Sync {
                t, stopped: None, ..
            } => {
                self.note_t(Some(t));
                Ok(self.now)
            }
            Event::Sync {
                t,
                stopped: Some(state),
                ..
            } => {
                self.note_t(Some(t));
                Err(HalError::Unexpected(format!(
                    "the machine stopped ({state}) before the boundary"
                )))
            }
            _ => Err(HalError::Unexpected("CONTINUE ended without SYNC".into())),
        }
    }

    fn observe(&mut self) -> Vec<Observation> {
        self.collect();
        self.log.drain(..).collect()
    }
}

impl DigitalIo for SilBackend {
    async fn drive(&mut self, pin: &Pin, drive: DigitalDrive, when: When) -> Result<(), HalError> {
        self.table.check(pin)?;
        self.caps.require(Capability::DigitalDrive)?;
        if when != When::Now {
            self.caps.require(Capability::DigitalSchedule)?;
        }
        let wire = Self::wire_drive(pin.signal(), drive)?;
        self.flush_releases().await?;
        let reply = self
            .client
            .drive(&pin.signal().endpoint, wire, ns(when))
            .await
            .map_err(client_error)?;
        pin.set_driven(!matches!(drive, DigitalDrive::Release));
        self.note_t(reply.t);
        self.collect();
        Ok(())
    }

    async fn release(&mut self, pin: &Pin, when: When) -> Result<(), HalError> {
        self.drive(pin, DigitalDrive::Release, when).await
    }

    async fn sample(&mut self, signal: &Signal) -> Result<PadState, HalError> {
        let obs = self.sample_raw(signal).await?;
        let owner = self.table.holder(&signal.physical()).map(|o| o.to_string());
        Ok(pad_state(&obs, signal, owner))
    }

    async fn schedule(&mut self, pin: &Pin, transitions: &[Transition]) -> Result<(), HalError> {
        Transition::check_order(transitions)?;
        let max = self.info.max_deferred as usize;
        if transitions.len() > max {
            return Err(HalError::OutOfRange {
                what: "scheduled transitions".into(),
                value: i64::try_from(transitions.len()).unwrap_or(i64::MAX),
                min: 0,
                max: i64::from(self.info.max_deferred),
            });
        }
        for tr in transitions {
            self.drive(pin, tr.drive, When::At(tr.at)).await?;
        }
        Ok(())
    }

    fn take_edges(&mut self, signal: &Signal) -> Vec<Edge> {
        self.collect();
        let mut taken = Vec::new();
        self.log.retain(|o| match o {
            Observation::Edge(e)
                if e.endpoint == signal.endpoint
                    || signal.net.as_ref().is_some_and(|n| e.is_on(n)) =>
            {
                taken.push(e.clone());
                false
            }
            _ => true,
        });
        taken
    }
}

impl AnalogIo for SilBackend {
    async fn drive_voltage(
        &mut self,
        pin: &Pin,
        voltage: Microvolts,
        when: When,
    ) -> Result<(), HalError> {
        self.check_net_pin(pin)?;
        self.caps.require(Capability::AnalogDrive)?;
        if when != When::Now {
            self.caps.require(Capability::DigitalSchedule)?;
        }
        let io = self.info.io_supply.get();
        if voltage.get() < 0 || voltage.get() > io {
            return Err(HalError::OutOfRange {
                what: "analog drive in uV (use the analog_out_of_range fault beyond)".into(),
                value: voltage.get(),
                min: 0,
                max: io,
            });
        }
        self.flush_releases().await?;
        let reply = self
            .client
            .drive(&pin.signal().endpoint, Drive::Analog(voltage), ns(when))
            .await
            .map_err(client_error)?;
        pin.set_driven(true);
        self.note_t(reply.t);
        self.collect();
        Ok(())
    }

    async fn measure(&mut self, signal: &Signal) -> Result<AnalogMeasurement, HalError> {
        self.caps.require(Capability::AnalogMeasure)?;
        let obs = self.sample_raw(signal).await?;
        let state = pad_state(&obs, signal, None);
        Ok(AnalogMeasurement {
            t: state.t,
            voltage: state.voltage,
            value: state.value,
            adc: state.adc,
        })
    }

    async fn waveform(
        &mut self,
        pin: &Pin,
        wave: &Waveform,
        release_at_end: bool,
        when: When,
    ) -> Result<(), HalError> {
        self.check_net_pin(pin)?;
        self.caps.require(Capability::AnalogWaveform)?;
        wave.validate(self.info.io_supply)?;
        let shape = match *wave {
            Waveform::Sine {
                period,
                step,
                offset,
                amplitude,
                count: c,
            } => WaveShape::Sine {
                period_ns: period.as_ns(),
                step_ns: step.as_ns(),
                offset_uv: offset.get(),
                amplitude_uv: amplitude.get(),
                count: c,
            },
            Waveform::Triangle {
                period,
                step,
                offset,
                amplitude,
                count: c,
            } => WaveShape::Triangle {
                period_ns: period.as_ns(),
                step_ns: step.as_ns(),
                offset_uv: offset.get(),
                amplitude_uv: amplitude.get(),
                count: c,
            },
            Waveform::Sawtooth {
                period,
                step,
                offset,
                amplitude,
                count: c,
            } => WaveShape::Sawtooth {
                period_ns: period.as_ns(),
                step_ns: step.as_ns(),
                offset_uv: offset.get(),
                amplitude_uv: amplitude.get(),
                count: c,
            },
            Waveform::Ramp {
                from,
                to,
                duration,
                step,
            } => WaveShape::Ramp {
                from_uv: from.get(),
                to_uv: to.get(),
                duration_ns: duration.as_ns(),
                step_ns: step.as_ns(),
            },
        };
        self.wave(pin, shape, release_at_end, when).await
    }
}

impl PwmIo for SilBackend {
    async fn generate(
        &mut self,
        pin: &Pin,
        pwm: &PwmSignal,
        release_at_end: bool,
        when: When,
    ) -> Result<(), HalError> {
        self.check_net_pin(pin)?;
        self.caps.require(Capability::PwmGenerate)?;
        pwm.validate()?;
        let shape = WaveShape::Square {
            period_ns: pwm.period.as_ns(),
            high_ns: pwm.high.as_ns(),
            count: pwm.count,
        };
        self.wave(pin, shape, release_at_end, when).await
    }

    async fn measure_pwm(
        &mut self,
        signal: &Signal,
        until: SimTime,
    ) -> Result<PwmMeasurement, HalError> {
        self.caps.require(Capability::PwmMeasure)?;
        let from = self.now;
        self.synchronize(Some(until)).await?;
        let edges = self.take_edges(signal);
        // Reuse qsi-capture's measurement on the same OBSERVEs.
        let channel = signal.endpoint.clone();
        let events: Vec<CaptureEvent> = edges
            .iter()
            .filter(|e| e.t <= until)
            .map(|e| {
                CaptureEvent::from_observe(Observe {
                    seq: e.seq,
                    t: e.t.as_ns(),
                    id: channel.clone(),
                    value: e.value.as_str().to_string(),
                    net: None,
                    pad: None,
                    uv: e.voltage,
                    direction: None,
                    function: None,
                    cause: e.cause.clone(),
                    contention: false,
                    fault: None,
                    adc: Vec::new(),
                })
            })
            .collect();
        let m = measure_channel(&events, &channel);
        Ok(PwmMeasurement {
            from,
            to: until,
            rising: m.rising,
            falling: m.falling,
            period_ns: m.mean_period_ns(),
            duty: m.mean_duty(),
            frequency_hz: m.frequency_hz(),
            jitter_ns: m.period_jitter_ns(),
        })
    }

    async fn configure_peripheral(
        &mut self,
        _signal: &Signal,
        _pwm: &PwmSignal,
    ) -> Result<(), HalError> {
        self.caps.require(Capability::PwmPeripheral)?;
        // require() only succeeds once READY advertises a timer output
        // model, and protocol v2 has no message to configure one.
        Err(HalError::Unsupported {
            capability: Capability::PwmPeripheral,
            reason: "protocol v2 has no message to configure a timer PWM output".into(),
        })
    }
}
