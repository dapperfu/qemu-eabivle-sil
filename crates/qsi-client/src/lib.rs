// SPDX-License-Identifier: GPL-2.0-or-later
//! Async client for the e200 software-in-the-loop harness socket.
//!
//! e200 fork only (github.com/dapperfu/qemu, branch e200-vle-mpc5744p).
//! Not an upstream QEMU file. Pin traffic uses the harness chardev;
//! [`qmp::Qmp`] is only for machine lifecycle.

mod address;
mod client;
mod inventory;
mod qmp;

pub use address::{Address, Listener, ReadHalf, WriteHalf};
pub use client::{Client, DigitalState, Error, Event, Submitted, DEFAULT_MAX_DEFERRED};
pub use inventory::{
    Conn, Endpoint, Inventory, Pad, Part, Ready, ReadyError, ResolveError, Resolved, Unsupported,
    VrefMap,
};
pub use qmp::Qmp;
pub use qsi_protocol::{
    Action, AdcReading, Continue, Drive, ErrorCode, FaultKind, Frame, Hello, Microvolts, Observe,
    Schedule, Voltage, Wave, WaveShape, WireError,
};
