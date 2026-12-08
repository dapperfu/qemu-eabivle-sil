// e200 fork only. Not an upstream QEMU file.

//! Fidelity levels of plan Phase 6, so a backend states what an
//! operation actually reaches instead of letting a caller assume it.
//!
//! | Level | Meaning |
//! | --- | --- |
//! | [`Fidelity::Transaction`] | Functional bus communication without edge timing |
//! | [`Fidelity::RoutedTransaction`] | Actual peripheral and pin routing enforced |
//! | [`Fidelity::EdgeResolved`] | Physical transitions observable in virtual time |
//! | [`Fidelity::FaultCoupled`] | Net faults affect transactions |
//! | [`Fidelity::HardwareCorrelated`] | Compared with physical measurements |
//!
//! ```
//! use qsi_hal::{Fidelity, FidelityReport};
//!
//! let report = FidelityReport::new()
//!     .reached(Fidelity::EdgeResolved)
//!     .missing(Fidelity::RoutedTransaction, "no bus model");
//! assert!(report.reaches(Fidelity::EdgeResolved));
//! assert!(!report.reaches(Fidelity::RoutedTransaction));
//! ```

use std::fmt;

/// One fidelity level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Fidelity {
    /// Functional bus communication without edge timing.
    Transaction,
    /// Actual peripheral and pin routing enforced.
    RoutedTransaction,
    /// Physical transitions observable in virtual time.
    EdgeResolved,
    /// Net faults affect transactions.
    FaultCoupled,
    /// Compared with physical measurements.
    HardwareCorrelated,
}

impl fmt::Display for Fidelity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Fidelity::Transaction => "transaction",
            Fidelity::RoutedTransaction => "routed transaction",
            Fidelity::EdgeResolved => "edge-resolved",
            Fidelity::FaultCoupled => "fault-coupled",
            Fidelity::HardwareCorrelated => "hardware-correlated",
        })
    }
}

/// Which levels an operation reaches, and why the others are not reached.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FidelityReport {
    /// Levels reached.
    pub reached: Vec<Fidelity>,
    /// Levels not reached, each with the reason.
    pub not_reached: Vec<(Fidelity, String)>,
}

impl FidelityReport {
    /// An empty report.
    ///
    /// ```
    /// assert!(qsi_hal::FidelityReport::new().reached.is_empty());
    /// ```
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a reached level.
    ///
    /// ```
    /// let r = qsi_hal::FidelityReport::new().reached(qsi_hal::Fidelity::Transaction);
    /// assert!(r.reaches(qsi_hal::Fidelity::Transaction));
    /// ```
    pub fn reached(mut self, level: Fidelity) -> Self {
        self.reached.push(level);
        self
    }

    /// Add a level not reached, with the reason.
    ///
    /// ```
    /// let r = qsi_hal::FidelityReport::new()
    ///     .missing(qsi_hal::Fidelity::HardwareCorrelated, "no instrument");
    /// assert_eq!(r.not_reached.len(), 1);
    /// ```
    pub fn missing(mut self, level: Fidelity, reason: impl Into<String>) -> Self {
        self.not_reached.push((level, reason.into()));
        self
    }

    /// True when `level` was reached.
    ///
    /// ```
    /// assert!(!qsi_hal::FidelityReport::new().reaches(qsi_hal::Fidelity::FaultCoupled));
    /// ```
    pub fn reaches(&self, level: Fidelity) -> bool {
        self.reached.contains(&level)
    }
}
