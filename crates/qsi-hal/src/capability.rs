// e200 fork only. Not an upstream QEMU file.

//! What a backend can do, as reported by the backend itself.
//!
//! A [`CapabilitySet`] is built by the backend from what the target
//! actually advertised (for SIL: the `READY` inventory and `features`).
//! Nothing is assumed: a capability the backend did not mark supported is
//! unsupported, and [`CapabilitySet::require`] turns that into
//! [`HalError::Unsupported`] with the backend's reason.
//!
//! ```
//! use qsi_hal::{Capability, CapabilitySet, HalError};
//!
//! let mut caps = CapabilitySet::new();
//! caps.support(Capability::DigitalDrive);
//! caps.unsupported(Capability::I2cDevice, "no I2C bus model");
//! assert!(caps.require(Capability::DigitalDrive).is_ok());
//! assert!(matches!(
//!     caps.require(Capability::I2cDevice),
//!     Err(HalError::Unsupported { .. })
//! ));
//! // Never mentioned: unsupported too.
//! assert!(caps.require(Capability::SpiDevice).is_err());
//! ```

use crate::error::HalError;
use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

/// One laboratory capability, named as scenarios name it (`digital.drive`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Capability {
    /// Drive a digital level onto a board net.
    DigitalDrive,
    /// Sample the resolved level of a net or pad now.
    DigitalSample,
    /// Schedule drives at a future virtual time.
    DigitalSchedule,
    /// Receive timestamped edges of nets.
    DigitalObserve,
    /// Drive an analog voltage onto a net.
    AnalogDrive,
    /// Measure a net's voltage and the converter codes on it.
    AnalogMeasure,
    /// Play an analog waveform in target time.
    AnalogWaveform,
    /// Generate a PWM signal from the laboratory.
    PwmGenerate,
    /// Measure period and duty from observed edges.
    PwmMeasure,
    /// Configure a target timer peripheral to output PWM at a pin.
    PwmPeripheral,
    /// Inject net faults (stuck, short, open, contention, out of range).
    FaultInject,
    /// Schedule fault activation and release at virtual times.
    FaultSchedule,
    /// Reset the target and release every laboratory stimulus.
    Reset,
    /// Run in lockstep to a chosen virtual time.
    Lockstep,
    /// Receive edges batched per quantum.
    EdgeBatch,
    /// The target lists its pads with package pins.
    PadInventory,
    /// The target reports pad pull configuration.
    PadPulls,
    /// The target reports each pad's available alternate functions.
    PadAlternateFunctions,
    /// The target reports which nets are joined into one node.
    NetNodes,
    /// Bit-banged I2C controller on two board nets, edge-resolved.
    I2cBitBang,
    /// I2C transfers carried by a target bus model.
    I2cTransaction,
    /// Emulated I2C target devices attached to a bus model.
    I2cDevice,
    /// Bit-banged SPI controller on board nets, edge-resolved.
    SpiBitBang,
    /// SPI transfers carried by a target bus model.
    SpiTransaction,
    /// Emulated SPI devices attached to a bus model.
    SpiDevice,
}

impl Capability {
    /// Every capability, in a stable order.
    ///
    /// ```
    /// assert!(qsi_hal::Capability::ALL.contains(&qsi_hal::Capability::Reset));
    /// ```
    pub const ALL: [Capability; 25] = [
        Capability::DigitalDrive,
        Capability::DigitalSample,
        Capability::DigitalSchedule,
        Capability::DigitalObserve,
        Capability::AnalogDrive,
        Capability::AnalogMeasure,
        Capability::AnalogWaveform,
        Capability::PwmGenerate,
        Capability::PwmMeasure,
        Capability::PwmPeripheral,
        Capability::FaultInject,
        Capability::FaultSchedule,
        Capability::Reset,
        Capability::Lockstep,
        Capability::EdgeBatch,
        Capability::PadInventory,
        Capability::PadPulls,
        Capability::PadAlternateFunctions,
        Capability::NetNodes,
        Capability::I2cBitBang,
        Capability::I2cTransaction,
        Capability::I2cDevice,
        Capability::SpiBitBang,
        Capability::SpiTransaction,
        Capability::SpiDevice,
    ];

    /// The dotted name scenarios use.
    ///
    /// ```
    /// assert_eq!(qsi_hal::Capability::AnalogDrive.name(), "analog.drive");
    /// ```
    pub const fn name(self) -> &'static str {
        match self {
            Capability::DigitalDrive => "digital.drive",
            Capability::DigitalSample => "digital.sample",
            Capability::DigitalSchedule => "digital.schedule",
            Capability::DigitalObserve => "digital.observe",
            Capability::AnalogDrive => "analog.drive",
            Capability::AnalogMeasure => "analog.measure",
            Capability::AnalogWaveform => "analog.waveform",
            Capability::PwmGenerate => "pwm.generate",
            Capability::PwmMeasure => "pwm.measure",
            Capability::PwmPeripheral => "pwm.peripheral",
            Capability::FaultInject => "fault.inject",
            Capability::FaultSchedule => "fault.schedule",
            Capability::Reset => "reset",
            Capability::Lockstep => "sync.lockstep",
            Capability::EdgeBatch => "digital.edge_batch",
            Capability::PadInventory => "pad.inventory",
            Capability::PadPulls => "pad.pulls",
            Capability::PadAlternateFunctions => "pad.alternate_functions",
            Capability::NetNodes => "net.nodes",
            Capability::I2cBitBang => "i2c.bitbang",
            Capability::I2cTransaction => "i2c.transaction",
            Capability::I2cDevice => "i2c.device",
            Capability::SpiBitBang => "spi.bitbang",
            Capability::SpiTransaction => "spi.transaction",
            Capability::SpiDevice => "spi.device",
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Capability {
    type Err = HalError;

    /// Parse a dotted capability name.
    ///
    /// ```
    /// use qsi_hal::Capability;
    /// assert_eq!("fault.schedule".parse::<Capability>().unwrap(), Capability::FaultSchedule);
    /// assert!("warp.drive".parse::<Capability>().is_err());
    /// ```
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        Capability::ALL
            .iter()
            .copied()
            .find(|c| c.name() == s)
            .ok_or_else(|| HalError::InvalidArgument(format!("unknown capability {s}")))
    }
}

/// Whether one capability is available, and why not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Support {
    /// The backend offers it.
    Supported,
    /// The backend does not offer it, for this reason.
    Unsupported(String),
}

/// The capabilities of one connected backend.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CapabilitySet {
    entries: BTreeMap<Capability, Support>,
}

impl CapabilitySet {
    /// An empty set: everything unsupported.
    ///
    /// ```
    /// assert!(!qsi_hal::CapabilitySet::new().supports(qsi_hal::Capability::Reset));
    /// ```
    pub fn new() -> Self {
        Self::default()
    }

    /// Mark a capability supported.
    ///
    /// ```
    /// let mut caps = qsi_hal::CapabilitySet::new();
    /// caps.support(qsi_hal::Capability::Reset);
    /// assert!(caps.supports(qsi_hal::Capability::Reset));
    /// ```
    pub fn support(&mut self, capability: Capability) {
        self.entries.insert(capability, Support::Supported);
    }

    /// Mark a capability unsupported, with the reason a user will read.
    ///
    /// ```
    /// let mut caps = qsi_hal::CapabilitySet::new();
    /// caps.unsupported(qsi_hal::Capability::PadPulls, "not reported");
    /// assert!(!caps.supports(qsi_hal::Capability::PadPulls));
    /// ```
    pub fn unsupported(&mut self, capability: Capability, reason: impl Into<String>) {
        self.entries
            .insert(capability, Support::Unsupported(reason.into()));
    }

    /// Set support from a condition: supported when `ok`, else `reason`.
    ///
    /// ```
    /// let mut caps = qsi_hal::CapabilitySet::new();
    /// caps.gate(qsi_hal::Capability::Reset, false, "no reset feature");
    /// assert!(!caps.supports(qsi_hal::Capability::Reset));
    /// ```
    pub fn gate(&mut self, capability: Capability, ok: bool, reason: impl Into<String>) {
        if ok {
            self.support(capability);
        } else {
            self.unsupported(capability, reason);
        }
    }

    /// True when the capability is supported.
    ///
    /// ```
    /// assert!(!qsi_hal::CapabilitySet::new().supports(qsi_hal::Capability::Lockstep));
    /// ```
    pub fn supports(&self, capability: Capability) -> bool {
        matches!(self.entries.get(&capability), Some(Support::Supported))
    }

    /// The support entry, `Unsupported` with a generic reason when the
    /// backend never mentioned the capability.
    ///
    /// ```
    /// use qsi_hal::{Capability, CapabilitySet, Support};
    /// let caps = CapabilitySet::new();
    /// assert!(matches!(caps.get(Capability::Reset), Support::Unsupported(_)));
    /// ```
    pub fn get(&self, capability: Capability) -> Support {
        self.entries.get(&capability).cloned().unwrap_or_else(|| {
            Support::Unsupported("the backend does not report this capability".into())
        })
    }

    /// `Ok` when supported, otherwise [`HalError::Unsupported`].
    ///
    /// # Errors
    ///
    /// [`HalError::Unsupported`] with the backend's reason.
    ///
    /// ```
    /// let caps = qsi_hal::CapabilitySet::new();
    /// assert!(caps.require(qsi_hal::Capability::Reset).is_err());
    /// ```
    pub fn require(&self, capability: Capability) -> Result<(), HalError> {
        match self.get(capability) {
            Support::Supported => Ok(()),
            Support::Unsupported(reason) => Err(HalError::Unsupported { capability, reason }),
        }
    }

    /// Every capability with its support, in [`Capability::ALL`] order.
    ///
    /// ```
    /// assert_eq!(qsi_hal::CapabilitySet::new().matrix().len(), qsi_hal::Capability::ALL.len());
    /// ```
    pub fn matrix(&self) -> Vec<(Capability, Support)> {
        Capability::ALL.iter().map(|c| (*c, self.get(*c))).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip_and_are_unique() {
        let mut seen = std::collections::BTreeSet::new();
        for cap in Capability::ALL {
            assert!(seen.insert(cap.name()), "duplicate {}", cap.name());
            assert_eq!(cap.name().parse::<Capability>().unwrap(), cap);
        }
    }

    #[test]
    fn unsupported_carries_the_reason() {
        let mut caps = CapabilitySet::new();
        caps.unsupported(Capability::I2cTransaction, "no bus model in READY");
        match caps.require(Capability::I2cTransaction) {
            Err(HalError::Unsupported { capability, reason }) => {
                assert_eq!(capability, Capability::I2cTransaction);
                assert_eq!(reason, "no bus model in READY");
            }
            other => panic!("expected Unsupported, got {other:?}"),
        }
    }

    #[test]
    fn gate_overrides_previous_entry() {
        let mut caps = CapabilitySet::new();
        caps.support(Capability::Lockstep);
        caps.gate(Capability::Lockstep, false, "free-running session");
        assert!(!caps.supports(Capability::Lockstep));
    }
}
