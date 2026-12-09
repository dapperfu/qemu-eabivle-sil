// SPDX-License-Identifier: GPL-2.0-or-later
//! Harness netlist, digital resolution and routing for multi-instance SIL.
//!
//! e200 fork only. Not an upstream QEMU file. Pin names come from each
//! controller's READY inventory; this crate never keeps a second pin database.

mod digital;
mod endpoint;
mod error;
mod resolve;
mod schema;

pub use digital::{resolve_digital, ContentionPolicy, DigitalLevel, DriverContrib, ResolveOutcome};
pub use endpoint::{parse_endpoint, EndpointKind, ParsedEndpoint};
pub use error::HarnessError;
pub use resolve::{
    parse_net_endpoints, resolve_net_drivers, resolve_nets, NetSnapshot, ResolvedEndpoint,
    ResolvedGraph, ResolvedNet,
};
pub use schema::{
    load_harness, validate_harness, BusConfig, BusType, CaptureConfig, ControllerConfig,
    HarnessConfig, NetConfig, NetType, OnContention, OnDisconnect, SimulationConfig,
    SimulationMode,
};
