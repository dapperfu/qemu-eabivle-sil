// e200 fork only. Not an upstream QEMU file.

//! Plant co-simulation over lockstep CONTINUE/SYNC.
//!
//! The controller firmware runs in QEMU; the plant runs in the caller's
//! code. At each synchronisation point the machine is stopped: the caller
//! reads the controller's outputs, computes the plant's response with
//! whatever model it has (Rust, a recorded table, a bridge to another
//! tool), applies the sensor values, and advances to the next point.
//! There is no numerical solver here and none in QEMU.
//!
//! ```no_run
//! # async fn demo(client: &mut qsi_client::Client) -> Result<(), qsi_test::ExecError> {
//! use qsi_test::{Plant, SensorValue};
//! let mut plant = Plant::start(client, 1_000_000, &["pad:PC12"]).await?;
//! let mut temp_c = 20.0_f64;
//! for _ in 0..100 {
//!     let sync = plant.advance_by(10_000_000).await?;
//!     let heater_on = plant.level("pad:PC12") == Some(false); // active low
//!     temp_c += if heater_on { 0.5 } else { -0.1 };
//!     let volts = (temp_c / 100.0).clamp(0.0, 3.3);
//!     plant.apply(&[SensorValue::volts("net:ADC1_AN6", volts)]).await?;
//!     let _ = sync;
//! }
//! # Ok(()) }
//! ```

use crate::exec::{ExecError, Lockstep, Op};
use qsi_capture::CaptureEvent;
use qsi_client::{Client, DigitalState};
use qsi_protocol::{Microvolts, Observe};
use std::collections::BTreeMap;

/// A sensor input the plant sets on the board.
#[derive(Clone, Debug, PartialEq)]
pub enum SensorValue {
    /// A voltage on a net or connector pin.
    Analog {
        /// Signal name.
        pin: String,
        /// Voltage.
        uv: Microvolts,
    },
    /// A digital level.
    Digital {
        /// Signal name.
        pin: String,
        /// Level.
        state: DigitalState,
    },
    /// A button (0/1) or potentiometer (0 to 4095) position.
    Raw {
        /// `part:...`.
        pin: String,
        /// Value.
        value: i64,
    },
    /// Let go of a signal.
    Release {
        /// Signal name.
        pin: String,
    },
}

impl SensorValue {
    /// A voltage from volts, rounded to the microvolt.
    pub fn volts(pin: &str, volts: f64) -> Self {
        Self::Analog {
            pin: pin.into(),
            uv: Microvolts::from_volts(volts).unwrap_or(Microvolts(i64::MIN)),
        }
    }

    fn op(&self) -> Op {
        match self {
            SensorValue::Analog { pin, uv } => Op::Analog {
                pin: pin.clone(),
                uv: *uv,
            },
            SensorValue::Digital { pin, state } => Op::Digital {
                pin: pin.clone(),
                state: *state,
            },
            SensorValue::Raw { pin, value } => Op::Raw {
                pin: pin.clone(),
                value: *value,
            },
            SensorValue::Release { pin } => Op::Release { pin: pin.clone() },
        }
    }
}

/// What happened between two synchronisation points.
#[derive(Clone, Debug)]
pub struct SyncPoint {
    /// Virtual time the machine is stopped at.
    pub t: i64,
    /// Output events since the previous point, in time order.
    pub events: Vec<CaptureEvent>,
}

/// A lockstep co-simulation session.
pub struct Plant<'c> {
    ls: Lockstep<'c>,
    latest: BTreeMap<String, Observe>,
    names: Vec<(String, String)>,
}

impl<'c> Plant<'c> {
    /// HELLO in lockstep with `quantum_ns` and watch `outputs` (each is
    /// SAMPLEd once, so its level is known from the start).
    ///
    /// # Errors
    ///
    /// The connection, a free-mode session, a name READY does not have.
    pub async fn start(
        client: &'c mut Client,
        quantum_ns: i64,
        outputs: &[&str],
    ) -> Result<Plant<'c>, ExecError> {
        let mut ls = Lockstep::start(client, quantum_ns).await?;
        let names: Vec<String> = outputs.iter().map(|s| s.to_string()).collect();
        ls.capture(&names, &[]).await?;
        let mut plant = Plant {
            names: ls
                .watched()
                .iter()
                .map(|c| (c.name.clone(), c.key.clone()))
                .collect(),
            ls,
            latest: BTreeMap::new(),
        };
        plant.absorb();
        Ok(plant)
    }

    /// Virtual time of the current synchronisation point.
    pub fn now(&self) -> i64 {
        self.ls.now()
    }

    /// Run the machine to `t` and stop there. The run is split into
    /// quanta; the outputs are those of every quantum.
    ///
    /// # Errors
    ///
    /// The connection, or the machine stopped by something else.
    pub async fn advance_to(&mut self, t: i64) -> Result<SyncPoint, ExecError> {
        self.ls.advance_to(t).await?;
        let events = self.absorb();
        Ok(SyncPoint {
            t: self.ls.now(),
            events,
        })
    }

    /// [`Plant::advance_to`] `dt_ns` from now.
    ///
    /// # Errors
    ///
    /// As [`Plant::advance_to`].
    pub async fn advance_by(&mut self, dt_ns: i64) -> Result<SyncPoint, ExecError> {
        let t = self.now() + dt_ns.max(0);
        self.advance_to(t).await
    }

    /// The latest OBSERVE of an output, by the name given to
    /// [`Plant::start`].
    pub fn output(&self, name: &str) -> Option<&Observe> {
        let key = self.names.iter().find(|(n, _)| n == name).map(|(_, k)| k)?;
        self.latest.get(key)
    }

    /// The latest digital level of an output: `Some(true)` high or on.
    pub fn level(&self, name: &str) -> Option<bool> {
        match self.output(name)?.value.as_str() {
            "high" | "1" | "on" => Some(true),
            "low" | "0" | "off" => Some(false),
            _ => None,
        }
    }

    /// SAMPLE any signal now, for its full state (voltage, ADC codes).
    ///
    /// # Errors
    ///
    /// The connection, a name READY does not have.
    pub async fn read(&mut self, name: &str) -> Result<Observe, ExecError> {
        let ch = self.ls.channel(name)?;
        Ok(self.ls.sample(&ch).await?.observe)
    }

    /// Apply sensor values now, at the synchronisation point.
    ///
    /// # Errors
    ///
    /// A refusal (out of range, not drivable) or the connection.
    pub async fn apply(&mut self, values: &[SensorValue]) -> Result<(), ExecError> {
        for v in values {
            self.ls.apply(&v.op(), None).await?;
        }
        Ok(())
    }

    /// Apply sensor values at virtual time `t`, which must lie before the
    /// next synchronisation point the caller advances to; the bridge
    /// applies them at exactly `t` during the run.
    ///
    /// # Errors
    ///
    /// A time in the past (`late`), a refusal, the connection.
    pub async fn schedule(&mut self, t: i64, values: &[SensorValue]) -> Result<(), ExecError> {
        for v in values {
            self.ls.apply(&v.op(), Some(t)).await?;
        }
        Ok(())
    }

    /// Run a whole co-simulation: from now to `end`, stopping every
    /// `dt_ns`; at each point `model` sees the point and the plant's
    /// outputs and returns the sensor values to apply.
    ///
    /// # Errors
    ///
    /// As [`Plant::advance_to`] and [`Plant::apply`].
    pub async fn cosimulate<F>(
        &mut self,
        dt_ns: i64,
        end: i64,
        mut model: F,
    ) -> Result<(), ExecError>
    where
        F: FnMut(&SyncPoint, &Plant<'c>) -> Vec<SensorValue>,
    {
        let dt = dt_ns.max(1);
        while self.now() < end {
            let next = (self.now() + dt).min(end);
            let point = self.advance_to(next).await?;
            let values = model(&point, self);
            self.apply(&values).await?;
        }
        Ok(())
    }

    /// Release every drive this session applied.
    ///
    /// # Errors
    ///
    /// The connection.
    pub async fn release_all(&mut self) -> Result<(), ExecError> {
        self.ls.release_all().await
    }

    fn absorb(&mut self) -> Vec<CaptureEvent> {
        let mut events = self.ls.take_events();
        events.sort_by_key(|e| e.observe.t);
        for e in &events {
            self.latest.insert(e.observe.id.clone(), e.observe.clone());
        }
        events
    }
}
