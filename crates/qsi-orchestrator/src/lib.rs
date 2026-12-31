// SPDX-License-Identifier: GPL-2.0-or-later
//! Simulator processes of the multi-instance SIL harness.

mod can_iface;
mod error;
mod spawn;
mod status;

#[cfg(target_os = "linux")]
pub use can_iface::{check_socketcan_up, SocketCanStatus};
pub use error::OrchestratorError;
pub use spawn::{build_sim_argv, e200_sim_bin, ControllerHandle, Orchestrator, RuntimePaths};
pub use status::{ControllerState, ControllerStatus};
