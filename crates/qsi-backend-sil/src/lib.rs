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
//!
//! ```no_run
//! use qsi_backend_sil::{SilBackend, SilConfig};
//! use qsi_hal::{DigitalDrive, DigitalIo, DigitalLevel, LabBackend, Nanos, SignalName, When};
//!
//! # async fn demo() -> Result<(), qsi_hal::HalError> {
//! let qemu: qsi_client::Address = "tcp:127.0.0.1:5744".parse().unwrap();
//! let mut lab = SilBackend::connect(SilConfig::lockstep(qemu, Nanos::from_ms(1))).await?;
//! let sw = lab.resolve(&SignalName::parse("part:SW1")?)?;
//! let owner = lab.owner("button-test");
//! let pin = lab.claim(&owner, &sw)?;
//! let press = lab.now().after(Nanos::from_ms(5))?;
//! lab.drive(&pin, DigitalDrive::PushPull(DigitalLevel::High), When::At(press)).await?;
//! lab.synchronize(Some(press.after(Nanos::from_ms(1))?)).await?;
//! let edges = lab.take_edges(&sw);
//! # let _ = edges;
//! # Ok(())
//! # }
//! ```

#![deny(missing_docs)]
#![deny(warnings)]

mod backend;
mod convert;
mod i2c;
mod inventory;
mod spi;

pub use backend::{SilBackend, SilConfig};
pub use i2c::SilI2c;
pub use spi::{SilSpi, SpiLines};
