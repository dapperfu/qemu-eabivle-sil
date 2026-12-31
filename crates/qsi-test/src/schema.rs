//! Scenario schema version 2: what a YAML file says, how it is checked,
//! and the plan the runner executes.
//!
//! ```yaml
//! version: 2
//! name: analog_closed_loop_control
//! timebase: simulation          # wall and hil parse, and are refused to run
//! quantum: 1ms                  # lockstep step
//! duration: 300ms               # from the end of setup; default: last stimulus or window
//! seed: 42                      # for parameter generators
//! repeat: 3                     # whole scenario, one report each
//! requires:
//!   machine: devkit-mpc5744p    # --board, without its revision
//!   capabilities: [analog.drive, pwm.measure]
//!   pins: [net:RV1]        # must resolve in the session
//!   on_missing: skip            # or fail; never pass
//! parameters: {input_pin: "net:RV1"}
//! aliases: {OUT: pad:PC12}
//! capture: {channels: [OUT], analog: ["${input_pin}"], output: run.jsonl}
//! setup:
//!   - reset: true
//!   - wait_until: {pin: OUT, equals: high, timeout: 50ms}
//! stimuli:
//!   - at: 10ms
//!     analog: {pin: "${input_pin}", voltage: 1.0V}
//!   - at: 200ms
//!     fault: {pin: "${input_pin}", type: short_gnd, duration: 50ms}
//! assertions:
//!   - name: duty
//!     window: {start: 50ms, end: 100ms}
//!     pwm: {pin: OUT, active: low, duty_cycle: {min: 29%, max: 31%}}
//! teardown:
//!   - release_all: true
//! ```
//!
//! Every time in `stimuli` and `window` counts from the end of `setup`
//! (t0), in virtual nanoseconds. Version 1 files are migrated by
//! [`crate::v1`].

use crate::bus::{i2c_ops, spi_ops, I2cAction, SpiAction};
use crate::check::{Check, CheckKind, EdgeKind};
use crate::exec::Op;
use crate::params::Parameters;
use crate::rng::Rng;
use qsi_client::{DigitalState, FaultKind, Inventory, Ready, Wave, WaveShape};
use qsi_protocol::{high_ns_from_duty, parse_duration_ns, parse_period_ns, Microvolts};
use serde::Deserialize;
use serde_yaml::{Mapping, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use thiserror::Error;

/// The schema version this module reads.
pub const SCENARIO_VERSION: u32 = 2;

/// Default lockstep quantum: 1 ms, the default of a session.
pub const DEFAULT_QUANTUM_NS: i64 = 1_000_000;

/// Why a scenario cannot be loaded or run.
#[derive(Debug, Error)]
pub enum ScenarioError {
    /// Reading the file.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// YAML syntax or a field of the wrong type.
    #[error(transparent)]
    Yaml(#[from] serde_yaml::Error),
    /// The harness connection.
    #[error(transparent)]
    Client(#[from] qsi_client::Error),
    /// A value the schema does not allow.
    #[error("{0}")]
    Invalid(String),
}

impl ScenarioError {
    pub(crate) fn invalid(msg: impl Into<String>) -> Self {
        Self::Invalid(msg.into())
    }
}

/// Which clock a scenario's times are in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Timebase {
    /// Virtual time in lockstep. The only one with a backend.
    #[default]
    Simulation,
    /// Host monotonic time, for a hardware bench.
    Wall,
    /// Instrument time of a hardware-in-the-loop fixture.
    Hil,
}

impl Timebase {
    /// The refusal for a timebase that has no backend in this build.
    pub fn backend_error(self) -> Option<String> {
        match self {
            Timebase::Simulation => None,
            Timebase::Wall => Some(
                "timebase wall needs a HIL backend, and there is no HIL backend yet; \
                 only timebase simulation runs"
                    .into(),
            ),
            Timebase::Hil => Some(
                "timebase hil needs a HIL backend, and there is no HIL backend yet; \
                 only timebase simulation runs"
                    .into(),
            ),
        }
    }
}

/// What a scenario needs from the machine, checked against the session.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requires {
    /// The simulated `machine`, for example `devkit-mpc5744p`.
    #[serde(default)]
    pub machine: Option<String>,
    /// The simulated `board`.
    #[serde(default)]
    pub board: Option<String>,
    /// The simulated `soc`.
    #[serde(default)]
    pub soc: Option<String>,
    /// Capability names; see [`capability_features`].
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Signal names that must resolve in the session.
    #[serde(default)]
    pub pins: Vec<String>,
    /// What a miss makes of the result.
    #[serde(default)]
    pub on_missing: OnMissing,
}

/// The result of a scenario whose requirements the session does not meet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnMissing {
    /// Reported as skipped, with the reason.
    #[default]
    Skip,
    /// Reported as failed, with the reason.
    Fail,
}

/// Channels to record. Assertion pins are always recorded as well.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureSpec {
    /// Signals whose OBSERVE events are kept.
    #[serde(default)]
    pub channels: Vec<String>,
    /// Signals also SAMPLEd at every lockstep boundary, for their voltage.
    #[serde(default)]
    pub analog: Vec<String>,
    /// File to write, by extension: `.vcd`, `.csv`, else JSON Lines.
    #[serde(default)]
    pub output: Option<String>,
}

/// A digital level or a button/pot raw value on a signal.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DigitalAction {
    /// Signal name.
    pub pin: String,
    /// `high`, `low`, `z`, `open-drain-low`, `open-drain-release`.
    pub value: String,
    /// Released this long after it was applied.
    #[serde(default)]
    pub duration: Option<String>,
}

/// A raw `DRIVE` value: a button (0 or 1) or a potentiometer (0 to 4095).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawAction {
    /// Signal name, `part:...`.
    pub pin: String,
    /// The raw value.
    pub value: i64,
    /// Released this long after it was applied.
    #[serde(default)]
    pub duration: Option<String>,
}

/// An analog voltage on a signal.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalogAction {
    /// Signal name.
    pub pin: String,
    /// `1.0V`, `500mV`, `2500000uV`.
    pub voltage: String,
    /// Released this long after it was applied.
    #[serde(default)]
    pub duration: Option<String>,
}

/// A fault on a signal.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaultAction {
    /// Signal name.
    pub pin: String,
    /// `stuck_low`, `stuck_high`, `short_gnd`, `short_supply`, `open`,
    /// `contention`, `analog_out_of_range`, `none`.
    #[serde(rename = "type")]
    pub kind: String,
    /// Millivolts, for `analog_out_of_range`.
    #[serde(default)]
    pub mv: Option<i64>,
    /// Cleared (FAULT `none`) this long after it was applied.
    #[serde(default)]
    pub duration: Option<String>,
}

/// A square wave (`WAVE`).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PwmAction {
    /// Signal name.
    pub pin: String,
    /// `1kHz`.
    pub frequency: String,
    /// `25%`.
    pub duty: String,
    /// Number of periods; or give `duration`.
    #[serde(default)]
    pub count: Option<u64>,
    /// Length of the wave, a whole number of periods.
    #[serde(default)]
    pub duration: Option<String>,
    /// Let go of the signal when the wave ends. Default true.
    #[serde(default = "yes")]
    pub release: bool,
}

fn yes() -> bool {
    true
}

/// Wait in setup or teardown until a signal meets a condition.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaitUntil {
    /// Signal name.
    pub pin: String,
    /// Digital level to wait for.
    #[serde(default)]
    pub equals: Option<String>,
    /// Voltage range to wait for.
    #[serde(default)]
    pub min: Option<String>,
    /// Voltage range to wait for.
    #[serde(default)]
    pub max: Option<String>,
    /// Virtual time after which the scenario fails.
    pub timeout: String,
    /// How often to look; default the quantum.
    #[serde(default)]
    pub poll: Option<String>,
}

/// One entry of `setup`, `stimuli` or `teardown`. Exactly one action.
/// `at` is required in `stimuli` and refused elsewhere.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    /// Time from t0, `stimuli` only.
    #[serde(default)]
    pub at: Option<String>,
    /// Label for reports.
    #[serde(default)]
    pub name: Option<String>,
    /// Digital drive.
    #[serde(default)]
    pub digital: Option<DigitalAction>,
    /// Raw drive of a part.
    #[serde(default)]
    pub raw: Option<RawAction>,
    /// Analog drive.
    #[serde(default)]
    pub analog: Option<AnalogAction>,
    /// Fault injection.
    #[serde(default)]
    pub fault: Option<FaultAction>,
    /// Harness PWM (`WAVE`).
    #[serde(default)]
    pub pwm: Option<PwmAction>,
    /// Let go of one signal.
    #[serde(default)]
    pub release: Option<String>,
    /// `RESET` the machine and the plant.
    #[serde(default)]
    pub reset: Option<bool>,
    /// Start recording (setup/teardown).
    #[serde(default)]
    pub capture: Option<CaptureSpec>,
    /// Stop recording (setup/teardown).
    #[serde(default)]
    pub capture_stop: Option<bool>,
    /// Advance virtual time (setup/teardown).
    #[serde(default)]
    pub wait: Option<String>,
    /// Conditional wait with timeout (setup/teardown).
    #[serde(default)]
    pub wait_until: Option<WaitUntil>,
    /// Let go of every drive and fault the scenario applied.
    #[serde(default)]
    pub release_all: Option<bool>,
    /// I2C transaction played on SDA/SCL (`stimuli` only).
    #[serde(default)]
    pub i2c: Option<I2cAction>,
    /// SPI transfer played on SCK/MOSI/CS (`stimuli` only).
    #[serde(default)]
    pub spi: Option<SpiAction>,
}

/// An assertion window, from t0.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Window {
    /// Start, inclusive.
    pub start: String,
    /// End, inclusive.
    pub end: String,
}

/// A bound pair; either may be left out.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Range {
    /// Lower bound, inclusive.
    #[serde(default)]
    pub min: Option<String>,
    /// Upper bound, inclusive.
    #[serde(default)]
    pub max: Option<String>,
}

/// Digital checks: a held level, or an edge count.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DigitalCheck {
    /// Signal name.
    pub pin: String,
    /// Level held through the whole window.
    #[serde(default)]
    pub equals: Option<String>,
    /// Number of edges in the window.
    #[serde(default)]
    pub edges: Option<EdgeCount>,
}

/// Edge count bounds.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeCount {
    /// `rising`, `falling` or `any` (default).
    #[serde(default)]
    pub edge: Option<String>,
    /// At least this many.
    #[serde(default)]
    pub min: Option<u64>,
    /// At most this many.
    #[serde(default)]
    pub max: Option<u64>,
}

/// Every voltage in the window within a range.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalogCheck {
    /// Signal name.
    pub pin: String,
    /// Lowest voltage allowed.
    #[serde(default)]
    pub min: Option<String>,
    /// Highest voltage allowed.
    #[serde(default)]
    pub max: Option<String>,
}

/// PWM timing measured from edges (`qsi_capture::measure_channel`).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PwmCheck {
    /// Signal name.
    pub pin: String,
    /// Level that counts as the on time: `high` (default) or `low`.
    #[serde(default)]
    pub active: Option<String>,
    /// `19%` to `21%`.
    #[serde(default)]
    pub duty_cycle: Option<Range>,
    /// `99Hz` to `101Hz`.
    #[serde(default)]
    pub frequency: Option<Range>,
    /// `9.9ms` to `10.1ms`.
    #[serde(default)]
    pub period: Option<Range>,
}

/// One assertion. Exactly one of `digital`, `analog`, `pwm`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assertion {
    /// Label for reports.
    #[serde(default)]
    pub name: Option<String>,
    /// Default: t0 to the end of the stimulus phase.
    #[serde(default)]
    pub window: Option<Window>,
    /// Digital check.
    #[serde(default)]
    pub digital: Option<DigitalCheck>,
    /// Analog check.
    #[serde(default)]
    pub analog: Option<AnalogCheck>,
    /// PWM check.
    #[serde(default)]
    pub pwm: Option<PwmCheck>,
}

/// A version 2 scenario after parameter substitution.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    /// Always 2 here.
    pub version: u32,
    /// Test case name.
    pub name: String,
    /// Free text.
    #[serde(default)]
    pub description: Option<String>,
    /// Clock of every time in the file.
    #[serde(default)]
    pub timebase: Timebase,
    /// Length of the stimulus phase from t0.
    #[serde(default)]
    pub duration: Option<String>,
    /// Lockstep quantum.
    #[serde(default)]
    pub quantum: Option<String>,
    /// Seed of parameter generators; 0 when left out.
    #[serde(default)]
    pub seed: Option<u64>,
    /// How many times to run the scenario.
    #[serde(default)]
    pub repeat: Option<u32>,
    /// Checked against the session before anything is driven.
    #[serde(default)]
    pub requires: Requires,
    /// Kept as written; see [`Parameters`].
    #[serde(default)]
    pub parameters: Mapping,
    /// Short names for signals.
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
    /// What to record.
    #[serde(default)]
    pub capture: Option<CaptureSpec>,
    /// Untimed actions before t0.
    #[serde(default)]
    pub setup: Vec<Action>,
    /// Timed actions from t0.
    #[serde(default)]
    pub stimuli: Vec<Action>,
    /// Checks on the recording.
    #[serde(default)]
    pub assertions: Vec<Assertion>,
    /// Untimed actions after the stimulus phase.
    #[serde(default)]
    pub teardown: Vec<Action>,
}

/// A scenario file as loaded: the template before parameter substitution,
/// plus what is fixed for every repetition.
#[derive(Clone, Debug)]
pub struct LoadedScenario {
    /// File it came from, when there is one.
    pub path: Option<PathBuf>,
    /// The version written in the file (1 is migrated).
    pub source_version: u32,
    /// Test case name.
    pub name: String,
    /// Clock of the scenario.
    pub timebase: Timebase,
    /// Seed of generators.
    pub seed: u64,
    /// Number of repetitions.
    pub repeat: u32,
    template: Value,
    overrides: BTreeMap<String, String>,
}

/// One repetition, ready to run.
#[derive(Clone, Debug)]
pub struct Instance {
    /// Repetition number, from 0.
    pub repetition: u32,
    /// Parameter values of this repetition.
    pub parameters: Parameters,
    /// The scenario with parameters substituted.
    pub scenario: Scenario,
    /// What the runner executes.
    pub plan: Plan,
}

/// Load a scenario file (version 1 or 2).
///
/// # Errors
///
/// I/O, YAML, an unsupported version or anything [`LoadedScenario::instantiate`]
/// refuses for repetition 0.
pub fn load_scenario(path: impl AsRef<Path>) -> Result<LoadedScenario, ScenarioError> {
    load_scenario_with(path, &BTreeMap::new())
}

/// [`load_scenario`] with command-line parameter overrides.
///
/// # Errors
///
/// As [`load_scenario`]; an override for an undefined parameter.
pub fn load_scenario_with(
    path: impl AsRef<Path>,
    overrides: &BTreeMap<String, String>,
) -> Result<LoadedScenario, ScenarioError> {
    let path = path.as_ref();
    let text = std::fs::read_to_string(path)?;
    let mut sc = parse_scenario(&text, overrides)
        .map_err(|e| ScenarioError::invalid(format!("{}: {e}", path.display())))?;
    sc.path = Some(path.to_path_buf());
    Ok(sc)
}

/// Parse scenario text (version 1 or 2) and check repetition 0.
///
/// # Errors
///
/// As [`load_scenario_with`].
///
/// # Examples
///
/// ```
/// let sc = qsi_test::parse_scenario(
///     "version: 2\nname: t\nduration: 1ms\n",
///     &Default::default(),
/// )
/// .unwrap();
/// assert_eq!(sc.name, "t");
/// ```
pub fn parse_scenario(
    text: &str,
    overrides: &BTreeMap<String, String>,
) -> Result<LoadedScenario, ScenarioError> {
    let raw: Value = serde_yaml::from_str(text)?;
    let version = raw
        .get("version")
        .and_then(Value::as_u64)
        .ok_or_else(|| ScenarioError::invalid("the scenario has no integer version"))?;
    let template = match version {
        1 => crate::v1::migrate_text(text)?,
        2 => raw,
        v => {
            return Err(ScenarioError::invalid(format!(
                "scenario version {v} is not supported; this runner reads 1 and 2"
            )))
        }
    };
    let name = template
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| ScenarioError::invalid("the scenario has no name"))?
        .to_string();
    let seed = match template.get("seed") {
        None | Some(Value::Null) => 0,
        Some(v) => v
            .as_u64()
            .ok_or_else(|| ScenarioError::invalid("seed is not a non-negative integer"))?,
    };
    let loaded = LoadedScenario {
        path: None,
        source_version: version as u32,
        name,
        timebase: Timebase::Simulation,
        seed,
        repeat: 1,
        template,
        overrides: overrides.clone(),
    };
    let first = loaded.instantiate(0)?;
    Ok(LoadedScenario {
        timebase: first.scenario.timebase,
        repeat: first.scenario.repeat.unwrap_or(1),
        ..loaded
    })
}

impl LoadedScenario {
    /// Substitute the parameters of `repetition` and compile the plan.
    ///
    /// # Errors
    ///
    /// Parameter, schema or validation errors, naming the field.
    pub fn instantiate(&self, repetition: u32) -> Result<Instance, ScenarioError> {
        let defs = self
            .template
            .get("parameters")
            .cloned()
            .unwrap_or(Value::Null);
        let defs = match defs {
            Value::Null => Mapping::new(),
            Value::Mapping(m) => m,
            _ => return Err(ScenarioError::invalid("parameters is not a mapping")),
        };
        let mut rng = Rng::for_repetition(self.seed, repetition);
        let parameters = Parameters::resolve(&defs, &self.overrides, &mut rng)
            .map_err(ScenarioError::Invalid)?;
        let mut tree = self.template.clone();
        parameters
            .substitute_tree(&mut tree)
            .map_err(ScenarioError::Invalid)?;
        let scenario: Scenario = serde_yaml::from_value(tree)?;
        if scenario.version != SCENARIO_VERSION {
            return Err(ScenarioError::invalid(format!(
                "scenario version {} after migration",
                scenario.version
            )));
        }
        if scenario.repeat == Some(0) {
            return Err(ScenarioError::invalid("repeat is at least 1"));
        }
        let plan = compile(&scenario)?;
        Ok(Instance {
            repetition,
            parameters,
            scenario,
            plan,
        })
    }

    /// Test case name of a repetition: the name, with `[n]` when the
    /// scenario repeats.
    pub fn case_name(&self, repetition: u32) -> String {
        if self.repeat > 1 {
            format!("{}[{repetition}]", self.name)
        } else {
            self.name.clone()
        }
    }
}

/// A step of setup or teardown.
#[derive(Clone, Debug)]
pub enum Step {
    /// Apply now.
    Op(Op),
    /// Advance virtual time.
    Wait(i64),
    /// Advance until a condition holds, or fail.
    WaitUntil(WaitCond),
    /// Start recording these channels (and the assertion channels).
    CaptureStart(CaptureSpec),
    /// Stop recording.
    CaptureStop,
    /// Release every drive and clear every fault the scenario applied.
    ReleaseAll,
}

/// A condition [`Step::WaitUntil`] polls.
#[derive(Clone, Debug)]
pub struct WaitCond {
    /// Signal name, aliases applied.
    pub pin: String,
    /// Digital level.
    pub equals: Option<String>,
    /// Inclusive microvolt range.
    pub uv: Option<(i64, i64)>,
    /// Give up after this long.
    pub timeout_ns: i64,
    /// Look this often.
    pub poll_ns: i64,
}

/// What the runner executes for one repetition.
#[derive(Clone, Debug)]
pub struct Plan {
    /// Lockstep quantum.
    pub quantum_ns: i64,
    /// Length of the stimulus phase.
    pub duration_ns: i64,
    /// Before t0.
    pub setup: Vec<Step>,
    /// From t0: (offset, op), in time order, ties in written order.
    pub timeline: Vec<(i64, Op)>,
    /// After the stimulus phase.
    pub teardown: Vec<Step>,
    /// Assertions, windows relative to t0.
    pub checks: Vec<Check>,
    /// Recording from t0 when setup starts none.
    pub capture: CaptureSpec,
    /// Session features the actions themselves need.
    pub implied_features: BTreeSet<String>,
    /// From the scenario.
    pub requires: Requires,
}

fn alias(aliases: &BTreeMap<String, String>, name: &str) -> String {
    aliases
        .get(name)
        .cloned()
        .unwrap_or_else(|| name.to_string())
}

fn dur(field: &str, text: &str) -> Result<i64, ScenarioError> {
    parse_duration_ns(text).map_err(|e| ScenarioError::invalid(format!("{field}: {e}")))
}

fn volts(field: &str, text: &str) -> Result<i64, ScenarioError> {
    Microvolts::parse(text)
        .map(Microvolts::get)
        .map_err(|e| ScenarioError::invalid(format!("{field}: {e}")))
}

/// Check a scenario and turn it into a [`Plan`].
///
/// # Errors
///
/// The first field that does not parse or does not make sense.
pub fn compile(sc: &Scenario) -> Result<Plan, ScenarioError> {
    let a = &sc.aliases;
    let quantum_ns = match &sc.quantum {
        Some(q) => dur("quantum", q)?,
        None => DEFAULT_QUANTUM_NS,
    };
    if quantum_ns <= 0 {
        return Err(ScenarioError::invalid("quantum is not positive"));
    }
    let mut implied = BTreeSet::new();
    implied.insert("lockstep".to_string());

    let setup = compile_steps("setup", &sc.setup, a, quantum_ns, &mut implied)?;
    let teardown = compile_steps("teardown", &sc.teardown, a, quantum_ns, &mut implied)?;

    let mut timeline: Vec<(i64, usize, Op)> = Vec::new();
    for (i, s) in sc.stimuli.iter().enumerate() {
        let field = format!("stimuli[{i}]");
        let at =
            s.at.as_deref()
                .ok_or_else(|| ScenarioError::invalid(format!("{field}: a stimulus needs at")))?;
        let at = dur(&format!("{field}.at"), at)?;
        for (off, op) in timed_ops(&field, s, a, &mut implied)? {
            let n = timeline.len();
            timeline.push((at + off, n, op));
        }
    }
    timeline.sort_by_key(|(t, n, _)| (*t, *n));
    let timeline: Vec<(i64, Op)> = timeline.into_iter().map(|(t, _, op)| (t, op)).collect();

    let mut checks = Vec::new();
    for (i, x) in sc.assertions.iter().enumerate() {
        checks.push(compile_check(i, x, a)?);
    }

    let last_stim = timeline.iter().map(|(t, _)| *t).max().unwrap_or(0);
    let last_window = checks
        .iter()
        .filter_map(|c| c.window.map(|(_, e)| e))
        .max()
        .unwrap_or(0);
    let duration_ns = match &sc.duration {
        Some(d) => dur("duration", d)?,
        None => last_stim.max(last_window),
    };
    if duration_ns <= 0 && !checks.is_empty() {
        return Err(ScenarioError::invalid(
            "duration is needed: no stimulus or window sets the length",
        ));
    }
    for c in &checks {
        if let Some((_, end)) = c.window {
            if end > duration_ns {
                return Err(ScenarioError::invalid(format!(
                    "assertion {}: window ends after duration",
                    c.name
                )));
            }
        }
    }

    let mut capture = sc.capture.clone().unwrap_or_default();
    capture.channels = capture.channels.iter().map(|p| alias(a, p)).collect();
    capture.analog = capture.analog.iter().map(|p| alias(a, p)).collect();
    for ch in capture.analog.clone() {
        if !capture.channels.contains(&ch) {
            capture.channels.push(ch);
        }
    }

    let mut requires = sc.requires.clone();
    requires.pins = requires.pins.iter().map(|p| alias(a, p)).collect();
    for cap in &requires.capabilities {
        if cap.trim().is_empty() {
            return Err(ScenarioError::invalid("requires.capabilities: empty name"));
        }
    }

    Ok(Plan {
        quantum_ns,
        duration_ns,
        setup,
        timeline,
        teardown,
        checks,
        capture,
        implied_features: implied,
        requires,
    })
}

fn count_actions(s: &Action) -> usize {
    [
        s.digital.is_some(),
        s.raw.is_some(),
        s.analog.is_some(),
        s.fault.is_some(),
        s.pwm.is_some(),
        s.release.is_some(),
        s.reset.is_some(),
        s.capture.is_some(),
        s.capture_stop.is_some(),
        s.wait.is_some(),
        s.wait_until.is_some(),
        s.release_all.is_some(),
        s.i2c.is_some(),
        s.spi.is_some(),
    ]
    .iter()
    .filter(|x| **x)
    .count()
}

fn digital_state(field: &str, v: &str) -> Result<DigitalState, ScenarioError> {
    DigitalState::parse(v).map_err(|e| ScenarioError::invalid(format!("{field}: {e}")))
}

/// The ops one stimulus expands to, each with its offset from `at`.
fn timed_ops(
    field: &str,
    s: &Action,
    a: &BTreeMap<String, String>,
    implied: &mut BTreeSet<String>,
) -> Result<Vec<(i64, Op)>, ScenarioError> {
    if count_actions(s) != 1 {
        return Err(ScenarioError::invalid(format!(
            "{field}: a stimulus has exactly one of digital, raw, analog, fault, pwm, i2c, spi, release, reset"
        )));
    }
    let release_after =
        |pin: &str, d: &Option<String>, sub: &str| -> Result<Option<(i64, Op)>, ScenarioError> {
            match d {
                Some(d) => {
                    let ns = dur(&format!("{field}.{sub}.duration"), d)?;
                    if ns <= 0 {
                        return Err(ScenarioError::invalid(format!(
                            "{field}.{sub}.duration is not positive"
                        )));
                    }
                    Ok(Some((ns, Op::Release { pin: pin.into() })))
                }
                None => Ok(None),
            }
        };
    let mut out = Vec::new();
    if let Some(d) = &s.digital {
        implied.insert("drive".into());
        let pin = alias(a, &d.pin);
        let state = digital_state(&format!("{field}.digital.value"), &d.value)?;
        out.push((
            0,
            Op::Digital {
                pin: pin.clone(),
                state,
            },
        ));
        out.extend(release_after(&pin, &d.duration, "digital")?);
    } else if let Some(r) = &s.raw {
        implied.insert("drive".into());
        let pin = alias(a, &r.pin);
        out.push((
            0,
            Op::Raw {
                pin: pin.clone(),
                value: r.value,
            },
        ));
        out.extend(release_after(&pin, &r.duration, "raw")?);
    } else if let Some(v) = &s.analog {
        implied.insert("drive".into());
        let pin = alias(a, &v.pin);
        let uv = volts(&format!("{field}.analog.voltage"), &v.voltage)?;
        out.push((
            0,
            Op::Analog {
                pin: pin.clone(),
                uv: Microvolts(uv),
            },
        ));
        out.extend(release_after(&pin, &v.duration, "analog")?);
    } else if let Some(f) = &s.fault {
        implied.insert("fault".into());
        let pin = alias(a, &f.pin);
        let kind = FaultKind::parse(&f.kind)
            .map_err(|e| ScenarioError::invalid(format!("{field}.fault.type: {e}")))?;
        if kind == FaultKind::AnalogOutOfRange && f.mv.is_none() {
            return Err(ScenarioError::invalid(format!(
                "{field}.fault: analog_out_of_range needs mv"
            )));
        }
        out.push((
            0,
            Op::Fault {
                pin: pin.clone(),
                kind,
                mv: f.mv,
            },
        ));
        if let Some(d) = &f.duration {
            let ns = dur(&format!("{field}.fault.duration"), d)?;
            if ns <= 0 {
                return Err(ScenarioError::invalid(format!(
                    "{field}.fault.duration is not positive"
                )));
            }
            out.push((
                ns,
                Op::Fault {
                    pin,
                    kind: FaultKind::None,
                    mv: None,
                },
            ));
        }
    } else if let Some(p) = &s.pwm {
        implied.insert("wave".into());
        out.push((
            0,
            Op::Wave {
                pin: alias(a, &p.pin),
                wave: pwm_wave(field, p)?,
            },
        ));
    } else if let Some(b) = &s.i2c {
        implied.insert("drive".into());
        let b = I2cAction {
            sda: alias(a, &b.sda),
            scl: alias(a, &b.scl),
            ..b.clone()
        };
        out.extend(i2c_ops(field, &b).map_err(ScenarioError::invalid)?);
    } else if let Some(b) = &s.spi {
        implied.insert("drive".into());
        let b = SpiAction {
            sck: alias(a, &b.sck),
            mosi: alias(a, &b.mosi),
            cs: alias(a, &b.cs),
            ..b.clone()
        };
        out.extend(spi_ops(field, &b).map_err(ScenarioError::invalid)?);
    } else if let Some(pin) = &s.release {
        implied.insert("drive".into());
        out.push((0, Op::Release { pin: alias(a, pin) }));
    } else if let Some(r) = s.reset {
        if !r {
            return Err(ScenarioError::invalid(format!(
                "{field}: reset: false does nothing"
            )));
        }
        implied.insert("reset".into());
        out.push((0, Op::Reset));
    } else {
        return Err(ScenarioError::invalid(format!(
            "{field}: capture, wait, wait_until and release_all belong in setup or teardown"
        )));
    }
    Ok(out)
}

fn pwm_wave(field: &str, p: &PwmAction) -> Result<Wave, ScenarioError> {
    let period_ns = parse_period_ns(&p.frequency)
        .map_err(|e| ScenarioError::invalid(format!("{field}.pwm.frequency: {e}")))?;
    let high_ns = high_ns_from_duty(&p.duty, period_ns)
        .map_err(|e| ScenarioError::invalid(format!("{field}.pwm.duty: {e}")))?;
    let count = match (p.count, &p.duration) {
        (Some(c), None) => c,
        (None, Some(d)) => {
            let ns = dur(&format!("{field}.pwm.duration"), d)?;
            if ns % period_ns != 0 {
                return Err(ScenarioError::invalid(format!(
                    "{field}.pwm.duration is not a whole number of {period_ns} ns periods"
                )));
            }
            (ns / period_ns) as u64
        }
        _ => {
            return Err(ScenarioError::invalid(format!(
                "{field}.pwm: give count or duration"
            )))
        }
    };
    if count == 0 {
        return Err(ScenarioError::invalid(format!("{field}.pwm: zero periods")));
    }
    Ok(Wave {
        shape: WaveShape::Square {
            period_ns,
            high_ns,
            count,
        },
        release: p.release,
    })
}

fn compile_steps(
    section: &str,
    steps: &[Action],
    a: &BTreeMap<String, String>,
    quantum_ns: i64,
    implied: &mut BTreeSet<String>,
) -> Result<Vec<Step>, ScenarioError> {
    let mut out = Vec::new();
    for (i, s) in steps.iter().enumerate() {
        let field = format!("{section}[{i}]");
        if s.at.is_some() {
            return Err(ScenarioError::invalid(format!(
                "{field}: at is for stimuli; {section} runs in order"
            )));
        }
        if count_actions(s) != 1 {
            return Err(ScenarioError::invalid(format!(
                "{field}: a step has exactly one action"
            )));
        }
        if s.i2c.is_some() || s.spi.is_some() {
            return Err(ScenarioError::invalid(format!(
                "{field}: i2c and spi take virtual time; put them in stimuli with at"
            )));
        }
        if let Some(c) = &s.capture {
            let mut c = c.clone();
            c.channels = c.channels.iter().map(|p| alias(a, p)).collect();
            c.analog = c.analog.iter().map(|p| alias(a, p)).collect();
            for ch in c.analog.clone() {
                if !c.channels.contains(&ch) {
                    c.channels.push(ch);
                }
            }
            out.push(Step::CaptureStart(c));
        } else if s.capture_stop.is_some() {
            out.push(Step::CaptureStop);
        } else if let Some(w) = &s.wait {
            out.push(Step::Wait(dur(&format!("{field}.wait"), w)?));
        } else if let Some(w) = &s.wait_until {
            let f = format!("{field}.wait_until");
            let uv = match (&w.min, &w.max) {
                (None, None) => None,
                (lo, hi) => Some((
                    lo.as_deref()
                        .map(|v| volts(&f, v))
                        .transpose()?
                        .unwrap_or(i64::MIN),
                    hi.as_deref()
                        .map(|v| volts(&f, v))
                        .transpose()?
                        .unwrap_or(i64::MAX),
                )),
            };
            if w.equals.is_some() == uv.is_some() {
                return Err(ScenarioError::invalid(format!(
                    "{f}: give equals, or min/max"
                )));
            }
            if let Some(e) = &w.equals {
                level_name(&f, e)?;
            }
            implied.insert("sample".into());
            let timeout_ns = dur(&format!("{f}.timeout"), &w.timeout)?;
            let poll_ns = match &w.poll {
                Some(p) => dur(&format!("{f}.poll"), p)?,
                None => quantum_ns,
            };
            if poll_ns <= 0 || timeout_ns <= 0 {
                return Err(ScenarioError::invalid(format!(
                    "{f}: timeout and poll are positive"
                )));
            }
            out.push(Step::WaitUntil(WaitCond {
                pin: alias(a, &w.pin),
                equals: w.equals.clone(),
                uv,
                timeout_ns,
                poll_ns,
            }));
        } else if let Some(r) = s.release_all {
            if r {
                out.push(Step::ReleaseAll);
            }
        } else {
            for (off, op) in timed_ops(&field, s, a, implied)? {
                if off != 0 {
                    return Err(ScenarioError::invalid(format!(
                        "{field}: duration is for stimuli; use a wait and a release in {section}"
                    )));
                }
                out.push(Step::Op(op));
            }
        }
    }
    Ok(out)
}

fn level_name(field: &str, v: &str) -> Result<(), ScenarioError> {
    match v.to_ascii_lowercase().as_str() {
        "high" | "low" | "1" | "0" | "on" | "off" | "float" | "z" | "periph" | "conflict"
        | "between" => Ok(()),
        other => Err(ScenarioError::invalid(format!(
            "{field}: {other} is not a level"
        ))),
    }
}

fn percent(field: &str, s: &str) -> Result<f64, ScenarioError> {
    let t = s.trim();
    let num = t
        .strip_suffix('%')
        .ok_or_else(|| ScenarioError::invalid(format!("{field}: {s} is not a percent")))?;
    num.trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && (0.0..=100.0).contains(v))
        .map(|v| v / 100.0)
        .ok_or_else(|| ScenarioError::invalid(format!("{field}: {s} is not 0% to 100%")))
}

/// `99Hz`, `1.5kHz`, `2MHz` as hertz.
pub(crate) fn hertz(field: &str, s: &str) -> Result<f64, ScenarioError> {
    let t = s.trim().replace(' ', "");
    let (num, scale) = if let Some(n) = t.strip_suffix("MHz") {
        (n, 1e6)
    } else if let Some(n) = t.strip_suffix("kHz") {
        (n, 1e3)
    } else if let Some(n) = t.strip_suffix("Hz") {
        (n, 1.0)
    } else {
        return Err(ScenarioError::invalid(format!(
            "{field}: {s} needs Hz, kHz or MHz"
        )));
    };
    num.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|v| v * scale)
        .ok_or_else(|| ScenarioError::invalid(format!("{field}: {s} is not a frequency")))
}

fn range_f64(
    field: &str,
    r: &Range,
    parse: impl Fn(&str, &str) -> Result<f64, ScenarioError>,
    lo_default: f64,
    hi_default: f64,
) -> Result<(f64, f64), ScenarioError> {
    let lo = r.min.as_deref().map(|v| parse(field, v)).transpose()?;
    let hi = r.max.as_deref().map(|v| parse(field, v)).transpose()?;
    if lo.is_none() && hi.is_none() {
        return Err(ScenarioError::invalid(format!("{field}: give min or max")));
    }
    let (lo, hi) = (lo.unwrap_or(lo_default), hi.unwrap_or(hi_default));
    if lo > hi {
        return Err(ScenarioError::invalid(format!("{field}: min is above max")));
    }
    Ok((lo, hi))
}

fn compile_check(
    i: usize,
    x: &Assertion,
    a: &BTreeMap<String, String>,
) -> Result<Check, ScenarioError> {
    let field = format!("assertions[{i}]");
    let kinds = [x.digital.is_some(), x.analog.is_some(), x.pwm.is_some()];
    if kinds.iter().filter(|k| **k).count() != 1 {
        return Err(ScenarioError::invalid(format!(
            "{field}: an assertion has exactly one of digital, analog, pwm"
        )));
    }
    let window = match &x.window {
        Some(w) => {
            let s = dur(&format!("{field}.window.start"), &w.start)?;
            let e = dur(&format!("{field}.window.end"), &w.end)?;
            if e <= s {
                return Err(ScenarioError::invalid(format!(
                    "{field}.window: end is not after start"
                )));
            }
            Some((s, e))
        }
        None => None,
    };
    let kind = if let Some(d) = &x.digital {
        let pin = alias(a, &d.pin);
        match (&d.equals, &d.edges) {
            (Some(e), None) => {
                level_name(&format!("{field}.digital.equals"), e)?;
                CheckKind::Level {
                    pin,
                    expected: e.to_ascii_lowercase(),
                }
            }
            (None, Some(c)) => {
                let edge = match c.edge.as_deref().unwrap_or("any") {
                    "rising" => EdgeKind::Rising,
                    "falling" => EdgeKind::Falling,
                    "any" => EdgeKind::Any,
                    other => {
                        return Err(ScenarioError::invalid(format!(
                            "{field}.digital.edges.edge: {other} is not rising, falling or any"
                        )))
                    }
                };
                if c.min.is_none() && c.max.is_none() {
                    return Err(ScenarioError::invalid(format!(
                        "{field}.digital.edges: give min or max"
                    )));
                }
                let (min, max) = (c.min.unwrap_or(0), c.max.unwrap_or(u64::MAX));
                if min > max {
                    return Err(ScenarioError::invalid(format!(
                        "{field}.digital.edges: min is above max"
                    )));
                }
                CheckKind::Edges {
                    pin,
                    edge,
                    min,
                    max,
                }
            }
            _ => {
                return Err(ScenarioError::invalid(format!(
                    "{field}.digital: give equals or edges"
                )))
            }
        }
    } else if let Some(v) = &x.analog {
        let f = format!("{field}.analog");
        if v.min.is_none() && v.max.is_none() {
            return Err(ScenarioError::invalid(format!("{f}: give min or max")));
        }
        let lo = v.min.as_deref().map(|s| volts(&f, s)).transpose()?;
        let hi = v.max.as_deref().map(|s| volts(&f, s)).transpose()?;
        let (lo, hi) = (lo.unwrap_or(i64::MIN), hi.unwrap_or(i64::MAX));
        if lo > hi {
            return Err(ScenarioError::invalid(format!("{f}: min is above max")));
        }
        CheckKind::Analog {
            pin: alias(a, &v.pin),
            lo,
            hi,
        }
    } else {
        let p = x.pwm.as_ref().expect("one kind");
        let f = format!("{field}.pwm");
        let active_high = match p.active.as_deref().unwrap_or("high") {
            "high" => true,
            "low" => false,
            other => {
                return Err(ScenarioError::invalid(format!(
                    "{f}.active: {other} is not high or low"
                )))
            }
        };
        let duty = p
            .duty_cycle
            .as_ref()
            .map(|r| range_f64(&format!("{f}.duty_cycle"), r, percent, 0.0, 1.0))
            .transpose()?;
        let frequency = p
            .frequency
            .as_ref()
            .map(|r| range_f64(&format!("{f}.frequency"), r, hertz, 0.0, f64::MAX))
            .transpose()?;
        let period = p
            .period
            .as_ref()
            .map(|r| {
                range_f64(
                    &format!("{f}.period"),
                    r,
                    |fl, s| dur(fl, s).map(|v| v as f64),
                    0.0,
                    f64::MAX,
                )
            })
            .transpose()?;
        if duty.is_none() && frequency.is_none() && period.is_none() {
            return Err(ScenarioError::invalid(format!(
                "{f}: give duty_cycle, frequency or period"
            )));
        }
        CheckKind::Pwm {
            pin: alias(a, &p.pin),
            active_high,
            duty,
            frequency,
            period,
        }
    };
    Ok(Check {
        name: x.name.clone().unwrap_or_else(|| format!("assertion {i}")),
        window,
        kind,
    })
}

/// Session features a named capability needs. Names outside this list are
/// looked up as feature names themselves.
///
/// | Capability | Session features |
/// | --- | --- |
/// | `digital.drive`, `analog.drive` | `drive` |
/// | `digital.observe`, `analog.observe` | `sample` |
/// | `pwm.measure` | `lockstep` (edges timed in virtual time) |
/// | `pwm.generate` | `wave` |
/// | `pwm.output` | `PWM_CONFIG` not in `unsupported` (timer PWM at the pins) |
/// | `fault.inject`, `fault.schedule` | `fault` |
/// | `reset` | `reset` |
pub fn capability_features(cap: &str) -> Vec<&str> {
    match cap {
        "digital.drive" | "analog.drive" => vec!["drive"],
        "digital.observe" | "analog.observe" => vec!["sample"],
        "pwm.measure" => vec!["lockstep"],
        "pwm.generate" => vec!["wave"],
        "pwm.output" => vec![],
        "fault.inject" | "fault.schedule" => vec!["fault"],
        other => vec![other],
    }
}

/// What the session lacks of `req` and of the features the actions imply.
/// Empty when everything is there.
pub fn missing_requirements(
    req: &Requires,
    implied: &BTreeSet<String>,
    inventory: &Inventory,
    extra_pins: &[String],
) -> Vec<String> {
    let ready: &Ready = &inventory.ready;
    let mut miss = Vec::new();
    let pairs = [
        ("machine", &req.machine, &ready.machine),
        ("board", &req.board, &ready.board),
        ("soc", &req.soc, &ready.soc),
    ];
    for (what, want, got) in pairs {
        if let Some(want) = want {
            if want != got {
                miss.push(if got.is_empty() {
                    format!("{what} {want} required; the simulator does not name its {what}")
                } else {
                    format!("{what} {want} required; the simulator has {got}")
                });
            }
        }
    }
    let unsupported = |name: &str| {
        ready
            .unsupported
            .iter()
            .find(|u| u.kind.eq_ignore_ascii_case(name))
    };
    for cap in &req.capabilities {
        if cap == "pwm.output" {
            if let Some(u) = unsupported("PWM_CONFIG") {
                miss.push(format!(
                    "capability pwm.output: PWM_CONFIG is unsupported: {}",
                    u.reason
                ));
            } else if !ready.has_feature("pwm_config") {
                miss.push(
                    "capability pwm.output: the simulator does not offer timer PWM output".into(),
                );
            }
            continue;
        }
        if let Some(u) = unsupported(cap) {
            miss.push(format!("capability {cap}: unsupported: {}", u.reason));
            continue;
        }
        for f in capability_features(cap) {
            if !ready.has_feature(f) {
                miss.push(format!(
                    "capability {cap}: the simulator has no feature {f}"
                ));
            }
        }
    }
    for f in implied {
        if !ready.has_feature(f) {
            miss.push(format!(
                "the scenario uses {f}; the simulator has no feature {f}"
            ));
        }
    }
    let mut pins: Vec<&String> = req.pins.iter().chain(extra_pins.iter()).collect();
    pins.sort();
    pins.dedup();
    for p in pins {
        if let Err(e) = inventory.resolve(p) {
            miss.push(format!("signal {e}"));
        }
    }
    miss
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<LoadedScenario, ScenarioError> {
        parse_scenario(text, &BTreeMap::new())
    }

    // Verifies: SRS084
    #[test]
    fn bus_stimuli_compile_from_yaml() {
        let y = "version: 2\nname: x\naliases: {sd: J1-1}\nstimuli:\n  - at: 1ms\n    i2c: {sda: sd, scl: J1-2, frequency: 100kHz, address: 0x50, write: [0x00, 0x12]}\n  - at: 2ms\n    spi: {sck: s, mosi: m, cs: c, frequency: 1MHz, mode: 3, data: [0xa5]}\n";
        let plan = parse(y).unwrap().instantiate(0).unwrap().plan;
        assert!(plan.timeline.iter().any(
            |(t, op)| *t == 1_000_000 && matches!(op, Op::Digital { pin, .. } if pin == "J1-1")
        ));
        assert!(plan
            .timeline
            .iter()
            .any(|(t, op)| *t > 2_000_000 && matches!(op, Op::Release { pin } if pin == "c")));
        let e = parse("version: 2\nname: x\nsetup:\n  - i2c: {sda: a, scl: b, frequency: 100kHz, address: 1, read: 1}\n")
            .and_then(|l| l.instantiate(0).map(|_| ()).map(|_| l))
            .unwrap_err()
            .to_string();
        assert!(e.contains("put them in stimuli"), "{e}");
    }

    const FULL: &str = r#"
version: 2
name: closed_loop
timebase: simulation
quantum: 1ms
seed: 7
repeat: 2
requires:
  machine: devkit-mpc5744p
  capabilities: [analog.drive, pwm.measure, fault.schedule]
parameters:
  input_pin: "net:RV1"
  v1: {uniform: [0.9V, 1.1V]}
aliases:
  OUT: pad:PC12
capture:
  channels: [OUT]
  analog: ["${input_pin}"]
setup:
  - reset: true
  - wait_until: {pin: OUT, equals: high, timeout: 5ms}
stimuli:
  - at: 10ms
    analog: {pin: "${input_pin}", voltage: "${v1}"}
  - at: 200ms
    fault: {pin: "${input_pin}", type: short_gnd, duration: 50ms}
  - at: 5ms
    pwm: {pin: J1-4, frequency: 1kHz, duty: 25%, duration: 10ms}
assertions:
  - name: duty
    window: {start: 50ms, end: 100ms}
    pwm: {pin: OUT, active: low, duty_cycle: {min: 19%, max: 21%}, frequency: {min: 99Hz}}
  - window: {start: 220ms, end: 250ms}
    digital: {pin: OUT, equals: low}
  - analog: {pin: "${input_pin}", min: 0.8V, max: 1.2V}
    window: {start: 20ms, end: 90ms}
  - digital: {pin: OUT, edges: {edge: rising, min: 2}}
teardown:
  - release_all: true
  - capture_stop: true
"#;

    #[test]
    fn full_scenario_compiles() {
        let sc = parse(FULL).unwrap();
        assert_eq!(sc.repeat, 2);
        assert_eq!(sc.seed, 7);
        let inst = sc.instantiate(1).unwrap();
        let p = &inst.plan;
        assert_eq!(p.quantum_ns, 1_000_000);
        // duration defaults to the last stimulus: the fault clears at 250 ms.
        assert_eq!(p.duration_ns, 250_000_000);
        let times: Vec<i64> = p.timeline.iter().map(|(t, _)| *t).collect();
        assert_eq!(times, vec![5_000_000, 10_000_000, 200_000_000, 250_000_000]);
        assert!(matches!(
            p.timeline[3].1,
            Op::Fault {
                kind: FaultKind::None,
                ..
            }
        ));
        assert_eq!(p.capture.channels, vec!["pad:PC12", "net:RV1"]);
        for f in ["drive", "fault", "wave", "reset", "sample", "lockstep"] {
            assert!(p.implied_features.contains(f), "{f}");
        }
        assert_eq!(p.checks.len(), 4);
        assert!(
            matches!(&p.checks[0].kind, CheckKind::Pwm { active_high: false, duty: Some((lo, _)), .. } if (*lo - 0.19).abs() < 1e-12)
        );
    }

    #[test]
    fn repetitions_draw_their_own_values() {
        let sc = parse(FULL).unwrap();
        let a = sc.instantiate(0).unwrap().parameters.get("v1");
        let b = sc.instantiate(1).unwrap().parameters.get("v1");
        assert_eq!(a, sc.instantiate(0).unwrap().parameters.get("v1"));
        assert!(a.is_some() && b.is_some());
    }

    #[test]
    fn wall_and_hil_parse_but_have_no_backend() {
        for tb in ["wall", "hil"] {
            let sc = parse(&format!(
                "version: 2\nname: x\ntimebase: {tb}\nduration: 1ms\n"
            ))
            .unwrap();
            assert!(sc
                .timebase
                .backend_error()
                .unwrap()
                .contains("no HIL backend"));
        }
        assert!(parse("version: 2\nname: x\ntimebase: sundial\n").is_err());
        assert!(Timebase::Simulation.backend_error().is_none());
    }

    #[test]
    fn refusals() {
        let bad = [
            ("version: 3\nname: x\n", "not supported"),
            ("version: 2\nname: x\nbogus: 1\n", "unknown field"),
            (
                "version: 2\nname: x\nstimuli:\n  - analog: {pin: a, voltage: 1V}\n",
                "needs at",
            ),
            (
                "version: 2\nname: x\nstimuli:\n  - at: 1ms\n    analog: {pin: a, voltage: 1V}\n    release: a\n",
                "exactly one",
            ),
            (
                "version: 2\nname: x\nstimuli:\n  - at: 1ms\n    wait: 1ms\n",
                "setup or teardown",
            ),
            (
                "version: 2\nname: x\nsetup:\n  - at: 1ms\n    reset: true\n",
                "at is for stimuli",
            ),
            (
                "version: 2\nname: x\nassertions:\n  - digital: {pin: a, equals: sideways}\n",
                "not a level",
            ),
            (
                "version: 2\nname: x\nduration: 10ms\nassertions:\n  - window: {start: 5ms, end: 20ms}\n    digital: {pin: a, equals: low}\n",
                "after duration",
            ),
            (
                "version: 2\nname: x\nassertions:\n  - digital: {pin: a, equals: low}\n",
                "duration is needed",
            ),
            (
                "version: 2\nname: x\nstimuli:\n  - at: 1ms\n    pwm: {pin: a, frequency: 1kHz, duty: 25%, duration: 1500us}\n",
                "whole number",
            ),
            (
                "version: 2\nname: x\nstimuli:\n  - at: 1ms\n    digital: {pin: \"${nope}\", value: high}\n",
                "not a parameter",
            ),
            ("version: 2\nname: x\nrepeat: 0\n", "at least 1"),
        ];
        for (text, want) in bad {
            let err = parse(text).unwrap_err().to_string();
            assert!(err.contains(want), "{text:?} gave {err:?}, wanted {want:?}");
        }
    }

    fn inventory(features: &[&str]) -> Inventory {
        let ready = serde_json::json!({
            "session": "s", "soc": "mpc5744p", "machine": "devkit-mpc5744p",
            "board": "DEVKIT-MPC5744P", "rev": "E1", "source": "x", "map_hash": "0",
            "codec": "json-lines", "mode": "lockstep", "quantum_ns": 1000000,
            "strict": false,
            "timebase": {"unit": "ns", "clock": "virtual", "icount": true},
            "io_mv": 3300, "max_line": 65536, "max_deferred": 4096,
            "features": features,
            "unsupported": [{"type": "PWM_CONFIG", "reason": "no timer PWM output"}],
            "conns": [{"id": "J1-2", "role": "signal", "net": "PA3"}],
            "nets": ["PA3", "RV1"],
            "parts": [], "pads": [{"pad": "PA3", "net": "PA3"}]
        });
        Inventory::from_ready(serde_json::from_value(ready).unwrap())
    }

    #[test]
    fn requirements_are_checked_against_ready() {
        let inv = inventory(&["drive", "sample", "lockstep"]);
        let mut req = Requires {
            machine: Some("devkit-mpc5744p".into()),
            capabilities: vec!["analog.drive".into(), "pwm.measure".into()],
            pins: vec!["J1-2".into()],
            ..Requires::default()
        };
        assert!(missing_requirements(&req, &BTreeSet::new(), &inv, &[]).is_empty());

        req.machine = Some("devkit-mpc5748g".into());
        req.capabilities.push("pwm.output".into());
        req.capabilities.push("i2c.transfer".into());
        req.pins.push("net:NOPE".into());
        let implied: BTreeSet<String> = ["wave".to_string()].into();
        let miss = missing_requirements(&req, &implied, &inv, &[]);
        let all = miss.join("\n");
        assert!(all.contains("machine devkit-mpc5748g"), "{all}");
        assert!(all.contains("PWM_CONFIG is unsupported"), "{all}");
        assert!(all.contains("i2c.transfer"), "{all}");
        assert!(all.contains("feature wave"), "{all}");
        assert!(all.contains("NOPE"), "{all}");
    }
}
