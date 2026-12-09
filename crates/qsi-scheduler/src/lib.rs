// SPDX-License-Identifier: GPL-2.0-or-later
//! Shared virtual-time barriers for the multi-instance SIL harness.
//!
//! e200 fork only. Not an upstream QEMU file.

mod error;
mod runner;

pub use error::SchedulerError;
pub use runner::{namespaced_observe, Scheduler, SchedulerState, StepResult};
