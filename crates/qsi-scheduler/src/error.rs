// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum SchedulerError {
    #[error("{0}")]
    Message(String),
    #[error(transparent)]
    Client(#[from] qsi_client::Error),
    #[error(transparent)]
    Orchestrator(#[from] qsi_orchestrator::OrchestratorError),
    #[error(transparent)]
    Harness(#[from] qsi_harness::HarnessError),
    #[error(transparent)]
    Capture(#[from] qsi_capture::CaptureError),
}
