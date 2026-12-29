// SPDX-License-Identifier: GPL-2.0-or-later
//! QEMU process lifecycle for the multi-instance SIL harness.
//!
//! e200 fork only. Not an upstream QEMU file.

mod can_iface;
mod error;
mod spawn;
mod status;

#[cfg(target_os = "linux")]
pub use can_iface::{check_socketcan_up, SocketCanStatus};
pub use error::OrchestratorError;
pub use spawn::{build_qemu_argv, qemu_bin, ControllerHandle, Orchestrator, RuntimePaths};
pub use status::{ControllerState, ControllerStatus};
