//! Lockstep execution in virtual time, shared by scenarios, trace replay
//! and plant co-simulation.
//!
//! The harness never sleeps: every request carries the virtual time it
//! takes effect at, and the machine only runs inside a `RUN_UNTIL`.
//! Requests for a time inside the next quantum are sent before the
//! `RUN_UNTIL` that crosses it, so the simulator's queue holds at most
//! one quantum of them.

use qsi_capture::CaptureEvent;
use qsi_client::{Client, DigitalState, Endpoint, FaultKind, Hello, Wave};
use qsi_protocol::{Drive, Microvolts, Observe};
use std::collections::BTreeSet;
use tracing::debug;

/// One request a scenario or a replay applies to a signal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Digital drive.
    Digital {
        /// Signal name.
        pin: String,
        /// Level.
        state: DigitalState,
    },
    /// Raw drive of a button or potentiometer.
    Raw {
        /// Signal name.
        pin: String,
        /// Value.
        value: i64,
    },
    /// Analog drive.
    Analog {
        /// Signal name.
        pin: String,
        /// Voltage.
        uv: Microvolts,
    },
    /// Let go of a signal.
    Release {
        /// Signal name.
        pin: String,
    },
    /// Fault, or `FaultKind::None` to clear it.
    Fault {
        /// Signal name.
        pin: String,
        /// Fault.
        kind: FaultKind,
        /// Millivolts for `analog_out_of_range`.
        mv: Option<i64>,
    },
    /// Wave in virtual time.
    Wave {
        /// Signal name.
        pin: String,
        /// The schedule.
        wave: Wave,
    },
    /// `RESET`: at a boundary, never deferred.
    Reset,
}

impl Op {
    /// The signal this op acts on.
    pub fn pin(&self) -> Option<&str> {
        match self {
            Op::Digital { pin, .. }
            | Op::Raw { pin, .. }
            | Op::Analog { pin, .. }
            | Op::Release { pin }
            | Op::Fault { pin, .. }
            | Op::Wave { pin, .. } => Some(pin),
            Op::Reset => None,
        }
    }
}

/// A signal of the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Channel {
    /// Name as the scenario wrote it.
    pub name: String,
    /// Signal id to sample.
    pub id: String,
    /// `id` of this signal's edges: `net:NAME` for a net, connector or
    /// pad, `led:NAME` for an LED.
    pub key: String,
}

/// Why lockstep execution stopped.
#[derive(Debug, thiserror::Error)]
pub enum ExecError {
    /// The harness connection or a refused request.
    #[error(transparent)]
    Client(#[from] qsi_client::Error),
    /// The session is not in lockstep mode.
    #[error("{0}")]
    Mode(String),
    /// Something other than the harness stopped the machine.
    #[error("the machine stopped at {t} ns ({state}) before {until} ns")]
    Stopped {
        /// Virtual time it stopped at.
        t: i64,
        /// Why, as the simulator says it.
        state: String,
        /// Boundary the harness asked for.
        until: i64,
    },
}

/// A lockstep session over one harness connection.
pub struct Lockstep<'c> {
    client: &'c mut Client,
    quantum_ns: i64,
    watch: Vec<Channel>,
    sampled: Vec<Channel>,
    capturing: bool,
    events: Vec<CaptureEvent>,
    driven: BTreeSet<String>,
    faulted: BTreeSet<String>,
}

impl<'c> Lockstep<'c> {
    /// Say HELLO in lockstep mode with `quantum_ns` (unless this
    /// connection already did) and take its virtual time.
    ///
    /// # Errors
    ///
    /// The connection, or a session already in free mode.
    pub async fn start(client: &'c mut Client, quantum_ns: i64) -> Result<Self, ExecError> {
        if client.ready().is_none() {
            client
                .hello(Hello {
                    map_hash: None,
                    ..Hello::lockstep(quantum_ns)
                })
                .await?;
        }
        let mode = client.ready().map(|r| r.mode.clone()).unwrap_or_default();
        if mode != "lockstep" {
            return Err(ExecError::Mode(format!(
                "the session is in {mode} mode; lockstep execution needs lockstep"
            )));
        }
        Ok(Self {
            client,
            quantum_ns: quantum_ns.max(1),
            watch: Vec::new(),
            sampled: Vec::new(),
            capturing: false,
            events: Vec::new(),
            driven: BTreeSet::new(),
            faulted: BTreeSet::new(),
        })
    }

    /// The client, for the inventory and name resolution.
    pub fn client(&self) -> &Client {
        self.client
    }

    /// Lockstep quantum in nanoseconds.
    pub fn quantum_ns(&self) -> i64 {
        self.quantum_ns
    }

    /// Current virtual time.
    pub fn now(&self) -> i64 {
        self.client.now()
    }

    /// Resolve `name`.
    ///
    /// # Errors
    ///
    /// A name the session does not have.
    pub fn channel(&self, name: &str) -> Result<Channel, qsi_client::Error> {
        let r = self.client.resolve(name)?;
        let key = match (&r.kind, &r.net) {
            (Endpoint::Led, _) => r.id.clone(),
            (_, Some(net)) => format!("net:{net}"),
            (_, None) => r.id.clone(),
        };
        Ok(Channel {
            name: name.to_string(),
            id: r.id,
            key,
        })
    }

    /// Start (or widen) recording. Each new channel is sampled once so
    /// its level at the start is known; channels in `analog` are sampled
    /// at every boundary from now on, for their voltage.
    ///
    /// # Errors
    ///
    /// A name the session does not have; the connection.
    pub async fn capture(
        &mut self,
        channels: &[String],
        analog: &[String],
    ) -> Result<(), ExecError> {
        self.capturing = true;
        for name in channels.iter().chain(analog.iter()) {
            let ch = self.channel(name)?;
            if !self.watch.iter().any(|w| w.key == ch.key) {
                let ev = self.sample(&ch).await?;
                self.events.push(ev);
                self.watch.push(ch);
            }
        }
        for name in analog {
            let ch = self.channel(name)?;
            if !self.sampled.iter().any(|w| w.key == ch.key) {
                self.sampled.push(ch);
            }
        }
        Ok(())
    }

    /// Stop recording. Events so far are kept.
    pub fn capture_stop(&mut self) {
        self.capturing = false;
    }

    /// The channels being recorded.
    pub fn watched(&self) -> &[Channel] {
        &self.watch
    }

    /// Everything recorded, in arrival order.
    pub fn events(&self) -> &[CaptureEvent] {
        &self.events
    }

    /// Take the recording, leaving it empty.
    pub fn take_events(&mut self) -> Vec<CaptureEvent> {
        std::mem::take(&mut self.events)
    }

    /// Sample one channel now. The event carries the id of the signal's
    /// edges, so it lines up with them.
    ///
    /// # Errors
    ///
    /// The connection or a refusal.
    pub async fn sample(&mut self, ch: &Channel) -> Result<CaptureEvent, ExecError> {
        let mut o = self.client.sample(&ch.id).await?;
        o.id = ch.key.clone();
        self.absorb_pending();
        Ok(CaptureEvent::from_observe(o))
    }

    /// Apply `op` at virtual time `at`, or now when `at` is `None` or not
    /// in the future.
    ///
    /// # Errors
    ///
    /// A name the session does not have, a refusal (such as `time_in_past`),
    /// the connection.
    pub async fn apply(&mut self, op: &Op, at: Option<i64>) -> Result<(), ExecError> {
        let now = self.now();
        let t = at.filter(|t| *t > now);
        debug!(?op, ?t, now, "apply");
        match op {
            Op::Digital { pin, state } => {
                self.client.set_digital(pin, *state, t).await?;
                self.driven.insert(pin.clone());
            }
            Op::Raw { pin, value } => {
                let id = self.client.resolve(pin)?.id;
                self.client.drive(&id, Drive::Raw(*value), t).await?;
                self.driven.insert(pin.clone());
            }
            Op::Analog { pin, uv } => {
                self.client.set_voltage(pin, *uv, t).await?;
                self.driven.insert(pin.clone());
            }
            Op::Release { pin } => {
                let id = self.client.resolve(pin)?.id;
                self.client.drive(&id, Drive::Release, t).await?;
                self.driven.remove(pin);
            }
            Op::Fault { pin, kind, mv } => {
                self.client.fault(pin, *kind, *mv, t).await?;
                if *kind == FaultKind::None {
                    self.faulted.remove(pin);
                } else {
                    self.faulted.insert(pin.clone());
                }
            }
            Op::Wave { pin, wave } => {
                self.client.wave(pin, wave, t).await?;
                self.driven.insert(pin.clone());
            }
            Op::Reset => self.reset().await?,
        }
        self.absorb_pending();
        Ok(())
    }

    /// `RESET` now. The client lets go of every drive and fault; the
    /// nets as they are after the reset are recorded.
    ///
    /// # Errors
    ///
    /// The connection or a refusal.
    pub async fn reset(&mut self) -> Result<(), ExecError> {
        let done = self.client.reset_plant().await?;
        self.driven.clear();
        self.faulted.clear();
        self.absorb_pending();
        for o in done.signals {
            self.keep(o);
        }
        Ok(())
    }

    /// Release every drive and clear every fault this session applied.
    ///
    /// # Errors
    ///
    /// The connection or a refusal.
    pub async fn release_all(&mut self) -> Result<(), ExecError> {
        for pin in std::mem::take(&mut self.faulted) {
            self.client.fault(&pin, FaultKind::None, None, None).await?;
        }
        for pin in std::mem::take(&mut self.driven) {
            let id = self.client.resolve(&pin)?.id;
            self.client.drive(&id, Drive::Release, None).await?;
        }
        self.absorb_pending();
        Ok(())
    }

    /// Run the machine to exactly `until`, at most one quantum per
    /// `RUN_UNTIL`, recording on the way.
    ///
    /// # Errors
    ///
    /// The connection, or the machine stopped by something else.
    pub async fn advance_to(&mut self, until: i64) -> Result<(), ExecError> {
        while self.now() < until {
            let next = (self.now() + self.quantum_ns).min(until);
            self.step_to(next).await?;
        }
        Ok(())
    }

    /// One `RUN_UNTIL` to `until` (which may be more than a quantum away).
    ///
    /// # Errors
    ///
    /// As [`Lockstep::advance_to`].
    pub async fn step_to(&mut self, until: i64) -> Result<(), ExecError> {
        // Implements: SRS126
        let stepped = self.client.step(Some(until)).await;
        self.absorb_pending();
        stepped.map_err(|e| match e {
            qsi_client::Error::Stopped { t, reason } => ExecError::Stopped {
                t,
                state: reason,
                until,
            },
            e => e.into(),
        })?;
        if self.capturing && !self.sampled.is_empty() {
            for ch in self.sampled.clone() {
                let ev = self.sample(&ch).await?;
                self.events.push(ev);
            }
        }
        Ok(())
    }

    /// Play `timeline` (absolute virtual times, in order) up to `end`:
    /// each op goes out before the `RUN_UNTIL` whose quantum holds its
    /// time; a `RESET` stops the machine at its time first.
    ///
    /// # Errors
    ///
    /// As [`Lockstep::apply`] and [`Lockstep::advance_to`].
    pub async fn run_timeline(
        &mut self,
        timeline: &[(i64, Op)],
        end: i64,
    ) -> Result<(), ExecError> {
        let mut i = 0usize;
        loop {
            let now = self.now();
            while i < timeline.len() && timeline[i].0 <= now {
                self.apply(&timeline[i].1, None).await?;
                i += 1;
            }
            if now >= end {
                // Ops at the end leave edges that no run follows.
                self.client.step(Some(now)).await?;
                self.absorb_pending();
                break;
            }
            let mut next = (now + self.quantum_ns).min(end);
            let mut j = i;
            while j < timeline.len() && timeline[j].0 < next {
                if timeline[j].1 == Op::Reset {
                    next = timeline[j].0;
                    break;
                }
                j += 1;
            }
            while i < timeline.len() && timeline[i].0 < next {
                self.apply(&timeline[i].1, Some(timeline[i].0)).await?;
                i += 1;
            }
            self.step_to(next).await?;
        }
        Ok(())
    }

    fn absorb_pending(&mut self) {
        for o in self.client.drain_pending() {
            self.keep(o);
        }
    }

    fn keep(&mut self, o: Observe) {
        if self.capturing && self.watch.iter().any(|w| w.key == o.id) {
            self.events.push(CaptureEvent::from_observe(o));
        }
    }
}
