// SPDX-License-Identifier: GPL-2.0-or-later

//! The command line against the stand-in for e200-sim: each command is a
//! process of its own, as a user runs it.

use qsi_fake_sim::{Config, Drives, FakeSim, Idle, Levels, Model, Pad};
use serde_json::Value;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

fn board() -> FakeSim {
    FakeSim::spawn(Config::new(vec![
        Pad::new("PA3", Idle::Low).name("J1-2"),
        Pad::new("PA4", Idle::Low).name("J1-4"),
        Pad::new("PE12", Idle::Analog(1_650_000)).name("RV1"),
    ]))
}

fn command(sim: &FakeSim, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qemu-eabivle-sil"));
    command.arg("--socket").arg(sim.address()).args(args);
    command
}

fn run(sim: &FakeSim, args: &[&str]) -> Output {
    command(sim, args).output().unwrap()
}

/// Standard output of a command that succeeds.
fn ok(sim: &FakeSim, args: &[&str]) -> String {
    let out = run(sim, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {err}");
    String::from_utf8(out.stdout).unwrap()
}

/// Standard error of a command that fails.
fn refused(sim: &FakeSim, args: &[&str]) -> String {
    let out = run(sim, args);
    assert!(!out.status.success(), "{args:?} succeeded");
    String::from_utf8(out.stderr).unwrap()
}

fn time(sim: &FakeSim) -> i64 {
    let v: Value = serde_json::from_str(&ok(sim, &["--json", "time"])).unwrap();
    v["simulation_time_ns"].as_i64().unwrap()
}

fn value(sim: &FakeSim, pin: &str) -> String {
    let v: Value = serde_json::from_str(&ok(sim, &["pin", "get", pin])).unwrap();
    v["value"].as_str().unwrap().into()
}

// Verifies: SRS117
// Verifies: STD117
#[test]
fn time_moves_only_by_what_run_is_given() {
    let sim = board();
    assert_eq!(time(&sim), 0);
    assert_eq!(time(&sim), 0);
    let out = ok(&sim, &["run", "--for", "10ms"]);
    assert!(out.contains("wall_ns "), "{out}");
    assert!(out.contains("virtual_ns 10000000"), "{out}");
    assert_eq!(time(&sim), 10_000_000);
    ok(&sim, &["run", "--for", "1500ns", "--lockstep"]);
    assert_eq!(time(&sim), 10_001_500);
}

// Verifies: SRS115
// Verifies: STD115
#[test]
fn sim_status_and_reset_use_the_same_connection() {
    let sim = board();
    ok(&sim, &["run", "--for", "3us"]);
    let status = ok(&sim, &["sim", "status"]);
    assert_eq!(status, "state paused\nsimulation_time_ns 3000\n");
    ok(&sim, &["sim", "reset"]);
    assert_eq!(sim.params("RESET").len(), 1);
}

// Verifies: SRS120
// Verifies: STD120
#[test]
fn a_level_stays_only_with_hold() {
    let sim = board();
    ok(&sim, &["pin", "set", "J1-2", "high"]);
    assert_eq!(value(&sim, "PA3"), "low");
    ok(&sim, &["pin", "set", "J1-2", "high", "--hold"]);
    assert_eq!(value(&sim, "PA3"), "high");
    ok(&sim, &["pin", "release", "PA3"]);
    assert_eq!(value(&sim, "PA3"), "low");
}

// Verifies: SRS116
// Verifies: STD116
#[test]
fn wires_join_pads_until_removed() {
    let sim = board();
    ok(&sim, &["pin", "set", "J1-2", "high", "--hold"]);
    ok(&sim, &["wire", "add", "J1-2", "J1-4"]);
    assert_eq!(value(&sim, "J1-4"), "high");
    let wires: Value = serde_json::from_str(&ok(&sim, &["wire", "list"])).unwrap();
    assert_eq!(wires[0]["pads"], serde_json::json!(["PA3", "PA4"]));
    ok(&sim, &["wire", "rm", "J1-2", "J1-4"]);
    assert_eq!(value(&sim, "J1-4"), "low");
    assert_eq!(ok(&sim, &["wire", "list"]).trim(), "[]");
    let args = ["wire", "add", "J1-2", "J1-4", "--delay", "10us"];
    assert!(refused(&sim, &args).contains("cannot delay"));
}

// Verifies: SRS118
// Verifies: STD118
#[test]
fn faults_without_a_counterpart_are_refused_before_sending() {
    let sim = board();
    let types = ok(&sim, &["fault", "types"]);
    let names: Vec<&str> = types.lines().collect();
    let all = [
        "stuck_low",
        "stuck_high",
        "short_gnd",
        "short_supply",
        "open",
    ];
    assert_eq!(names, all);
    for kind in ["contention", "analog_out_of_range"] {
        let args = ["fault", "inject", "PA3", "--type", kind, "--mv", "4000"];
        let err = refused(&sim, &args);
        assert!(err.contains(kind), "{err}");
    }
    assert!(sim.params("FAULT").is_empty());
}

/// Toggles a pad every millisecond.
struct Blink {
    now: i64,
}

impl Model for Blink {
    fn react(&mut self, now: i64, _: &Levels) -> Drives {
        self.now = now;
        vec![("PC12".into(), Some(now / 1_000_000 % 2 == 1))]
    }

    fn next(&self) -> Option<i64> {
        Some((self.now / 1_000_000 + 1) * 1_000_000)
    }
}

// Verifies: SRS114
// Verifies: STD114
#[test]
fn capture_and_watch_see_every_edge_of_their_time() {
    let led = Pad::new("PC12", Idle::High).led("LED_GREEN");
    let sim = FakeSim::spawn(Config::new(vec![led]).model(Blink { now: 0 }));
    let out = std::env::temp_dir().join(format!("qsi-cli-{}.jsonl", std::process::id()));
    let file = out.to_str().unwrap();
    let args = [
        "capture",
        "--pins",
        "net:LED_GREEN",
        "--duration",
        "5ms",
        "--output",
        file,
    ];
    ok(&sim, &args);
    let recorded = std::fs::read_to_string(&out).unwrap();
    std::fs::remove_file(&out).unwrap();
    assert_eq!(recorded.lines().count(), 5, "{recorded}");
    let watched = ok(
        &sim,
        &["pin", "watch", "led:LED_GREEN", "--seconds", "0.002"],
    );
    let lines: Vec<&str> = watched.lines().collect();
    assert_eq!(lines.len(), 2, "{watched}");
    assert!(lines[0].starts_with("t=6000000 "), "{watched}");
    assert!(lines[0].ends_with(" on"), "{watched}");
    assert!(lines[1].ends_with(" off"), "{watched}");
}

struct Serve(Child);

impl Drop for Serve {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// Verifies: SRS136
// Verifies: STD136
#[test]
fn serve_shares_one_session() {
    let sim = board();
    let listen = std::env::temp_dir().join(format!("qsi-serve-{}.sock", std::process::id()));
    let via = listen.to_str().unwrap();
    let child = command(&sim, &["serve", "--listen", via])
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _serve = Serve(child);
    let start = Instant::now();
    while !listen.exists() {
        assert!(start.elapsed() < Duration::from_secs(10), "serve is up");
        std::thread::sleep(Duration::from_millis(10));
    }
    ok(&sim, &["--via", via, "pin", "set", "J1-2", "high"]);
    let got = ok(&sim, &["--via", via, "pin", "get", "PA3"]);
    let got: Value = serde_json::from_str(&got).unwrap();
    assert_eq!(got["value"], "high");
    assert_eq!(sim.params("HELLO").len(), 1);
    let _ = std::fs::remove_file(&listen);
}
