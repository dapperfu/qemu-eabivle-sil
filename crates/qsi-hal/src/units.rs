// e200 fork only. Not an upstream QEMU file.

//! Explicit units: voltage in microvolts, time in nanoseconds of target
//! (virtual) time, frequency in hertz, duty in parts per million.
//!
//! [`Microvolts`] is the type the wire codec already defines; the HAL
//! re-exports it rather than defining a second voltage type.
//!
//! ```
//! use qsi_hal::{Hertz, Nanos, SimTime};
//!
//! let t = SimTime::from_ns(1_000);
//! assert_eq!(t.after(Nanos::from_us(2)).unwrap().as_ns(), 3_000);
//! assert_eq!(Hertz(100_000).period().unwrap(), Nanos::from_us(10));
//! ```

use crate::error::HalError;
use std::fmt;

pub use qsi_protocol::Microvolts;

/// An instant of target time, in nanoseconds since the target started.
/// For SIL this is QEMU's virtual clock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SimTime(i64);

impl SimTime {
    /// Time zero.
    pub const ZERO: SimTime = SimTime(0);

    /// From nanoseconds.
    ///
    /// ```
    /// assert_eq!(qsi_hal::SimTime::from_ns(5).as_ns(), 5);
    /// ```
    pub const fn from_ns(ns: i64) -> Self {
        Self(ns)
    }

    /// Nanoseconds.
    ///
    /// ```
    /// assert_eq!(qsi_hal::SimTime::ZERO.as_ns(), 0);
    /// ```
    pub const fn as_ns(self) -> i64 {
        self.0
    }

    /// `self + d`.
    ///
    /// # Errors
    ///
    /// [`HalError::OutOfRange`] on overflow or a negative result.
    ///
    /// ```
    /// use qsi_hal::{Nanos, SimTime};
    /// assert!(SimTime::from_ns(i64::MAX).after(Nanos::from_ns(1)).is_err());
    /// ```
    pub fn after(self, d: Nanos) -> Result<SimTime, HalError> {
        match self.0.checked_add(d.0) {
            Some(ns) if ns >= 0 => Ok(SimTime(ns)),
            _ => Err(HalError::OutOfRange {
                what: "time in ns".into(),
                value: self.0,
                min: 0,
                max: i64::MAX - d.0.max(0),
            }),
        }
    }

    /// Time from `earlier` to `self`, zero when `earlier` is later.
    ///
    /// ```
    /// use qsi_hal::{Nanos, SimTime};
    /// assert_eq!(SimTime::from_ns(10).since(SimTime::from_ns(4)), Nanos::from_ns(6));
    /// assert_eq!(SimTime::from_ns(1).since(SimTime::from_ns(4)), Nanos::ZERO);
    /// ```
    pub fn since(self, earlier: SimTime) -> Nanos {
        Nanos(self.0.saturating_sub(earlier.0).max(0))
    }
}

impl fmt::Display for SimTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ns", self.0)
    }
}

/// A span of target time, in nanoseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Nanos(i64);

impl Nanos {
    /// Zero length.
    pub const ZERO: Nanos = Nanos(0);

    /// From nanoseconds.
    ///
    /// ```
    /// assert_eq!(qsi_hal::Nanos::from_ns(7).as_ns(), 7);
    /// ```
    pub const fn from_ns(ns: i64) -> Self {
        Self(ns)
    }

    /// From microseconds.
    ///
    /// ```
    /// assert_eq!(qsi_hal::Nanos::from_us(3).as_ns(), 3_000);
    /// ```
    pub const fn from_us(us: i64) -> Self {
        Self(us * 1_000)
    }

    /// From milliseconds.
    ///
    /// ```
    /// assert_eq!(qsi_hal::Nanos::from_ms(2).as_ns(), 2_000_000);
    /// ```
    pub const fn from_ms(ms: i64) -> Self {
        Self(ms * 1_000_000)
    }

    /// Nanoseconds.
    ///
    /// ```
    /// assert_eq!(qsi_hal::Nanos::ZERO.as_ns(), 0);
    /// ```
    pub const fn as_ns(self) -> i64 {
        self.0
    }

    /// Parse `10ms`, `250us`, `5ns`, `1s` (the unit is required).
    ///
    /// # Errors
    ///
    /// [`HalError::InvalidArgument`] for a malformed text.
    ///
    /// ```
    /// assert_eq!(qsi_hal::Nanos::parse("250us").unwrap().as_ns(), 250_000);
    /// assert!(qsi_hal::Nanos::parse("fast").is_err());
    /// ```
    pub fn parse(text: &str) -> Result<Self, HalError> {
        qsi_protocol::parse_duration_ns(text)
            .map(Nanos)
            .map_err(HalError::InvalidArgument)
    }

    /// Half of this span, rounded down.
    ///
    /// ```
    /// assert_eq!(qsi_hal::Nanos::from_ns(5).half().as_ns(), 2);
    /// ```
    pub const fn half(self) -> Self {
        Self(self.0 / 2)
    }
}

impl fmt::Display for Nanos {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ns", self.0)
    }
}

/// A frequency in hertz.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Hertz(pub u64);

impl Hertz {
    /// The period, rounded down to a whole nanosecond.
    ///
    /// # Errors
    ///
    /// [`HalError::OutOfRange`] for 0 Hz or above 1 GHz (a period under
    /// one nanosecond, the resolution of target time).
    ///
    /// ```
    /// assert_eq!(qsi_hal::Hertz(1_000_000).period().unwrap().as_ns(), 1_000);
    /// assert!(qsi_hal::Hertz(0).period().is_err());
    /// ```
    pub fn period(self) -> Result<Nanos, HalError> {
        if self.0 == 0 || self.0 > 1_000_000_000 {
            return Err(HalError::OutOfRange {
                what: "frequency in Hz".into(),
                value: i64::try_from(self.0).unwrap_or(i64::MAX),
                min: 1,
                max: 1_000_000_000,
            });
        }
        // 1e9 / f fits in i64 for every f >= 1.
        Ok(Nanos((1_000_000_000 / self.0) as i64))
    }
}

/// A duty cycle in parts per million of the period (0 to 1 000 000).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DutyCycle(u32);

impl DutyCycle {
    /// From parts per million.
    ///
    /// # Errors
    ///
    /// [`HalError::OutOfRange`] above 1 000 000.
    ///
    /// ```
    /// assert!(qsi_hal::DutyCycle::from_ppm(250_000).is_ok());
    /// assert!(qsi_hal::DutyCycle::from_ppm(1_000_001).is_err());
    /// ```
    pub fn from_ppm(ppm: u32) -> Result<Self, HalError> {
        if ppm > 1_000_000 {
            return Err(HalError::OutOfRange {
                what: "duty in ppm".into(),
                value: i64::from(ppm),
                min: 0,
                max: 1_000_000,
            });
        }
        Ok(Self(ppm))
    }

    /// Parts per million.
    ///
    /// ```
    /// assert_eq!(qsi_hal::DutyCycle::from_ppm(5).unwrap().ppm(), 5);
    /// ```
    pub const fn ppm(self) -> u32 {
        self.0
    }

    /// High time within `period`, rounded down.
    ///
    /// ```
    /// use qsi_hal::{DutyCycle, Nanos};
    /// let d = DutyCycle::from_ppm(250_000).unwrap();
    /// assert_eq!(d.high_time(Nanos::from_us(10)), Nanos::from_ns(2_500));
    /// ```
    pub fn high_time(self, period: Nanos) -> Nanos {
        let ns = i128::from(period.as_ns()) * i128::from(self.0) / 1_000_000;
        Nanos(i64::try_from(ns).unwrap_or(i64::MAX))
    }
}

/// When a stimulus takes effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum When {
    /// As soon as the target processes the request.
    Now,
    /// At this target time. Requests for the same time take effect in
    /// the order they were issued.
    At(SimTime),
}

impl When {
    /// The scheduled time, `None` for [`When::Now`].
    ///
    /// ```
    /// use qsi_hal::{SimTime, When};
    /// assert_eq!(When::At(SimTime::from_ns(9)).time(), Some(SimTime::from_ns(9)));
    /// assert_eq!(When::Now.time(), None);
    /// ```
    pub fn time(self) -> Option<SimTime> {
        match self {
            When::Now => None,
            When::At(t) => Some(t),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn after_rejects_negative_results() {
        assert!(SimTime::from_ns(5).after(Nanos::from_ns(-6)).is_err());
        assert_eq!(
            SimTime::from_ns(5).after(Nanos::from_ns(-5)).unwrap(),
            SimTime::ZERO
        );
    }

    #[test]
    fn period_bounds() {
        assert_eq!(Hertz(1).period().unwrap(), Nanos::from_ms(1_000));
        assert_eq!(Hertz(1_000_000_000).period().unwrap(), Nanos::from_ns(1));
        assert!(Hertz(1_000_000_001).period().is_err());
    }

    #[test]
    fn duty_extremes() {
        let p = Nanos::from_us(1);
        assert_eq!(DutyCycle::from_ppm(0).unwrap().high_time(p), Nanos::ZERO);
        assert_eq!(DutyCycle::from_ppm(1_000_000).unwrap().high_time(p), p);
    }
}
