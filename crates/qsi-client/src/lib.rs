// SPDX-License-Identifier: GPL-2.0-or-later
//! Async client for e200-sim, the simulator of e200-rs.
//!
//! One connection carries everything: pins, faults, virtual time and
//! reset. The simulator serves one client at a time.

mod address;
mod client;
mod inventory;

pub use address::{Address, Listener, ReadHalf, Stream, WriteHalf};
pub use client::{Ack, Client, DigitalState, Error, ResetDone, Submitted, WiredNet};
pub use inventory::{
    Conn, Endpoint, Inventory, Pad, Part, Ready, ReadyError, ResolveError, Resolved, Unsupported,
    VrefMap, DEFAULT_MAX_DEFERRED,
};
pub use qsi_protocol::{
    Action, AdcReading, Drive, ErrorCode, FaultKind, Hello, Microvolts, Observe, Schedule, Voltage,
    Wave, WaveShape, WireError,
};
