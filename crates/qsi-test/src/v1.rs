// e200 fork only. Not an upstream QEMU file.

//! Version 1 scenarios, read as before and migrated to version 2.
//!
//! Loading is unchanged: the same fields, `timebase: simulation` only,
//! the same duration and stimulus checks. The file is then rewritten as a
//! version 2 tree:
//!
//! | Version 1 | Version 2 |
//! | --- | --- |
//! | `capture.pins` | `capture.channels` |
//! | stimulus `value: high` (a digital state) | `digital: {pin, value}` |
//! | stimulus `value: 3200` (any other integer) | `raw: {pin, value}` |
//! | stimulus `voltage` | `analog: {pin, voltage}` |
//! | stimulus `fault` | `fault: {pin, type}` |
//! | `digital_state` (`expected`, default `low`) | `digital: {pin, equals}` |
//! | `rising_edge` / `falling_edge` | `digital: {edges: {edge, min: 1}}` |
//! | `edge_count` | `digital: {edges: {edge: any, min, max}}` |
//! | `pwm_duty` / `duty_cycle` | `pwm: {duty_cycle: {min, max}}` (default 0% to 100%) |
//! | `frequency` / `frequency_range` (bare numbers are Hz) | `pwm: {frequency}` |
//! | `analog_range` | `analog: {pin, min, max}` |
//!
//! Two behaviours change with the migration, both towards stricter
//! results: an assertion without a window covers t0 to the end of the
//! run (version 1 used the span of whatever was captured), and a level
//! known before the window counts (version 1 needed an event inside it).
//! An unknown assertion `type` is refused at load time instead of failing
//! at run time.

use crate::schema::ScenarioError;
use qsi_client::DigitalState;
use qsi_protocol::parse_duration_ns;
use serde::Deserialize;
use serde_yaml::{Mapping, Value};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Deserialize)]
struct ScenarioV1 {
    version: u32,
    name: String,
    #[serde(default = "default_timebase")]
    timebase: String,
    duration: String,
    #[serde(default)]
    quantum: Option<String>,
    #[serde(default)]
    aliases: BTreeMap<String, String>,
    #[serde(default)]
    capture: CaptureV1,
    #[serde(default)]
    stimuli: Vec<StimulusV1>,
    #[serde(default)]
    assertions: Vec<AssertionV1>,
}

fn default_timebase() -> String {
    "simulation".into()
}

#[derive(Clone, Debug, Default, Deserialize)]
struct CaptureV1 {
    #[serde(default)]
    pins: Vec<String>,
    #[serde(default)]
    output: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct StimulusV1 {
    at: String,
    pin: String,
    #[serde(default)]
    value: Option<String>,
    #[serde(default)]
    voltage: Option<String>,
    #[serde(default)]
    fault: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct AssertionV1 {
    #[serde(rename = "type")]
    kind: String,
    pin: String,
    #[serde(default)]
    expected: Option<String>,
    #[serde(default)]
    window: Option<WindowV1>,
    #[serde(default)]
    minimum: Option<String>,
    #[serde(default)]
    maximum: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct WindowV1 {
    start: String,
    end: String,
}

/// Read version 1 `text` with the version 1 rules and return the
/// equivalent version 2 YAML tree.
///
/// # Errors
///
/// What version 1 refused (another timebase, a stimulus with nothing to
/// apply, a bad time), and assertion types version 1 did not know.
pub fn migrate_text(text: &str) -> Result<Value, ScenarioError> {
    let v1: ScenarioV1 = serde_yaml::from_str(text)?;
    if v1.version != 1 {
        return Err(ScenarioError::invalid(format!(
            "scenario version {} is not version 1",
            v1.version
        )));
    }
    if v1.timebase != "simulation" {
        return Err(ScenarioError::invalid(
            "only timebase: simulation is supported",
        ));
    }
    validate(&v1)?;
    migrate(&v1)
}

fn validate(sc: &ScenarioV1) -> Result<(), ScenarioError> {
    parse_duration_ns(&sc.duration).map_err(ScenarioError::Invalid)?;
    for s in &sc.stimuli {
        parse_duration_ns(&s.at).map_err(ScenarioError::Invalid)?;
        if s.value.is_none() && s.voltage.is_none() && s.fault.is_none() {
            return Err(ScenarioError::invalid(format!(
                "stimulus at {} for {} has no value, voltage or fault",
                s.at, s.pin
            )));
        }
    }
    for a in &sc.assertions {
        if let Some(w) = &a.window {
            parse_duration_ns(&w.start).map_err(ScenarioError::Invalid)?;
            parse_duration_ns(&w.end).map_err(ScenarioError::Invalid)?;
        }
    }
    Ok(())
}

fn map(pairs: Vec<(&str, Value)>) -> Value {
    let mut m = Mapping::new();
    for (k, v) in pairs {
        if !v.is_null() {
            m.insert(Value::from(k), v);
        }
    }
    Value::Mapping(m)
}

fn opt(s: &Option<String>) -> Value {
    s.as_ref()
        .map(|v| Value::from(v.as_str()))
        .unwrap_or(Value::Null)
}

fn migrate(sc: &ScenarioV1) -> Result<Value, ScenarioError> {
    let mut stimuli = Vec::new();
    for s in &sc.stimuli {
        // Version 1 applied the first of fault, voltage, value.
        let action = if let Some(f) = &s.fault {
            (
                "fault",
                map(vec![
                    ("pin", s.pin.as_str().into()),
                    ("type", f.as_str().into()),
                ]),
            )
        } else if let Some(v) = &s.voltage {
            (
                "analog",
                map(vec![
                    ("pin", s.pin.as_str().into()),
                    ("voltage", v.as_str().into()),
                ]),
            )
        } else {
            let v = s.value.as_deref().unwrap_or_default();
            if DigitalState::parse(v).is_ok() {
                (
                    "digital",
                    map(vec![("pin", s.pin.as_str().into()), ("value", v.into())]),
                )
            } else if let Ok(n) = v.parse::<i64>() {
                (
                    "raw",
                    map(vec![("pin", s.pin.as_str().into()), ("value", n.into())]),
                )
            } else {
                return Err(ScenarioError::invalid(format!("bad stimulus value {v}")));
            }
        };
        stimuli.push(map(vec![("at", s.at.as_str().into()), action]));
    }

    let mut assertions = Vec::new();
    for (i, a) in sc.assertions.iter().enumerate() {
        let pin: Value = a.pin.as_str().into();
        let (kind, body) = match a.kind.as_str() {
            "digital_state" => (
                "digital",
                map(vec![
                    ("pin", pin),
                    ("equals", a.expected.as_deref().unwrap_or("low").into()),
                ]),
            ),
            "rising_edge" | "falling_edge" => (
                "digital",
                map(vec![
                    ("pin", pin),
                    (
                        "edges",
                        map(vec![
                            ("edge", a.kind.trim_end_matches("_edge").into()),
                            ("min", 1.into()),
                        ]),
                    ),
                ]),
            ),
            "edge_count" => {
                let num = |s: &Option<String>| -> Result<Value, ScenarioError> {
                    match s {
                        None => Ok(Value::Null),
                        Some(t) => t.trim().parse::<u64>().map(Value::from).map_err(|_| {
                            ScenarioError::invalid(format!(
                                "assertion {i}: edge_count bound {t} is not a count"
                            ))
                        }),
                    }
                };
                let (lo, hi) = (num(&a.minimum)?, num(&a.maximum)?);
                let lo = if lo.is_null() && hi.is_null() {
                    0.into()
                } else {
                    lo
                };
                (
                    "digital",
                    map(vec![
                        ("pin", pin),
                        (
                            "edges",
                            map(vec![("edge", "any".into()), ("min", lo), ("max", hi)]),
                        ),
                    ]),
                )
            }
            "pwm_duty" | "duty_cycle" => (
                "pwm",
                map(vec![
                    ("pin", pin),
                    (
                        "duty_cycle",
                        map(vec![
                            ("min", a.minimum.as_deref().unwrap_or("0%").into()),
                            ("max", a.maximum.as_deref().unwrap_or("100%").into()),
                        ]),
                    ),
                ]),
            ),
            "frequency" | "frequency_range" => {
                let hz = |s: &Option<String>| -> Value {
                    match s {
                        None => Value::Null,
                        Some(t) if t.trim().parse::<f64>().is_ok() => {
                            format!("{}Hz", t.trim()).into()
                        }
                        Some(t) => t.as_str().into(),
                    }
                };
                let (lo, hi) = (hz(&a.minimum), hz(&a.maximum));
                let lo = if lo.is_null() && hi.is_null() {
                    "0Hz".into()
                } else {
                    lo
                };
                (
                    "pwm",
                    map(vec![
                        ("pin", pin),
                        ("frequency", map(vec![("min", lo), ("max", hi)])),
                    ]),
                )
            }
            "analog_range" => {
                let lo = opt(&a.minimum);
                let hi = opt(&a.maximum);
                if lo.is_null() && hi.is_null() {
                    return Err(ScenarioError::invalid(format!(
                        "assertion {i}: analog_range has neither minimum nor maximum"
                    )));
                }
                ("analog", map(vec![("pin", pin), ("min", lo), ("max", hi)]))
            }
            other => {
                return Err(ScenarioError::invalid(format!(
                    "assertion {i}: unsupported assertion type {other}"
                )))
            }
        };
        let window = a
            .window
            .as_ref()
            .map(|w| {
                map(vec![
                    ("start", w.start.as_str().into()),
                    ("end", w.end.as_str().into()),
                ])
            })
            .unwrap_or(Value::Null);
        assertions.push(map(vec![
            ("name", format!("{} {}", a.kind, a.pin).into()),
            ("window", window),
            (kind, body),
        ]));
    }

    let mut aliases = Mapping::new();
    for (k, v) in &sc.aliases {
        aliases.insert(k.as_str().into(), v.as_str().into());
    }
    let capture = map(vec![
        (
            "channels",
            Value::Sequence(sc.capture.pins.iter().map(|p| p.as_str().into()).collect()),
        ),
        ("output", opt(&sc.capture.output)),
    ]);
    Ok(map(vec![
        ("version", 2.into()),
        ("name", sc.name.as_str().into()),
        ("timebase", "simulation".into()),
        ("duration", sc.duration.as_str().into()),
        ("quantum", opt(&sc.quantum)),
        ("aliases", Value::Mapping(aliases)),
        ("capture", capture),
        ("stimuli", Value::Sequence(stimuli)),
        ("assertions", Value::Sequence(assertions)),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    const V1: &str = r#"
version: 1
name: legacy
timebase: simulation
duration: 300ms
quantum: 1ms
aliases:
  IN: net:ADC1_AN6
capture:
  pins: [IN]
  output: legacy.jsonl
stimuli:
  - {at: 0ms, pin: IN, voltage: 1.0V}
  - {at: 5ms, pin: J1-4, value: high}
  - {at: 6ms, pin: part:RV1, value: "3200"}
  - {at: 7ms, pin: J1-4, fault: stuck_low}
assertions:
  - {type: analog_range, pin: IN, window: {start: 0ms, end: 90ms}, minimum: 0.9V, maximum: 1.1V}
  - {type: digital_state, pin: J1-2}
  - {type: rising_edge, pin: J1-2}
  - {type: edge_count, pin: J1-2, minimum: "2", maximum: "4"}
  - {type: pwm_duty, pin: J1-2, minimum: 20%}
  - {type: frequency, pin: J1-2, minimum: "999", maximum: 1.001kHz}
"#;

    #[test]
    fn migrates_every_v1_field() {
        let v2 = migrate_text(V1).unwrap();
        assert_eq!(v2["version"], Value::from(2));
        assert_eq!(v2["capture"]["channels"][0], Value::from("IN"));
        assert_eq!(v2["stimuli"][0]["analog"]["voltage"], Value::from("1.0V"));
        assert_eq!(v2["stimuli"][1]["digital"]["value"], Value::from("high"));
        assert_eq!(v2["stimuli"][2]["raw"]["value"], Value::from(3200));
        assert_eq!(v2["stimuli"][3]["fault"]["type"], Value::from("stuck_low"));
        assert_eq!(v2["assertions"][1]["digital"]["equals"], Value::from("low"));
        assert_eq!(
            v2["assertions"][2]["digital"]["edges"]["edge"],
            Value::from("rising")
        );
        assert_eq!(
            v2["assertions"][3]["digital"]["edges"]["max"],
            Value::from(4)
        );
        assert_eq!(
            v2["assertions"][4]["pwm"]["duty_cycle"]["max"],
            Value::from("100%")
        );
        assert_eq!(
            v2["assertions"][5]["pwm"]["frequency"]["min"],
            Value::from("999Hz")
        );
        assert_eq!(
            v2["assertions"][5]["pwm"]["frequency"]["max"],
            Value::from("1.001kHz")
        );
    }

    #[test]
    fn migrated_v1_loads_as_v2() {
        let sc = crate::schema::parse_scenario(V1, &BTreeMap::new()).unwrap();
        assert_eq!(sc.source_version, 1);
        let inst = sc.instantiate(0).unwrap();
        assert_eq!(inst.plan.duration_ns, 300_000_000);
        assert_eq!(inst.plan.timeline.len(), 4);
        assert_eq!(inst.plan.checks.len(), 6);
        assert_eq!(inst.plan.capture.channels, vec!["net:ADC1_AN6"]);
    }

    #[test]
    fn v1_rules_still_apply() {
        let wall = V1.replace("timebase: simulation", "timebase: wall");
        assert!(migrate_text(&wall)
            .unwrap_err()
            .to_string()
            .contains("only timebase"));
        let empty = "version: 1\nname: x\nduration: 1ms\nstimuli:\n  - {at: 0ms, pin: a}\n";
        assert!(migrate_text(empty)
            .unwrap_err()
            .to_string()
            .contains("no value"));
        let unknown =
            "version: 1\nname: x\nduration: 1ms\nassertions:\n  - {type: vibes, pin: a}\n";
        assert!(migrate_text(unknown)
            .unwrap_err()
            .to_string()
            .contains("vibes"));
    }
}
