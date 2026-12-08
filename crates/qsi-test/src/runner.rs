// e200 fork only. Not an upstream QEMU file.

//! Runs a loaded scenario in lockstep and reports each repetition.
//!
//! Order of one repetition: substitute parameters, refuse a timebase with
//! no backend, HELLO (once per connection), check `requires` against
//! READY, run `setup`, take t0, record, play `stimuli` to t0 + duration,
//! run `teardown`, evaluate the assertions on the recording up to the
//! start of `teardown` (what teardown does at t0 + duration is recorded
//! but not judged). Nothing in here waits on the host clock.

use crate::check::{evaluate_checks, AssertionResult, CheckKind, Outcome};
use crate::exec::{ExecError, Lockstep, Op};
use crate::schema::{missing_requirements, LoadedScenario, OnMissing, Plan, Step, WaitCond};
use qsi_capture::CaptureEvent;
use qsi_client::Client;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tracing::info;

/// Result of one repetition of a scenario.
#[derive(Clone, Debug)]
pub struct ScenarioReport {
    /// Test case name (`name[n]` when the scenario repeats).
    pub name: String,
    /// Scenario file.
    pub file: Option<PathBuf>,
    /// Repetition number, from 0.
    pub repetition: u32,
    /// Seed of the parameter generators.
    pub seed: u64,
    /// Parameter values of this repetition.
    pub parameters: Vec<(String, String)>,
    /// Verdict.
    pub outcome: Outcome,
    /// Why it was skipped, errored or failed outside the assertions.
    pub reason: Option<String>,
    /// Assertion results.
    pub assertions: Vec<AssertionResult>,
    /// The recording.
    pub events: Vec<CaptureEvent>,
    /// File the recording was written to.
    pub capture_path: Option<PathBuf>,
    /// Virtual time at the end of setup.
    pub t0: i64,
}

impl ScenarioReport {
    fn new(sc: &LoadedScenario, repetition: u32) -> Self {
        Self {
            name: sc.case_name(repetition),
            file: sc.path.clone(),
            repetition,
            seed: sc.seed,
            parameters: Vec::new(),
            outcome: Outcome::Error,
            reason: None,
            assertions: Vec::new(),
            events: Vec::new(),
            capture_path: None,
            t0: 0,
        }
    }

    fn with(mut self, outcome: Outcome, reason: impl Into<String>) -> Self {
        self.outcome = outcome;
        self.reason = Some(reason.into());
        self
    }
}

/// Where recordings go.
#[derive(Clone, Debug, Default)]
pub struct RunOptions {
    /// Directory for `capture.output`; the current directory by default.
    pub out_dir: Option<PathBuf>,
}

/// Run every repetition of `sc` on `client`. Errors become reports with
/// [`Outcome::Error`]; nothing is reported as a pass that did not run.
pub async fn run_scenario(
    client: &mut Client,
    sc: &LoadedScenario,
    opts: &RunOptions,
) -> Vec<ScenarioReport> {
    let mut out = Vec::new();
    let mut broken: Option<String> = None;
    for rep in 0..sc.repeat {
        let report = match &broken {
            Some(why) => ScenarioReport::new(sc, rep).with(
                Outcome::Error,
                format!("not run: an earlier repetition lost the harness: {why}"),
            ),
            None => run_one(client, sc, rep, opts).await,
        };
        if report.outcome == Outcome::Error
            && report
                .reason
                .as_deref()
                .is_some_and(|r| r.contains("harness connection"))
        {
            broken = report.reason.clone();
        }
        info!(case = %report.name, outcome = report.outcome.label(), "scenario");
        out.push(report);
    }
    out
}

async fn run_one(
    client: &mut Client,
    sc: &LoadedScenario,
    rep: u32,
    opts: &RunOptions,
) -> ScenarioReport {
    let mut report = ScenarioReport::new(sc, rep);
    let inst = match sc.instantiate(rep) {
        Ok(i) => i,
        Err(e) => return report.with(Outcome::Error, e.to_string()),
    };
    report.parameters = inst.parameters.as_pairs();
    if let Some(msg) = inst.scenario.timebase.backend_error() {
        return report.with(Outcome::Error, msg);
    }
    let plan = &inst.plan;
    let mut ls = match Lockstep::start(client, plan.quantum_ns).await {
        Ok(ls) => ls,
        Err(e) => return report.with(Outcome::Error, describe(&e)),
    };
    let inventory = ls.client().inventory().expect("READY after HELLO");
    let miss = missing_requirements(
        &plan.requires,
        &plan.implied_features,
        inventory,
        &pins_used(plan),
    );
    if !miss.is_empty() {
        let outcome = match plan.requires.on_missing {
            OnMissing::Skip => Outcome::Skipped,
            OnMissing::Fail => Outcome::Fail,
        };
        return report.with(outcome, miss.join("; "));
    }
    let mut keys = BTreeMap::new();
    for c in &plan.checks {
        let pin = c.kind.pin();
        if let Ok(ch) = ls.channel(pin) {
            keys.insert(pin.to_string(), ch.key);
        }
    }

    let result = execute(&mut ls, plan).await;
    let mut events = ls.take_events();
    match result {
        Ok((t0, failures, judged)) => {
            let mut assessed = events[..judged.min(events.len())].to_vec();
            assessed.sort_by_key(|e| e.observe.t);
            report.t0 = t0;
            report.assertions =
                evaluate_checks(&plan.checks, &assessed, t0, plan.duration_ns, &|p| {
                    keys.get(p).cloned()
                });
            if !failures.is_empty() {
                report.outcome = Outcome::Fail;
                report.reason = Some(failures.join("; "));
            } else {
                aggregate(&mut report);
            }
        }
        Err(e) => {
            report.outcome = Outcome::Error;
            report.reason = Some(describe(&e));
        }
    }
    events.sort_by_key(|e| e.observe.t);
    if let Some(name) = &plan.capture.output {
        match write_capture(opts.out_dir.as_deref(), name, sc.repeat, rep, &events) {
            Ok(p) => report.capture_path = Some(p),
            Err(e) => {
                let why = format!("writing {name}: {e}");
                if report.outcome == Outcome::Pass {
                    report.outcome = Outcome::Error;
                }
                report.reason = Some(match report.reason.take() {
                    Some(r) => format!("{r}; {why}"),
                    None => why,
                });
            }
        }
    }
    report.events = events;
    report
}

fn aggregate(report: &mut ScenarioReport) {
    let fails = report
        .assertions
        .iter()
        .filter(|a| a.outcome == Outcome::Fail)
        .count();
    let unknown = report
        .assertions
        .iter()
        .filter(|a| a.outcome == Outcome::Inconclusive)
        .count();
    if fails > 0 {
        report.outcome = Outcome::Fail;
        report.reason = Some(format!("{fails} assertion(s) failed"));
    } else if unknown > 0 {
        report.outcome = Outcome::Error;
        report.reason = Some(format!(
            "{unknown} assertion(s) inconclusive: not enough was recorded to decide"
        ));
    } else {
        report.outcome = Outcome::Pass;
        if report.assertions.is_empty() {
            report.reason = Some("no assertions; the scenario ran to the end".into());
        }
    }
}

fn describe(e: &ExecError) -> String {
    match e {
        ExecError::Client(qsi_client::Error::Closed)
        | ExecError::Client(qsi_client::Error::Io(_))
        | ExecError::Client(qsi_client::Error::Timeout) => {
            format!("harness connection: {e}")
        }
        other => other.to_string(),
    }
}

/// Every signal name the plan touches, to resolve before anything runs.
fn pins_used(plan: &Plan) -> Vec<String> {
    let mut pins: Vec<String> = Vec::new();
    let mut add = |p: &str| {
        if !pins.iter().any(|x| x == p) {
            pins.push(p.to_string());
        }
    };
    for (_, op) in &plan.timeline {
        if let Some(p) = op.pin() {
            add(p);
        }
    }
    for s in plan.setup.iter().chain(plan.teardown.iter()) {
        match s {
            Step::Op(op) => {
                if let Some(p) = op.pin() {
                    add(p);
                }
            }
            Step::WaitUntil(w) => add(&w.pin),
            Step::CaptureStart(c) => c.channels.iter().for_each(|p| add(p)),
            _ => {}
        }
    }
    for c in &plan.checks {
        add(c.kind.pin());
    }
    for p in &plan.capture.channels {
        add(p);
    }
    pins
}

/// Setup, stimuli, teardown. Returns t0, the steps that failed and how
/// many recorded events came before teardown.
async fn execute(
    ls: &mut Lockstep<'_>,
    plan: &Plan,
) -> Result<(i64, Vec<String>, usize), ExecError> {
    let mut failures = Vec::new();
    run_steps(ls, &plan.setup, &mut failures).await?;
    let t0 = ls.now();
    if failures.is_empty() {
        let check_pins: Vec<String> = plan
            .checks
            .iter()
            .map(|c| c.kind.pin().to_string())
            .collect();
        let check_analog: Vec<String> = plan
            .checks
            .iter()
            .filter(|c| matches!(c.kind, CheckKind::Analog { .. }))
            .map(|c| c.kind.pin().to_string())
            .collect();
        let started = plan
            .setup
            .iter()
            .any(|s| matches!(s, Step::CaptureStart(_)));
        let mut channels = check_pins;
        let mut analog = check_analog;
        if !started {
            channels.extend(plan.capture.channels.iter().cloned());
            analog.extend(plan.capture.analog.iter().cloned());
        }
        ls.capture(&channels, &analog).await?;
        let timeline: Vec<(i64, Op)> = plan
            .timeline
            .iter()
            .map(|(t, op)| (t0 + t, op.clone()))
            .collect();
        ls.run_timeline(&timeline, t0 + plan.duration_ns).await?;
    }
    let judged = ls.events().len();
    run_steps(ls, &plan.teardown, &mut failures).await?;
    Ok((t0, failures, judged))
}

async fn run_steps(
    ls: &mut Lockstep<'_>,
    steps: &[Step],
    failures: &mut Vec<String>,
) -> Result<(), ExecError> {
    for step in steps {
        match step {
            Step::Op(op) => ls.apply(op, None).await?,
            Step::Wait(ns) => {
                let until = ls.now() + ns;
                ls.advance_to(until).await?;
            }
            Step::WaitUntil(w) => {
                if let Some(why) = wait_until(ls, w).await? {
                    failures.push(why);
                    return Ok(());
                }
            }
            Step::CaptureStart(c) => ls.capture(&c.channels, &c.analog).await?,
            Step::CaptureStop => ls.capture_stop(),
            Step::ReleaseAll => ls.release_all().await?,
        }
    }
    Ok(())
}

/// Poll `w` at its interval; `Some(reason)` on timeout.
async fn wait_until(ls: &mut Lockstep<'_>, w: &WaitCond) -> Result<Option<String>, ExecError> {
    let ch = ls.channel(&w.pin)?;
    let start = ls.now();
    let deadline = start + w.timeout_ns;
    loop {
        let ev = ls.sample(&ch).await?;
        let o = &ev.observe;
        let met = match (&w.equals, w.uv) {
            (Some(level), _) => crate::check::value_matches(&o.value, level),
            (None, Some((lo, hi))) => o.uv.is_some_and(|v| v.get() >= lo && v.get() <= hi),
            (None, None) => false,
        };
        if met {
            return Ok(None);
        }
        if ls.now() >= deadline {
            let want = match (&w.equals, w.uv) {
                (Some(l), _) => l.clone(),
                (None, Some((lo, hi))) => format!("{lo} uV to {hi} uV"),
                _ => String::new(),
            };
            return Ok(Some(format!(
                "wait_until {}: still {} (not {want}) {} ns after {start} ns",
                w.pin, o.value, w.timeout_ns
            )));
        }
        let next = (ls.now() + w.poll_ns).min(deadline);
        ls.advance_to(next).await?;
    }
}

fn write_capture(
    out_dir: Option<&Path>,
    name: &str,
    repeat: u32,
    rep: u32,
    events: &[CaptureEvent],
) -> Result<PathBuf, String> {
    let mut path = out_dir.unwrap_or_else(|| Path::new(".")).join(name);
    if repeat > 1 {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("capture")
            .to_string();
        let file = match path.extension().and_then(|e| e.to_str()) {
            Some(ext) => format!("{stem}.r{rep}.{ext}"),
            None => format!("{stem}.r{rep}"),
        };
        path.set_file_name(file);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    match ext {
        "vcd" => {
            qsi_capture::write_vcd(&path, events, &qsi_capture::VcdOptions::default())
                .map_err(|e| e.to_string())?;
        }
        "csv" => {
            qsi_capture::write_event_csv(&path, events).map_err(|e| e.to_string())?;
        }
        _ => {
            let mut w = qsi_capture::JsonlWriter::create(&path).map_err(|e| e.to_string())?;
            for ev in events {
                w.write_event(ev).map_err(|e| e.to_string())?;
            }
            w.flush().map_err(|e| e.to_string())?;
        }
    }
    Ok(path)
}
