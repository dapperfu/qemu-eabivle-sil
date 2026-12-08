// e200 fork only. Not an upstream QEMU file.

//! Analog stimulus and measurement.
//!
//! Voltages go onto board nets; converter results are what the target's
//! converter would read from the node, never a value written into it.
//!
//! ```
//! use qsi_hal::{Microvolts, Nanos, Waveform};
//!
//! let sine = |amplitude_uv: i64| Waveform::Sine {
//!     period: Nanos::from_ms(1),
//!     step: Nanos::from_us(10),
//!     offset: Microvolts(1_650_000),
//!     amplitude: Microvolts(amplitude_uv),
//!     count: 5,
//! };
//! assert!(sine(1_000_000).validate(Microvolts(3_300_000)).is_ok());
//! // 1.65 V + 2 V exceeds a 3.3 V supply.
//! assert!(sine(2_000_000).validate(Microvolts(3_300_000)).is_err());
//! ```

use crate::error::HalError;
use crate::ids::Signal;
use crate::observe::{AdcSample, LogicValue};
use crate::ownership::Pin;
use crate::units::{Microvolts, Nanos, SimTime, When};

/// A waveform the target plays in its own time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Waveform {
    /// `offset + amplitude * sin`.
    Sine {
        /// Period.
        period: Nanos,
        /// Update step.
        step: Nanos,
        /// Centre voltage.
        offset: Microvolts,
        /// Peak deviation from the centre.
        amplitude: Microvolts,
        /// Number of periods (at least 1).
        count: u64,
    },
    /// A symmetric triangle around `offset`.
    Triangle {
        /// Period.
        period: Nanos,
        /// Update step.
        step: Nanos,
        /// Centre voltage.
        offset: Microvolts,
        /// Peak deviation from the centre.
        amplitude: Microvolts,
        /// Number of periods (at least 1).
        count: u64,
    },
    /// A rising sawtooth around `offset`.
    Sawtooth {
        /// Period.
        period: Nanos,
        /// Update step.
        step: Nanos,
        /// Centre voltage.
        offset: Microvolts,
        /// Peak deviation from the centre.
        amplitude: Microvolts,
        /// Number of periods (at least 1).
        count: u64,
    },
    /// A linear ramp from `from` to `to`.
    Ramp {
        /// Start voltage.
        from: Microvolts,
        /// End voltage.
        to: Microvolts,
        /// Ramp duration.
        duration: Nanos,
        /// Update step.
        step: Nanos,
    },
}

fn in_supply(what: &str, uv: i64, io: Microvolts) -> Result<(), HalError> {
    if uv < 0 || uv > io.get() {
        return Err(HalError::OutOfRange {
            what: what.into(),
            value: uv,
            min: 0,
            max: io.get(),
        });
    }
    Ok(())
}

fn positive(what: &str, d: Nanos) -> Result<(), HalError> {
    if d.as_ns() <= 0 {
        return Err(HalError::OutOfRange {
            what: what.into(),
            value: d.as_ns(),
            min: 1,
            max: i64::MAX,
        });
    }
    Ok(())
}

impl Waveform {
    /// Check timing and that every voltage stays within 0 V and `io`.
    ///
    /// # Errors
    ///
    /// [`HalError::OutOfRange`] naming the offending parameter.
    ///
    /// ```
    /// use qsi_hal::{Microvolts, Nanos, Waveform};
    /// let ramp = Waveform::Ramp {
    ///     from: Microvolts(0), to: Microvolts(3_300_000),
    ///     duration: Nanos::from_ms(1), step: Nanos::ZERO,
    /// };
    /// assert!(ramp.validate(Microvolts(3_300_000)).is_err());
    /// ```
    pub fn validate(&self, io: Microvolts) -> Result<(), HalError> {
        match *self {
            Waveform::Sine {
                period,
                step,
                offset,
                amplitude,
                count,
            }
            | Waveform::Triangle {
                period,
                step,
                offset,
                amplitude,
                count,
            }
            | Waveform::Sawtooth {
                period,
                step,
                offset,
                amplitude,
                count,
            } => {
                positive("period in ns", period)?;
                positive("step in ns", step)?;
                if step > period {
                    return Err(HalError::InvalidArgument(format!(
                        "step {step} is longer than the period {period}"
                    )));
                }
                if count == 0 {
                    return Err(HalError::InvalidArgument("count is at least 1".into()));
                }
                if amplitude.get() < 0 {
                    return Err(HalError::InvalidArgument(
                        "amplitude is not negative".into(),
                    ));
                }
                in_supply(
                    "lowest voltage in uV",
                    offset.get().saturating_sub(amplitude.get()),
                    io,
                )?;
                in_supply(
                    "highest voltage in uV",
                    offset.get().saturating_add(amplitude.get()),
                    io,
                )
            }
            Waveform::Ramp {
                from,
                to,
                duration,
                step,
            } => {
                positive("duration in ns", duration)?;
                positive("step in ns", step)?;
                in_supply("ramp start in uV", from.get(), io)?;
                in_supply("ramp end in uV", to.get(), io)
            }
        }
    }
}

/// A voltage measurement of a node.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AnalogMeasurement {
    /// Target time.
    pub t: SimTime,
    /// Node voltage; `None` when the node has none.
    pub voltage: Option<Microvolts>,
    /// The digital reading of the same node.
    pub value: LogicValue,
    /// Converter inputs on the node and their codes.
    pub adc: Vec<AdcSample>,
}

/// Drive voltages, measure nodes and play waveforms.
#[allow(async_fn_in_trait)]
pub trait AnalogIo {
    /// Drive a voltage onto a claimed pin.
    ///
    /// # Errors
    ///
    /// [`HalError::OutOfRange`] outside 0 V to the I/O supply (use a
    /// fault for an out-of-range voltage), and the errors of a drive.
    async fn drive_voltage(
        &mut self,
        pin: &Pin,
        voltage: Microvolts,
        when: When,
    ) -> Result<(), HalError>;

    /// Measure a node now.
    ///
    /// # Errors
    ///
    /// [`HalError::Unsupported`] or transport errors.
    async fn measure(&mut self, signal: &Signal) -> Result<AnalogMeasurement, HalError>;

    /// Play a waveform on a claimed pin; `release_at_end` lets go of the
    /// net when it ends.
    ///
    /// # Errors
    ///
    /// [`HalError::OutOfRange`] from [`Waveform::validate`],
    /// [`HalError::Unsupported`] or the errors of a drive.
    async fn waveform(
        &mut self,
        pin: &Pin,
        wave: &Waveform,
        release_at_end: bool,
        when: When,
    ) -> Result<(), HalError>;
}
