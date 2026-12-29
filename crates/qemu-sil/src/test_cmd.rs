// e200 fork only. Not an upstream QEMU file.

//! `qemu-sil test run|validate`: YAML scenarios (version 1 or 2).
//!
//! Exit status of `run`: 0 when every case passed (skipped cases allowed
//! unless `--fail-on-skip`), 1 when a case failed, 2 when a case errored
//! and none failed, 3 when a case was skipped under `--fail-on-skip`.

use anyhow::{bail, Context, Result};
use clap::Subcommand;
use qsi_client::Address;
use qsi_test::{
    load_scenario_with, run_scenario, write_junit, LoadedScenario, Outcome, RunOptions,
    ScenarioReport, Step,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// `test` subcommands.
#[derive(Debug, Subcommand)]
pub enum TestCmd {
    /// Run scenario files, or every .yaml/.yml in a directory.
    Run {
        path: PathBuf,
        /// Write JUnit XML here.
        #[arg(long)]
        junit: Option<PathBuf>,
        /// Directory for capture outputs.
        #[arg(long)]
        out_dir: Option<PathBuf>,
        /// Override a scenario parameter: NAME=VALUE (repeatable).
        #[arg(long = "param", value_name = "NAME=VALUE")]
        params: Vec<String>,
        /// Treat a skipped case as a failure of the run (exit 3).
        #[arg(long)]
        fail_on_skip: bool,
    },
    /// Load, migrate and check scenarios without a machine.
    Validate {
        path: PathBuf,
        /// Override a scenario parameter: NAME=VALUE (repeatable).
        #[arg(long = "param", value_name = "NAME=VALUE")]
        params: Vec<String>,
    },
}

/// Run a `test` subcommand; returns the process exit status.
pub async fn test_cmd(socket: &Address, cmd: TestCmd) -> Result<i32> {
    match cmd {
        TestCmd::Run {
            path,
            junit,
            out_dir,
            params,
            fail_on_skip,
        } => {
            let overrides = parse_params(&params)?;
            let mut reports: Vec<ScenarioReport> = Vec::new();
            for p in collect_scenarios(&path)? {
                let sc = load_scenario_with(&p, &overrides)?;
                reports.extend(run_file(socket, &sc, out_dir.clone()).await);
            }
            for r in &reports {
                print_report(r);
            }
            if let Some(j) = junit {
                write_junit(&j, &reports).with_context(|| format!("writing {}", j.display()))?;
            }
            Ok(exit_status(&reports, fail_on_skip))
        }
        TestCmd::Validate { path, params } => {
            let overrides = parse_params(&params)?;
            for p in collect_scenarios(&path)? {
                let sc = load_scenario_with(&p, &overrides)?;
                for rep in 0..sc.repeat {
                    let inst = sc.instantiate(rep)?;
                    let plan = &inst.plan;
                    let waits = plan
                        .setup
                        .iter()
                        .chain(plan.teardown.iter())
                        .filter(|s| matches!(s, Step::WaitUntil(_)))
                        .count();
                    println!(
                        "OK {} (v{}): {} ns, quantum {} ns, {} timed ops, {} assertions, {} waits{}",
                        sc.case_name(rep),
                        sc.source_version,
                        plan.duration_ns,
                        plan.quantum_ns,
                        plan.timeline.len(),
                        plan.checks.len(),
                        waits,
                        match sc.timebase.backend_error() {
                            Some(_) => format!(", timebase {:?} has no backend", sc.timebase),
                            None => String::new(),
                        }
                    );
                }
            }
            Ok(0)
        }
    }
}

async fn run_file(
    socket: &Address,
    sc: &LoadedScenario,
    out_dir: Option<PathBuf>,
) -> Vec<ScenarioReport> {
    let opts = RunOptions { out_dir };
    if let Some(msg) = sc.timebase.backend_error() {
        // Refused before touching the socket: there is nothing to connect to.
        return (0..sc.repeat)
            .map(|rep| not_run(sc, rep, Outcome::Error, &msg))
            .collect();
    }
    match crate::connect_client(socket).await {
        Ok(mut client) => run_scenario(&mut client, sc, &opts).await,
        Err(e) => (0..sc.repeat)
            .map(|rep| {
                not_run(
                    sc,
                    rep,
                    Outcome::Error,
                    &format!("harness connection: {}: {e}", socket),
                )
            })
            .collect(),
    }
}

fn not_run(sc: &LoadedScenario, rep: u32, outcome: Outcome, reason: &str) -> ScenarioReport {
    ScenarioReport {
        name: sc.case_name(rep),
        file: sc.path.clone(),
        repetition: rep,
        seed: sc.seed,
        parameters: Vec::new(),
        outcome,
        reason: Some(reason.to_string()),
        assertions: Vec::new(),
        events: Vec::new(),
        capture_path: None,
        t0: 0,
    }
}

fn print_report(r: &ScenarioReport) {
    match &r.reason {
        Some(reason) => println!("{} {}: {reason}", r.outcome.label(), r.name),
        None => println!("{} {}", r.outcome.label(), r.name),
    }
    for a in &r.assertions {
        println!(
            "  {} {} ({} {}): {}",
            a.outcome.label(),
            a.name,
            a.kind,
            a.pin,
            a.detail
        );
    }
    if !r.parameters.is_empty() {
        let p: Vec<String> = r
            .parameters
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        println!("  seed {} params {}", r.seed, p.join(" "));
    }
    if let Some(p) = &r.capture_path {
        println!("  capture {}", p.display());
    }
}

fn exit_status(reports: &[ScenarioReport], fail_on_skip: bool) -> i32 {
    let any = |o: Outcome| reports.iter().any(|r| r.outcome == o);
    if any(Outcome::Fail) {
        1
    } else if any(Outcome::Error) || any(Outcome::Inconclusive) {
        2
    } else if fail_on_skip && any(Outcome::Skipped) {
        3
    } else {
        0
    }
}

fn parse_params(params: &[String]) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for p in params {
        let Some((k, v)) = p.split_once('=') else {
            bail!("--param {p}: expected NAME=VALUE");
        };
        out.insert(k.trim().to_string(), v.to_string());
    }
    Ok(out)
}

fn collect_scenarios(path: &Path) -> Result<Vec<PathBuf>> {
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }
    let mut out = Vec::new();
    for entry in std::fs::read_dir(path).with_context(|| format!("reading {}", path.display()))? {
        let p = entry?.path();
        if matches!(p.extension().and_then(|e| e.to_str()), Some("yaml" | "yml")) {
            out.push(p);
        }
    }
    out.sort();
    if out.is_empty() {
        bail!("no YAML scenarios in {}", path.display());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rep(o: Outcome) -> ScenarioReport {
        ScenarioReport {
            name: "x".into(),
            file: None,
            repetition: 0,
            seed: 0,
            parameters: vec![],
            outcome: o,
            reason: None,
            assertions: vec![],
            events: vec![],
            capture_path: None,
            t0: 0,
        }
    }

    #[test]
    fn exit_status_ranks_outcomes() {
        assert_eq!(
            exit_status(&[rep(Outcome::Pass), rep(Outcome::Skipped)], false),
            0
        );
        assert_eq!(exit_status(&[rep(Outcome::Skipped)], true), 3);
        assert_eq!(
            exit_status(&[rep(Outcome::Error), rep(Outcome::Pass)], false),
            2
        );
        assert_eq!(
            exit_status(&[rep(Outcome::Error), rep(Outcome::Fail)], false),
            1
        );
    }

    #[test]
    fn params_need_an_equals_sign() {
        assert_eq!(parse_params(&["a=1=2".into()]).unwrap()["a"], "1=2");
        assert!(parse_params(&["a".into()]).is_err());
    }
}
