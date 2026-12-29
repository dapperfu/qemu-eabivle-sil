// e200 fork only. Not an upstream QEMU file.

//! End-to-end runs of version 2 scenarios, trace replay and plant
//! co-simulation against a simulated peer (`support::FakeBridge`) on a
//! Unix socket, plus schema migration and assertion evaluation on
//! recorded fixtures.

mod support;

use qsi_capture::CaptureEvent;
use qsi_client::Client;
use qsi_protocol::{Microvolts, Observe};
use qsi_test::{
    build_schedule, evaluate_checks, junit_xml, load_scenario, load_trace, parse_scenario,
    run_replay, run_scenario, Lockstep, Outcome, Plant, ReplayMapping, RunOptions, ScenarioReport,
    SensorValue,
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use support::{FakeBridge, Profile};

fn repo(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel)
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn out_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("qsi-e2e-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

async fn run_file(profile: Profile, path: PathBuf, tag: &str) -> Vec<ScenarioReport> {
    let bridge = FakeBridge::spawn(profile).await;
    let sc = load_scenario(&path).unwrap();
    let mut client = Client::connect(&bridge.address).await.unwrap();
    let opts = RunOptions {
        out_dir: Some(out_dir(tag)),
    };
    run_scenario(&mut client, &sc, &opts).await
}

async fn run_text(profile: Profile, text: &str) -> Vec<ScenarioReport> {
    let bridge = FakeBridge::spawn(profile).await;
    let sc = parse_scenario(text, &BTreeMap::new()).unwrap();
    let mut client = Client::connect(&bridge.address).await.unwrap();
    run_scenario(&mut client, &sc, &RunOptions { out_dir: None }).await
}

fn explain(reports: &[ScenarioReport]) -> String {
    let mut s = String::new();
    for r in reports {
        s += &format!("{} {} {:?}\n", r.outcome.label(), r.name, r.reason);
        for a in &r.assertions {
            s += &format!("  {} {}: {}\n", a.outcome.label(), a.name, a.detail);
        }
    }
    s
}

#[test]
fn model_duty_matches_the_firmware_derivation() {
    assert_eq!(support::duty_steps(1_000_000), 77);
    assert_eq!(support::duty_steps(2_500_000), 193);
    assert_eq!(support::duty_steps(3_000_000), 232);
}

#[tokio::test]
async fn analog_control_example_passes() {
    let reports = run_file(
        Profile::default(),
        repo("examples/analog_control.yaml"),
        "analog",
    )
    .await;
    assert_eq!(reports.len(), 1);
    let r = &reports[0];
    assert_eq!(r.outcome, Outcome::Pass, "{}", explain(&reports));
    assert_eq!(r.assertions.len(), 4);
    let cap = r.capture_path.as_ref().expect("capture written");
    assert!(cap.exists(), "{}", cap.display());
}

#[tokio::test]
async fn loopback_example_passes_every_repetition() {
    let reports = run_file(
        Profile::default(),
        repo("examples/gpio_loopback.yaml"),
        "loopback",
    )
    .await;
    assert_eq!(reports.len(), 3, "{}", explain(&reports));
    for r in &reports {
        assert_eq!(r.outcome, Outcome::Pass, "{}", explain(&reports));
        assert_eq!(r.parameters[0].0, "rise_at");
    }
    // Seeded: three repetitions, three draws, reproducible.
    let again = run_file(
        Profile::default(),
        repo("examples/gpio_loopback.yaml"),
        "loopback2",
    )
    .await;
    let draws = |rs: &[ScenarioReport]| rs.iter().map(|r| r.parameters.clone()).collect::<Vec<_>>();
    assert_eq!(draws(&reports), draws(&again));
}

#[tokio::test]
async fn fault_injection_example_passes() {
    let reports = run_file(
        Profile::default(),
        repo("examples/fault_injection.yaml"),
        "fault",
    )
    .await;
    assert_eq!(reports[0].outcome, Outcome::Pass, "{}", explain(&reports));
    assert_eq!(reports[0].assertions.len(), 6);
}

#[tokio::test]
async fn blink_example_skips_without_its_pins() {
    // The peer has no J1-12 or J1-16: a skip, never a pass.
    let reports = run_file(
        Profile::default(),
        repo("examples/gpio_blink.yaml"),
        "blink",
    )
    .await;
    let r = &reports[0];
    assert_eq!(r.outcome, Outcome::Skipped, "{}", explain(&reports));
    let reason = r.reason.as_deref().unwrap();
    assert!(reason.contains("J1-12"), "{reason}");
    assert!(r.assertions.is_empty());
}

#[tokio::test]
async fn missing_capability_skips() {
    let mut profile = Profile::default();
    profile.features.retain(|f| f != "wave");
    let reports = run_file(profile, repo("examples/gpio_loopback.yaml"), "nowave").await;
    for r in &reports {
        assert_eq!(r.outcome, Outcome::Skipped, "{}", explain(&reports));
    }
}

#[tokio::test]
async fn wrong_machine_fails_when_asked_to() {
    let reports = run_text(
        Profile {
            machine: "other-board".into(),
            ..Profile::default()
        },
        "version: 2\nname: m\nduration: 5ms\n\
         requires: {machine: devkit-mpc5744p, on_missing: fail}\n\
         assertions:\n  - digital: {pin: J1-2, equals: low}\n",
    )
    .await;
    assert_eq!(reports[0].outcome, Outcome::Fail, "{}", explain(&reports));
    assert!(reports[0].reason.as_deref().unwrap().contains("machine"));
}

#[tokio::test]
async fn a_wrong_expectation_fails() {
    let reports = run_text(
        Profile::default(),
        "version: 2\nname: wrong\nduration: 20ms\n\
         stimuli:\n  - at: 1ms\n    digital: {pin: J1-4, value: low}\n\
         assertions:\n  - name: echo\n    window: {start: 5ms, end: 20ms}\n    digital: {pin: J1-2, equals: high}\n",
    )
    .await;
    let r = &reports[0];
    assert_eq!(r.outcome, Outcome::Fail, "{}", explain(&reports));
    assert_eq!(r.assertions[0].outcome, Outcome::Fail);
}

#[tokio::test]
async fn wait_until_timeout_fails() {
    let reports = run_text(
        Profile::default(),
        "version: 2\nname: wait\nduration: 5ms\n\
         setup:\n  - wait_until: {pin: J1-2, equals: high, timeout: 10ms}\n\
         assertions:\n  - digital: {pin: J1-2, equals: low}\n",
    )
    .await;
    assert_eq!(reports[0].outcome, Outcome::Fail, "{}", explain(&reports));
    assert!(reports[0].reason.as_deref().unwrap().contains("wait_until"));
}

#[tokio::test]
async fn reset_and_button_raw_drive_run() {
    let reports = run_text(
        Profile::default(),
        "version: 2\nname: reset\nduration: 30ms\n\
         setup:\n  - reset: true\n\
         stimuli:\n  - at: 5ms\n    raw: {pin: part:SW1, value: 1, duration: 10ms}\n\
         assertions:\n  - name: pressed\n    window: {start: 6ms, end: 14ms}\n    digital: {pin: net:SW1, equals: high}\n\
         \x20 - name: released\n    window: {start: 16ms, end: 30ms}\n    digital: {pin: net:SW1, equals: low}\n",
    )
    .await;
    assert_eq!(reports[0].outcome, Outcome::Pass, "{}", explain(&reports));
}

#[tokio::test]
async fn hil_timebase_is_an_error_not_a_pass() {
    let reports = run_text(
        Profile::default(),
        "version: 2\nname: hil\ntimebase: hil\nduration: 5ms\n\
         assertions:\n  - digital: {pin: J1-2, equals: low}\n",
    )
    .await;
    assert_eq!(reports[0].outcome, Outcome::Error);
    assert!(reports[0]
        .reason
        .as_deref()
        .unwrap()
        .contains("no HIL backend"));
}

#[tokio::test]
async fn junit_keeps_outcomes_apart() {
    let mut reports = run_file(
        Profile::default(),
        repo("examples/fault_injection.yaml"),
        "junit",
    )
    .await;
    reports.extend(
        run_text(
            Profile::default(),
            "version: 2\nname: wrong\nduration: 10ms\n\
             assertions:\n  - digital: {pin: J1-2, equals: high}\n",
        )
        .await,
    );
    reports.extend(
        run_file(
            Profile::default(),
            repo("examples/gpio_blink.yaml"),
            "junit-b",
        )
        .await,
    );
    reports.extend(
        run_text(
            Profile::default(),
            "version: 2\nname: wall\ntimebase: wall\nduration: 1ms\n",
        )
        .await,
    );
    let xml = junit_xml(&reports);
    assert!(
        xml.contains(r#"tests="4" failures="1" errors="1" skipped="1""#),
        "{xml}"
    );
    assert!(xml.contains("<failure"));
    assert!(xml.contains("<error"));
    assert!(xml.contains("<skipped"));
}

#[tokio::test]
async fn replay_plays_the_pot_sweep_in_virtual_time() {
    let bridge = FakeBridge::spawn(Profile::default()).await;
    let mut client = Client::connect(&bridge.address).await.unwrap();
    let map = ReplayMapping::load(repo("examples/replay/pot_sweep_map.yaml")).unwrap();
    let trace = load_trace(repo("examples/replay/pot_sweep.csv"), &map).unwrap();
    let schedule = build_schedule(&trace, &map, None, 1_000_000).unwrap();
    let mut ls = Lockstep::start(&mut client, 1_000_000).await.unwrap();
    ls.capture(&["net:SW1".to_string()], &["net:ADC1_AN6".to_string()])
        .await
        .unwrap();
    let report = run_replay(&mut ls, &schedule, 0).await.unwrap();
    assert_eq!(report.ops, schedule.ops.len());
    assert_eq!(report.end - report.t0, schedule.end_ns);
    assert_eq!(ls.now(), report.end);

    let events = ls.take_events();
    let sw1: Vec<&CaptureEvent> = events
        .iter()
        .filter(|e| e.observe.id == "net:SW1")
        .collect();
    // Two repetitions of one press: low, then high and low twice.
    let rises = sw1
        .windows(2)
        .filter(|w| w[0].observe.value == "low" && w[1].observe.value == "high")
        .count();
    assert_eq!(rises, 2, "{sw1:?}");
    // The sweep reaches its final 3.0 V point, then the mapping's
    // release_at_end lets go and the pot (at 0) takes the net back.
    let adc: Vec<Microvolts> = events
        .iter()
        .filter(|e| e.observe.id == "net:ADC1_AN6")
        .filter_map(|e| e.observe.uv)
        .collect();
    assert!(adc.contains(&Microvolts(3_000_000)), "{adc:?}");
    assert!(adc.contains(&Microvolts(1_000_000)), "{adc:?}");
    assert_eq!(adc.last(), Some(&Microvolts(0)));
}

#[tokio::test]
async fn plant_cosimulates_a_heater_loop() {
    let bridge = FakeBridge::spawn(Profile::default()).await;
    let mut client = Client::connect(&bridge.address).await.unwrap();
    let mut plant = Plant::start(&mut client, 1_000_000, &["pad:PC12", "J1-2"])
        .await
        .unwrap();
    assert_eq!(plant.level("J1-2"), Some(false));

    // Scheduled input lands mid-step at exactly its time.
    plant
        .schedule(
            5_000_000,
            &[SensorValue::Digital {
                pin: "J1-4".into(),
                state: qsi_client::DigitalState::High,
            }],
        )
        .await
        .unwrap();
    let point = plant.advance_to(10_000_000).await.unwrap();
    assert_eq!(point.t, 10_000_000);
    let rise = point
        .events
        .iter()
        .find(|e| e.observe.id == "net:PA3" && e.observe.value == "high")
        .expect("J1-2 rose");
    assert_eq!(rise.observe.t, 5_000_000);
    assert_eq!(plant.level("J1-2"), Some(true));

    // Closed loop: the sensor voltage falls while the LED (heater) is on,
    // the firmware lowers the duty, and the loop settles. No solver: one
    // explicit step per synchronisation point.
    let mut temp_v: f64 = 3.0;
    let mut on_points = 0u32;
    plant
        .cosimulate(10_000_000, 400_000_000, |_, pl| {
            let heater_on = pl.level("pad:PC12") == Some(false);
            if heater_on {
                on_points += 1;
            }
            temp_v += if heater_on { -0.05 } else { 0.05 };
            temp_v = temp_v.clamp(0.0, 3.3);
            vec![SensorValue::volts("net:ADC1_AN6", temp_v)]
        })
        .await
        .unwrap();
    assert_eq!(plant.now(), 400_000_000);
    assert!(on_points > 0);
    let adc = plant.read("net:ADC1_AN6").await.unwrap();
    let uv = adc.uv.unwrap().get();
    assert!((0..=3_300_000).contains(&uv));
    plant.release_all().await.unwrap();
}

#[test]
fn v1_fixture_migrates_and_compiles() {
    let sc = load_scenario(fixture("v1_analog_control.yaml")).unwrap();
    assert_eq!(sc.source_version, 1);
    let inst = sc.instantiate(0).unwrap();
    assert_eq!(inst.plan.timeline.len(), 3);
    assert_eq!(inst.plan.checks.len(), 1);
    assert_eq!(inst.plan.duration_ns, 300_000_000);
    // The 4.0 V stimulus survives migration: the supply check is the
    // bridge's (and the client's) at run time, not the loader's.
}

fn recorded(name: &str) -> Vec<CaptureEvent> {
    std::fs::read_to_string(fixture(name))
        .unwrap()
        .lines()
        .map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).unwrap();
            let seq = v["seq"].as_i64().unwrap();
            let t = v["t"].as_i64().unwrap();
            CaptureEvent::from_observe(Observe::from_value(&v, seq, t).unwrap())
        })
        .collect()
}

#[test]
fn assertions_evaluate_on_a_recorded_trace() {
    let events = recorded("led_pwm_30pct.jsonl");
    let sc = parse_scenario(
        "version: 2\nname: rec\nduration: 60ms\n\
         assertions:\n\
         \x20 - name: duty\n    window: {start: 10ms, end: 60ms}\n    pwm: {pin: net:LED_GREEN, active: low, duty_cycle: {min: 29.5%, max: 30.5%}, frequency: {min: 99Hz, max: 101Hz}}\n\
         \x20 - name: wrong_duty\n    window: {start: 10ms, end: 60ms}\n    pwm: {pin: net:LED_GREEN, active: high, duty_cycle: {min: 29.5%, max: 30.5%}}\n\
         \x20 - name: falls\n    window: {start: 0ms, end: 60ms}\n    digital: {pin: net:LED_GREEN, edges: {edge: falling, min: 5, max: 5}}\n\
         \x20 - name: idle_high\n    window: {start: 0ms, end: 9ms}\n    digital: {pin: net:LED_GREEN, equals: high}\n\
         \x20 - name: too_short\n    window: {start: 10ms, end: 15ms}\n    pwm: {pin: net:LED_GREEN, active: low, duty_cycle: {min: 0%, max: 100%}}\n",
        &BTreeMap::new(),
    )
    .unwrap();
    let plan = sc.instantiate(0).unwrap().plan;
    let key = |p: &str| Some(p.to_string());
    let results = evaluate_checks(&plan.checks, &events, 0, plan.duration_ns, &key);
    let got: Vec<(&str, Outcome)> = results
        .iter()
        .map(|r| (r.name.as_str(), r.outcome))
        .collect();
    assert_eq!(
        got,
        vec![
            ("duty", Outcome::Pass),
            ("wrong_duty", Outcome::Fail),
            ("falls", Outcome::Pass),
            ("idle_high", Outcome::Pass),
            ("too_short", Outcome::Inconclusive),
        ],
        "{results:#?}"
    );
}
