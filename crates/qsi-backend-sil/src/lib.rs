// e200 fork only. Not an upstream QEMU file.

//! SIL backend of the e200 laboratory HAL: the [`qsi_hal`] traits on the
//! QEMU `e200-sil-bridge` harness socket, through [`qsi_client`].
//!
//! - [`SilBackend`] implements [`qsi_hal::LabBackend`],
//!   [`qsi_hal::DigitalIo`], [`qsi_hal::AnalogIo`] and [`qsi_hal::PwmIo`]
//!   with `DRIVE`, `SAMPLE`, `FAULT`, `WAVE`, `CONTINUE` and `RESET`.
//! - [`SilI2c`] and [`SilSpi`] are bit-banged bus controllers on board
//!   nets; they reach edge-resolved, fault-coupled fidelity and return
//!   [`qsi_hal::HalError::Unsupported`] for device emulation, which the
//!   bridge does not model.
//!
//! Names resolve against `READY` only; capabilities come from `READY`
//! features, mode and inventory only. The host never touches guest
//! memory or registers, QMP is not used, and nothing timed uses a host
//! sleep: every stimulus carries a virtual time.

#![deny(missing_docs)]
#![deny(warnings)]

mod backend;
mod convert;
mod i2c;
mod inventory;

pub use backend::{SilBackend, SilConfig};
pub use i2c::SilI2c;
