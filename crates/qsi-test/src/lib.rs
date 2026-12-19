// SPDX-License-Identifier: GPL-2.0-or-later
//! Declarative SIL scenarios, trace replay and plant co-simulation for
//! the e200 harness, all in lockstep virtual time.
//!
//! e200 fork only. Not an upstream QEMU file.
//!
//! - [`load_scenario`] reads YAML version 2 ([`schema`](crate::Scenario)) and
//!   migrates version 1; [`run_scenario`] runs it and reports each
//!   repetition; [`write_junit`] writes CI results.
//! - [`evaluate_checks`] evaluates assertions on recorded events, live or
//!   from a file.
//! - [`build_schedule`] and [`run_replay`] play a recorded trace as a plant.
//! - [`Plant`] co-simulates a plant model the caller computes between
//!   synchronisation points.
//! - [`Lockstep`] is the virtual-time engine underneath.

mod bus;
mod check;
mod exec;
mod junit;
mod params;
mod plant;
mod replay;
mod rng;
mod runner;
mod schema;
mod v1;

pub use bus::{i2c_ops, spi_ops, I2cAction, SpiAction};
pub use check::{evaluate_checks, AssertionResult, Check, CheckKind, EdgeKind, Outcome};
pub use exec::{Channel, ExecError, Lockstep, Op};
pub use junit::{junit_xml, write_junit};
pub use params::Parameters;
pub use plant::{Plant, SensorValue, SyncPoint};
pub use replay::{
    build_schedule, load_trace, read_csv, read_jsonl, read_vcd, run_replay, ChannelKind,
    ChannelMap, Interpolation, MissingPolicy, ReplayError, ReplayMapping, ReplayReport,
    ReplaySchedule, Sample, Trace,
};
pub use rng::Rng;
pub use runner::{run_scenario, RunOptions, ScenarioReport};
pub use schema::{
    capability_features, compile, load_scenario, load_scenario_with, missing_requirements,
    parse_scenario, Action, Assertion, CaptureSpec, Instance, LoadedScenario, OnMissing, Plan,
    Requires, Scenario, ScenarioError, Step, Timebase, WaitCond, DEFAULT_QUANTUM_NS,
    SCENARIO_VERSION,
};
