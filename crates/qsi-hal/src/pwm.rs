// e200 fork only. Not an upstream QEMU file.

//! PWM generation from the laboratory and measurement from edges.
//!
//! Laboratory PWM (a generator on a net), firmware GPIO PWM (edges the
//! firmware makes) and hardware timer PWM (a peripheral output at the
//! pin) are different things; [`PwmIo::configure_peripheral`] is the
//! last one and is only offered when the target models it.
//!
//! ```
//! use qsi_hal::{DutyCycle, Hertz, PwmSignal};
//!
//! let pwm = PwmSignal::from_frequency(Hertz(1_000), DutyCycle::from_ppm(250_000).unwrap(), 10).unwrap();
//! assert_eq!(pwm.period.as_ns(), 1_000_000);
//! assert_eq!(pwm.high.as_ns(), 250_000);
//! ```

use crate::error::HalError;
use crate::ids::Signal;
use crate::ownership::Pin;
use crate::units::{DutyCycle, Hertz, Nanos, SimTime, When};

/// A square wave the target plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PwmSignal {
    /// Period.
    pub period: Nanos,
    /// High time within each period.
    pub high: Nanos,
    /// Number of periods (at least 1).
    pub count: u64,
}

impl PwmSignal {
    /// From frequency and duty.
    ///
    /// # Errors
    ///
    /// The errors of [`Hertz::period`] and of [`PwmSignal::validate`].
    ///
    /// ```
    /// use qsi_hal::{DutyCycle, Hertz, PwmSignal};
    /// assert!(PwmSignal::from_frequency(Hertz(0), DutyCycle::from_ppm(1).unwrap(), 1).is_err());
    /// ```
    pub fn from_frequency(f: Hertz, duty: DutyCycle, count: u64) -> Result<Self, HalError> {
        let period = f.period()?;
        let pwm = Self {
            period,
            high: duty.high_time(period),
            count,
        };
        pwm.validate()?;
        Ok(pwm)
    }

    /// Check period, high time and count.
    ///
    /// # Errors
    ///
    /// [`HalError::OutOfRange`] or [`HalError::InvalidArgument`].
    ///
    /// ```
    /// use qsi_hal::{Nanos, PwmSignal};
    /// let bad = PwmSignal { period: Nanos::from_ns(10), high: Nanos::from_ns(11), count: 1 };
    /// assert!(bad.validate().is_err());
    /// ```
    pub fn validate(&self) -> Result<(), HalError> {
        if self.period.as_ns() <= 0 {
            return Err(HalError::OutOfRange {
                what: "period in ns".into(),
                value: self.period.as_ns(),
                min: 1,
                max: i64::MAX,
            });
        }
        if self.high.as_ns() < 0 || self.high > self.period {
            return Err(HalError::OutOfRange {
                what: "high time in ns".into(),
                value: self.high.as_ns(),
                min: 0,
                max: self.period.as_ns(),
            });
        }
        if self.count == 0 {
            return Err(HalError::InvalidArgument("count is at least 1".into()));
        }
        Ok(())
    }
}

/// Timing measured from the edges of one net in a window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PwmMeasurement {
    /// Start of the window.
    pub from: SimTime,
    /// End of the window.
    pub to: SimTime,
    /// Rising edges seen.
    pub rising: u64,
    /// Falling edges seen.
    pub falling: u64,
    /// Mean period in ns, when at least two rising edges were seen.
    pub period_ns: Option<f64>,
    /// Mean duty (0 to 1), when a full period was seen.
    pub duty: Option<f64>,
    /// Frequency in Hz.
    pub frequency_hz: Option<f64>,
    /// Standard deviation of the period, in ns.
    pub jitter_ns: Option<f64>,
}

/// Generate and measure PWM.
#[allow(async_fn_in_trait)]
pub trait PwmIo {
    /// Play a laboratory PWM on a claimed pin.
    ///
    /// # Errors
    ///
    /// [`PwmSignal::validate`] errors, [`HalError::Unsupported`] or the
    /// errors of a drive.
    async fn generate(
        &mut self,
        pin: &Pin,
        pwm: &PwmSignal,
        release_at_end: bool,
        when: When,
    ) -> Result<(), HalError>;

    /// Let the target run to `until` and measure the edges `signal` made
    /// since the edges were last taken.
    ///
    /// # Errors
    ///
    /// [`HalError::Unsupported`] when the backend cannot run to a time.
    async fn measure_pwm(
        &mut self,
        signal: &Signal,
        until: SimTime,
    ) -> Result<PwmMeasurement, HalError>;

    /// Configure a target timer peripheral to output PWM on a pad.
    ///
    /// # Errors
    ///
    /// [`HalError::Unsupported`] unless the target models timer outputs.
    async fn configure_peripheral(
        &mut self,
        signal: &Signal,
        pwm: &PwmSignal,
    ) -> Result<(), HalError>;
}
