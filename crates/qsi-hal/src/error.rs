// e200 fork only. Not an upstream QEMU file.

//! Structured errors of the laboratory HAL.
//!
//! An operation a backend cannot perform returns
//! [`HalError::Unsupported`]; it never returns `Ok` without doing it.
//!
//! ```
//! use qsi_hal::{BusError, HalError};
//!
//! let err = HalError::from(BusError::AddressNack { address: 0x48 });
//! assert_eq!(err.to_string(), "bus: address 0x48 was not acknowledged");
//! ```

use crate::capability::Capability;
use thiserror::Error;

/// Every error the HAL and its backends return.
#[derive(Debug, Error)]
pub enum HalError {
    /// The backend cannot do this; `reason` says why.
    #[error("{capability} is not supported: {reason}")]
    Unsupported {
        /// The capability the operation needs.
        capability: Capability,
        /// Why the backend does not offer it.
        reason: String,
    },
    /// A signal name does not name exactly one endpoint of the target.
    #[error("cannot resolve {name}: {reason}")]
    Resolve {
        /// The name as given.
        name: String,
        /// Why it did not resolve.
        reason: String,
    },
    /// The endpoint exists but cannot take this stimulus.
    #[error("{signal} cannot be driven: {reason}")]
    NotDrivable {
        /// The endpoint.
        signal: String,
        /// Why not.
        reason: String,
    },
    /// Another owner holds the physical net.
    #[error("{net} is held by {holder}; {requester} cannot claim it")]
    Contended {
        /// The physical net.
        net: String,
        /// The owner holding it.
        holder: String,
        /// The owner that asked.
        requester: String,
    },
    /// A pin handle from another backend's resource table.
    #[error("the handle for {signal} does not belong to this backend")]
    ForeignClaim {
        /// The endpoint of the handle.
        signal: String,
    },
    /// A numeric argument outside its allowed range.
    #[error("{what} = {value} is outside {min} to {max}")]
    OutOfRange {
        /// What the number is.
        what: String,
        /// The value given.
        value: i64,
        /// Smallest allowed.
        min: i64,
        /// Largest allowed.
        max: i64,
    },
    /// An argument that is malformed or inconsistent.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    /// The target refused the request (for SIL: an `ERROR` reply).
    #[error("the target refused the request: {code}: {message}")]
    Refused {
        /// The target's error code.
        code: String,
        /// The target's message.
        message: String,
    },
    /// A signal-level bus failure seen on the wires.
    #[error("bus: {0}")]
    Bus(#[from] BusError),
    /// The target reported something the HAL cannot interpret.
    #[error("unexpected reply: {0}")]
    Unexpected(String),
    /// Transport failure (socket closed, timeout, protocol violation).
    #[error("backend: {0}")]
    Backend(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// Failures a bus controller observes on the physical lines.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum BusError {
    /// A line was not idle when a transfer started.
    #[error("{line} reads {value} before START; the bus is not idle")]
    Busy {
        /// The line name.
        line: String,
        /// The value it read.
        value: String,
    },
    /// No target pulled SDA low in the address acknowledge slot.
    #[error("address 0x{address:02x} was not acknowledged")]
    AddressNack {
        /// The 7-bit address.
        address: u16,
    },
    /// No target pulled SDA low after a written data byte.
    #[error("data byte {index} was not acknowledged")]
    DataNack {
        /// Index of the byte within its write.
        index: usize,
    },
    /// A sampled line was neither low nor high.
    #[error("{line} reads {value}, which is not a logic level")]
    Undefined {
        /// The line name.
        line: String,
        /// What it read (`float`, `conflict`, `between`, ...).
        value: String,
    },
    /// A target held the clock low longer than allowed.
    #[error("the clock was held low for more than {timeout_ns} ns")]
    StretchTimeout {
        /// The allowed stretch, in nanoseconds.
        timeout_ns: i64,
    },
}

impl HalError {
    /// Wrap a transport error.
    ///
    /// ```
    /// let io = std::io::Error::new(std::io::ErrorKind::Other, "gone");
    /// let err = qsi_hal::HalError::backend(io);
    /// assert!(err.to_string().contains("gone"));
    /// ```
    pub fn backend(err: impl std::error::Error + Send + Sync + 'static) -> Self {
        HalError::Backend(Box::new(err))
    }

    /// True for [`HalError::Unsupported`].
    ///
    /// ```
    /// use qsi_hal::{Capability, HalError};
    /// let e = HalError::Unsupported { capability: Capability::SpiDevice, reason: "x".into() };
    /// assert!(e.is_unsupported());
    /// ```
    pub fn is_unsupported(&self) -> bool {
        matches!(self, HalError::Unsupported { .. })
    }
}
