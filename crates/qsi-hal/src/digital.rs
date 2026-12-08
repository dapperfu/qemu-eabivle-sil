// e200 fork only. Not an upstream QEMU file.

//! Digital stimulus and observation.
//!
//! ```
//! use qsi_hal::{DigitalDrive, DigitalLevel, SimTime, Transition};
//!
//! let plan = [
//!     Transition { at: SimTime::from_ns(100), drive: DigitalDrive::PushPull(DigitalLevel::High) },
//!     Transition { at: SimTime::from_ns(200), drive: DigitalDrive::Release },
//! ];
//! assert!(Transition::check_order(&plan).is_ok());
//! assert!(Transition::check_order(&[plan[1], plan[0]]).is_err());
//! ```

use crate::error::HalError;
use crate::ids::Signal;
use crate::observe::{Edge, PadState};
use crate::ownership::Pin;
use crate::units::{SimTime, When};

/// A logic level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DigitalLevel {
    /// Low.
    Low,
    /// High.
    High,
}

impl DigitalLevel {
    /// `0` or `1`.
    ///
    /// ```
    /// assert_eq!(qsi_hal::DigitalLevel::High.bit(), 1);
    /// ```
    pub const fn bit(self) -> u8 {
        match self {
            DigitalLevel::Low => 0,
            DigitalLevel::High => 1,
        }
    }

    /// From a bit, nonzero is high.
    ///
    /// ```
    /// assert_eq!(qsi_hal::DigitalLevel::from_bit(0), qsi_hal::DigitalLevel::Low);
    /// ```
    pub const fn from_bit(bit: u8) -> Self {
        if bit == 0 {
            DigitalLevel::Low
        } else {
            DigitalLevel::High
        }
    }
}

/// How the laboratory drives a net.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DigitalDrive {
    /// A strong driver at this level.
    PushPull(DigitalLevel),
    /// A weak driver (pull strength) at this level.
    Weak(DigitalLevel),
    /// Open drain pulling low (a strong low driver).
    OpenDrainLow,
    /// No laboratory driver (high impedance, open drain released).
    Release,
}

/// One scheduled digital change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Transition {
    /// When it takes effect.
    pub at: SimTime,
    /// The new drive.
    pub drive: DigitalDrive,
}

impl Transition {
    /// `Ok` when the times do not go backwards.
    ///
    /// # Errors
    ///
    /// [`HalError::InvalidArgument`] naming the first out-of-order entry.
    ///
    /// ```
    /// assert!(qsi_hal::Transition::check_order(&[]).is_ok());
    /// ```
    pub fn check_order(transitions: &[Transition]) -> Result<(), HalError> {
        for (i, pair) in transitions.windows(2).enumerate() {
            if pair[1].at < pair[0].at {
                return Err(HalError::InvalidArgument(format!(
                    "transition {} at {} is before transition {} at {}",
                    i + 1,
                    pair[1].at,
                    i,
                    pair[0].at
                )));
            }
        }
        Ok(())
    }
}

/// Drive, release, sample and observe digital signals.
#[allow(async_fn_in_trait)]
pub trait DigitalIo {
    /// Drive a claimed pin.
    ///
    /// # Errors
    ///
    /// [`HalError::ForeignClaim`], [`HalError::NotDrivable`],
    /// [`HalError::Refused`] (for example a time in the past) or
    /// [`HalError::Unsupported`].
    async fn drive(&mut self, pin: &Pin, drive: DigitalDrive, when: When) -> Result<(), HalError>;

    /// Stop driving a claimed pin.
    ///
    /// # Errors
    ///
    /// As [`DigitalIo::drive`].
    async fn release(&mut self, pin: &Pin, when: When) -> Result<(), HalError>;

    /// The state of a signal now. Sampling needs no claim.
    ///
    /// # Errors
    ///
    /// [`HalError::Unsupported`], [`HalError::Refused`] or transport errors.
    async fn sample(&mut self, signal: &Signal) -> Result<PadState, HalError>;

    /// Queue several changes on one pin at target times.
    ///
    /// # Errors
    ///
    /// [`HalError::InvalidArgument`] when the times go backwards, and the
    /// errors of [`DigitalIo::drive`].
    async fn schedule(&mut self, pin: &Pin, transitions: &[Transition]) -> Result<(), HalError>;

    /// The edges of `signal`'s net received so far, oldest first. They
    /// are removed from the backend's observation log.
    fn take_edges(&mut self, signal: &Signal) -> Vec<Edge>;
}
