// e200 fork only. Not an upstream QEMU file.

//! Backend-independent laboratory HAL for the e200 SIL laboratory
//! (plan Phases 2, 3 and 6).
//!
//! This is the *host* laboratory HAL: it acts on a board from outside,
//! through its nets, the way bench instruments do. It is not the guest
//! firmware HAL that programs MCU registers, and it never reads or writes
//! guest memory or registers.
//!
//! - [`SignalName`] / [`Signal`]: typed identifiers. Names are resolved by
//!   the backend against the target's own inventory; this crate holds no
//!   pin table.
//! - [`SimTime`], [`Nanos`], [`Hertz`], [`Microvolts`], [`DutyCycle`]:
//!   explicit units. [`When`] places every stimulus in target time.
//! - [`HalError`]: structured errors; an operation a backend cannot do is
//!   [`HalError::Unsupported`], never a silent success.
//! - [`CapabilitySet`]: what the connected target offers, derived by the
//!   backend from its inventory only.
//! - [`ResourceTable`] / [`Pin`]: ownership of physical nets; aliases of
//!   a net contend, and a dropped pin gives its net back.
//! - Traits [`LabBackend`], [`DigitalIo`], [`AnalogIo`], [`PwmIo`],
//!   [`I2cBus`], [`SpiBus`].
//! - [`PadState`], [`Edge`], [`Observation`]: what the target reports,
//!   with unreported fields `None`.
//! - [`Fidelity`] / [`FidelityReport`]: what an operation reaches.
//!
//! ```
//! use qsi_hal::{Capability, CapabilitySet, SignalName};
//!
//! let name = SignalName::parse("conn:J1:2").unwrap();
//! assert_eq!(name.to_string(), "conn:J1-2");
//! let caps = CapabilitySet::new();
//! assert!(caps.require(Capability::I2cDevice).unwrap_err().is_unsupported());
//! ```

#![deny(missing_docs)]
#![deny(warnings)]

mod analog;
mod backend;
mod capability;
mod digital;
mod error;
mod fidelity;
mod i2c;
mod ids;
mod observe;
mod ownership;
mod pwm;
mod spi;
mod units;

pub use analog::{AnalogIo, AnalogMeasurement, Waveform};
pub use backend::{BackendInfo, LabBackend, SessionMode};
pub use capability::{Capability, CapabilitySet, Support};
pub use digital::{DigitalDrive, DigitalIo, DigitalLevel, Transition};
pub use error::{BusError, HalError};
pub use fidelity::{Fidelity, FidelityReport};
pub use i2c::{
    I2cAddress, I2cBus, I2cDecoder, I2cEvent, I2cFault, I2cOperation, I2cTiming, I2cTransfer,
    I2cTransferResult, RegisterDevice,
};
pub use ids::{EndpointKind, NetName, PadName, PhysicalKey, Signal, SignalName};
pub use observe::{AdcSample, Direction, Edge, LogicValue, Observation, PadState, Pull};
pub use ownership::{Owner, Pin, ResourceTable};
pub use pwm::{PwmIo, PwmMeasurement, PwmSignal};
pub use spi::{
    BitOrder, ChipSelectPolarity, SpiBus, SpiConfig, SpiDecoder, SpiDevice, SpiEvent, SpiFault,
    SpiMode, SpiNets, SpiTransferResult,
};
pub use units::{DutyCycle, Hertz, Microvolts, Nanos, SimTime, When};
