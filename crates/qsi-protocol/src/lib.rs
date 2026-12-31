// SPDX-License-Identifier: GPL-2.0-or-later
//! Messages of the SIL protocol, version 1, which e200-sim serves.
//!
//! The protocol is `docs/protocol.md` of e200-rs. This crate frames
//! requests and replies and converts units. It does not open a socket.

mod codec;
mod error;
mod frame;
mod request;
mod schedule;
mod units;

pub use codec::LineDecoder;
pub use error::{ErrorCode, WireError};
pub use frame::{request_line, AdcReading, Observe, ProtocolError, Reply, MAX_LINE, VERSION};
pub use request::{Drive, FaultKind, Hello, Wave, WaveShape};
pub use schedule::{Action, Schedule, Step};
pub use units::{
    count_from_wire, high_ns_from_duty, ns_from_wire, ns_to_wire, parse_duration_ns,
    parse_period_ns, Microvolts, Voltage,
};
