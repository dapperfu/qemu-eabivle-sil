// SPDX-License-Identifier: GPL-2.0-or-later
//! JSON Lines codec for the e200 software-in-the-loop harness.
//!
//! e200 fork only (github.com/dapperfu/qemu, branch e200-vle-mpc5744p).
//! Not an upstream QEMU file. The wire protocol is
//! `docs/system/ppc/e200-sil.rst` in the QEMU tree. This crate frames
//! those messages. It does not open a socket.

mod codec;
mod error;
mod frame;
mod request;
mod schedule;
mod units;

pub use codec::LineDecoder;
pub use error::{ErrorCode, WireError};
pub use frame::{
    check_contiguous, incoming_seqs, AdcReading, Frame, MessageKind, Observe, ProtocolError,
    SeqTracker, MAX_LINE, VERSION,
};
pub use request::{
    hello_line, reset_line, sample_line, wire_line, Continue, Drive, FaultKind, Hello, Wave,
    WaveShape,
};
pub use schedule::{Action, Schedule, Step};
pub use units::{high_ns_from_duty, parse_duration_ns, parse_period_ns, Microvolts, Voltage};
