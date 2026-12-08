//! Declarative SIL scenarios for the e200 harness.
//!
//! e200 fork only. Not an upstream QEMU file.

mod assert;
mod exec;
mod junit;
mod params;
mod rng;
mod scenario;

pub use assert::{evaluate, AssertionResult, Outcome};
pub use exec::{Channel, ExecError, Lockstep, Op};
pub use junit::write_junit;
pub use params::Parameters;
pub use rng::Rng;
pub use scenario::{load_scenario, run_scenario, Scenario, ScenarioError, ScenarioReport};
