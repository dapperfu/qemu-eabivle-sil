// e200 fork only. Not an upstream QEMU file.

//! Assertions evaluated on recorded events, in virtual time.
//!
//! Evaluation needs nothing but the events: it runs the same on a live
//! recording and on a capture file. For each assertion the level at the
//! start of the window is the last event at or before the start; the
//! events after the start up to the end (inclusive) follow. A signal
//! whose level at the start is unknown gives [`Outcome::Inconclusive`],
//! never a pass. PWM timing comes from `qsi_capture::measure_channel`.

use qsi_capture::{measure_channel, CaptureEvent};

/// Result of an assertion, or of a whole test case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Measured and within limits.
    Pass,
    /// Measured and outside limits, or a step of the scenario failed.
    Fail,
    /// Not enough was recorded to decide.
    Inconclusive,
    /// Not run: READY does not have what the scenario requires.
    Skipped,
    /// Not run to the end: a refusal, a lost connection, no backend.
    Error,
}

impl Outcome {
    /// Word for console output and logs.
    pub fn label(self) -> &'static str {
        match self {
            Outcome::Pass => "PASS",
            Outcome::Fail => "FAIL",
            Outcome::Inconclusive => "INCONCLUSIVE",
            Outcome::Skipped => "SKIPPED",
            Outcome::Error => "ERROR",
        }
    }
}

/// Edge direction to count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgeKind {
    /// Low to high.
    Rising,
    /// High to low.
    Falling,
    /// Either.
    Any,
}

/// What an assertion checks.
#[derive(Clone, Debug, PartialEq)]
pub enum CheckKind {
    /// The level held through the window.
    Level {
        /// Signal name.
        pin: String,
        /// `high`, `low`, `float`, ...
        expected: String,
    },
    /// The number of edges in the window.
    Edges {
        /// Signal name.
        pin: String,
        /// Direction.
        edge: EdgeKind,
        /// At least.
        min: u64,
        /// At most.
        max: u64,
    },
    /// Every voltage in the window, in microvolts.
    Analog {
        /// Signal name.
        pin: String,
        /// Lowest allowed.
        lo: i64,
        /// Highest allowed.
        hi: i64,
    },
    /// PWM timing of the window.
    Pwm {
        /// Signal name.
        pin: String,
        /// The on time is the high time (else the low time).
        active_high: bool,
        /// Duty cycle bounds, as fractions.
        duty: Option<(f64, f64)>,
        /// Frequency bounds, hertz.
        frequency: Option<(f64, f64)>,
        /// Period bounds, nanoseconds.
        period: Option<(f64, f64)>,
    },
}

impl CheckKind {
    /// The signal checked.
    pub fn pin(&self) -> &str {
        match self {
            CheckKind::Level { pin, .. }
            | CheckKind::Edges { pin, .. }
            | CheckKind::Analog { pin, .. }
            | CheckKind::Pwm { pin, .. } => pin,
        }
    }

    /// Short name of the kind.
    pub fn label(&self) -> &'static str {
        match self {
            CheckKind::Level { .. } => "digital.equals",
            CheckKind::Edges { .. } => "digital.edges",
            CheckKind::Analog { .. } => "analog",
            CheckKind::Pwm { .. } => "pwm",
        }
    }
}

/// One assertion, its window relative to t0.
#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    /// Name for reports.
    pub name: String,
    /// Start and end from t0, inclusive; `None` is t0 to the end.
    pub window: Option<(i64, i64)>,
    /// What to check.
    pub kind: CheckKind,
}

/// Result of one assertion.
#[derive(Clone, Debug)]
pub struct AssertionResult {
    /// Assertion name.
    pub name: String,
    /// Kind label.
    pub kind: String,
    /// Signal name.
    pub pin: String,
    /// Verdict.
    pub outcome: Outcome,
    /// What was measured.
    pub detail: String,
}

/// Evaluate `checks` on `events`. Windows are relative to `t0`; a check
/// without a window covers `t0` to `t0 + duration_ns`. `key` maps a signal
/// name to the OBSERVE `id` of its events; when it returns `None` the
/// name is matched against each event's id, pad, net and channel.
///
/// # Examples
///
/// ```
/// use qsi_test::{evaluate_checks, Check, CheckKind, Outcome};
/// let check = Check {
///     name: "low".into(),
///     window: None,
///     kind: CheckKind::Level { pin: "net:PA3".into(), expected: "low".into() },
/// };
/// // Nothing recorded: inconclusive, never a pass.
/// let r = evaluate_checks(&[check], &[], 0, 10, &|_| None);
/// assert_eq!(r[0].outcome, Outcome::Inconclusive);
/// ```
pub fn evaluate_checks(
    checks: &[Check],
    events: &[CaptureEvent],
    t0: i64,
    duration_ns: i64,
    key: &dyn Fn(&str) -> Option<String>,
) -> Vec<AssertionResult> {
    checks
        .iter()
        .map(|c| {
            let (start, end) = match c.window {
                Some((s, e)) => (t0 + s, t0 + e),
                None => (t0, t0 + duration_ns),
            };
            let pin = c.kind.pin();
            let mut mine: Vec<&CaptureEvent> = events
                .iter()
                .filter(|e| matches_pin(e, pin, key(pin).as_deref()))
                .collect();
            mine.sort_by_key(|e| e.observe.t);
            let (outcome, detail) = evaluate_one(&c.kind, &mine, start, end);
            AssertionResult {
                name: c.name.clone(),
                kind: c.kind.label().into(),
                pin: pin.into(),
                outcome,
                detail,
            }
        })
        .collect()
}

fn matches_pin(e: &CaptureEvent, pin: &str, key: Option<&str>) -> bool {
    let o = &e.observe;
    if let Some(k) = key {
        return o.id == k;
    }
    let bare = pin
        .strip_prefix("pad:")
        .or_else(|| pin.strip_prefix("net:"))
        .unwrap_or(pin);
    o.id == pin
        || e.channel() == pin
        || o.pad.as_deref() == Some(bare)
        || (pin.starts_with("net:") && o.net.as_deref() == Some(bare))
}

fn level(value: &str) -> Option<bool> {
    match value {
        "high" | "1" | "on" => Some(true),
        "low" | "0" | "off" => Some(false),
        _ => None,
    }
}

pub(crate) fn value_matches(got: &str, expected: &str) -> bool {
    match (level(got), level(expected)) {
        (Some(a), Some(b)) => a == b,
        _ => got.eq_ignore_ascii_case(expected),
    }
}

/// Level at `start` and the events after it up to `end`.
fn split<'a>(
    mine: &[&'a CaptureEvent],
    start: i64,
    end: i64,
) -> (Option<&'a CaptureEvent>, Vec<&'a CaptureEvent>) {
    let initial = mine.iter().rev().find(|e| e.observe.t <= start).copied();
    let inside = mine
        .iter()
        .filter(|e| e.observe.t > start && e.observe.t <= end)
        .copied()
        .collect();
    (initial, inside)
}

/// The window as one channel, starting with the level at `start`.
fn as_trace(initial: &CaptureEvent, inside: &[&CaptureEvent], start: i64) -> Vec<CaptureEvent> {
    let mut out = Vec::with_capacity(inside.len() + 1);
    let mut first = initial.clone();
    first.observe.t = start;
    out.push(first);
    out.extend(inside.iter().map(|e| (*e).clone()));
    for e in &mut out {
        e.observe.id = "w".into();
        e.observe.pad = None;
    }
    out
}

fn fmt_ns(ns: f64) -> String {
    format!("{:.3} ms", ns / 1e6)
}

fn evaluate_one(
    kind: &CheckKind,
    mine: &[&CaptureEvent],
    start: i64,
    end: i64,
) -> (Outcome, String) {
    let (initial, inside) = split(mine, start, end);
    match kind {
        CheckKind::Level { expected, .. } => {
            let Some(initial) = initial else {
                return (
                    Outcome::Inconclusive,
                    "level at the window start is unknown".into(),
                );
            };
            let bad = std::iter::once(initial)
                .chain(inside.iter().copied())
                .find(|e| !value_matches(&e.observe.value, expected));
            match bad {
                None => (Outcome::Pass, format!("held {expected}")),
                Some(e) => (
                    Outcome::Fail,
                    format!(
                        "{} at {} ns, expected {expected}",
                        e.observe.value,
                        e.observe.t.max(start)
                    ),
                ),
            }
        }
        CheckKind::Edges { edge, min, max, .. } => {
            let Some(initial) = initial else {
                return (
                    Outcome::Inconclusive,
                    "level at the window start is unknown".into(),
                );
            };
            let m = measure_channel(&as_trace(initial, &inside, start), "w");
            let n = match edge {
                EdgeKind::Rising => m.rising,
                EdgeKind::Falling => m.falling,
                EdgeKind::Any => m.rising + m.falling,
            };
            let what = format!("{n} {edge:?} edges").to_ascii_lowercase();
            if n >= *min && n <= *max {
                (Outcome::Pass, what)
            } else if *max == u64::MAX {
                (Outcome::Fail, format!("{what}, expected at least {min}"))
            } else {
                (Outcome::Fail, format!("{what}, expected {min} to {max}"))
            }
        }
        CheckKind::Analog { lo, hi, .. } => {
            let vals: Vec<(i64, i64)> = initial
                .into_iter()
                .chain(inside.iter().copied())
                .filter_map(|e| e.observe.uv.map(|v| (e.observe.t.max(start), v.get())))
                .collect();
            if vals.is_empty() {
                return (
                    Outcome::Inconclusive,
                    "no voltage recorded in the window".into(),
                );
            }
            let min = vals.iter().map(|v| v.1).min().unwrap_or(0);
            let max = vals.iter().map(|v| v.1).max().unwrap_or(0);
            let bad: Vec<&(i64, i64)> = vals.iter().filter(|v| v.1 < *lo || v.1 > *hi).collect();
            let span = format!("{} samples, {min} uV to {max} uV", vals.len());
            if bad.is_empty() {
                (Outcome::Pass, span)
            } else {
                (
                    Outcome::Fail,
                    format!(
                        "{span}; {} outside, first {} uV at {} ns",
                        bad.len(),
                        bad[0].1,
                        bad[0].0
                    ),
                )
            }
        }
        CheckKind::Pwm {
            active_high,
            duty,
            frequency,
            period,
            ..
        } => {
            let Some(initial) = initial else {
                return (
                    Outcome::Inconclusive,
                    "level at the window start is unknown".into(),
                );
            };
            let trace = as_trace(initial, &inside, start);
            let m = measure_channel(&trace, "w");
            let (d, f, p) = if m.periods_ns.is_empty() {
                if m.rising + m.falling > 0 {
                    return (
                        Outcome::Inconclusive,
                        format!(
                            "{} edges but not one whole period in the window",
                            m.rising + m.falling
                        ),
                    );
                }
                // No edge at all: a constant level is a measurement too.
                match trace.iter().rev().find_map(|e| level(&e.observe.value)) {
                    Some(high) => (if high == *active_high { 1.0 } else { 0.0 }, 0.0, None),
                    None => {
                        return (
                            Outcome::Inconclusive,
                            format!("no digital level in the window ({})", initial.observe.value),
                        )
                    }
                }
            } else {
                let Some(high) = m.mean_duty() else {
                    return (Outcome::Inconclusive, "no high time measured".into());
                };
                let d = if *active_high { high } else { 1.0 - high };
                (d, m.frequency_hz().unwrap_or(0.0), m.mean_period_ns())
            };
            let mut detail = vec![
                format!("duty {:.3}%", d * 100.0),
                format!("{f:.4} Hz"),
                match p {
                    Some(p) => format!("period {}", fmt_ns(p)),
                    None => "no period".into(),
                },
                format!("{} periods", m.periods_ns.len()),
            ];
            let mut fail = Vec::new();
            if let Some((lo, hi)) = duty {
                if d < *lo || d > *hi {
                    fail.push(format!(
                        "duty outside {:.3}% to {:.3}%",
                        lo * 100.0,
                        hi * 100.0
                    ));
                }
            }
            if let Some((lo, hi)) = frequency {
                if f < *lo || f > *hi {
                    fail.push(format!("frequency outside {lo} Hz to {hi} Hz"));
                }
            }
            if let Some((lo, hi)) = period {
                match p {
                    Some(p) if p >= *lo && p <= *hi => {}
                    _ => fail.push(format!(
                        "period outside {} to {}",
                        fmt_ns(*lo),
                        if *hi == f64::MAX {
                            "any".into()
                        } else {
                            fmt_ns(*hi)
                        }
                    )),
                }
            }
            if fail.is_empty() {
                (Outcome::Pass, detail.join(", "))
            } else {
                detail.extend(fail);
                (Outcome::Fail, detail.join(", "))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qsi_protocol::{Microvolts, Observe};

    fn ev(t: i64, id: &str, value: &str, uv: Option<i64>) -> CaptureEvent {
        CaptureEvent::from_observe(Observe {
            seq: 0,
            t,
            id: id.into(),
            value: value.into(),
            net: id.strip_prefix("net:").map(str::to_string),
            pad: None,
            uv: uv.map(Microvolts),
            direction: None,
            function: None,
            cause: None,
            contention: false,
            fault: None,
            adc: vec![],
        })
    }

    /// An active-low PWM like Buttons_Pot_CAN's green LED: period 10 ms,
    /// low for `on_ns` at the start of each period, from `t_start`.
    fn pwm_low(t_start: i64, periods: i64, on_ns: i64) -> Vec<CaptureEvent> {
        let mut v = vec![ev(0, "net:LED_GREEN", "high", None)];
        for k in 0..periods {
            let base = t_start + k * 10_000_000;
            v.push(ev(base, "net:LED_GREEN", "low", None));
            v.push(ev(base + on_ns, "net:LED_GREEN", "high", None));
        }
        v
    }

    fn check(window: Option<(i64, i64)>, kind: CheckKind) -> Check {
        Check {
            name: "c".into(),
            window,
            kind,
        }
    }

    fn run(c: Check, events: &[CaptureEvent]) -> AssertionResult {
        evaluate_checks(&[c], events, 0, 300_000_000, &|_| None).remove(0)
    }

    #[test]
    fn pwm_duty_and_frequency_of_an_active_low_output() {
        // 77 of 255 steps on: 30.196 %.
        let on = 10_000_000 * 77 / 255;
        let events = pwm_low(1_000_000, 20, on);
        let pwm = |duty, frequency| {
            check(
                Some((50_000_000, 150_000_000)),
                CheckKind::Pwm {
                    pin: "net:LED_GREEN".into(),
                    active_high: false,
                    duty,
                    frequency,
                    period: Some((9.9e6, 10.1e6)),
                },
            )
        };
        let r = run(pwm(Some((0.300, 0.304)), Some((99.0, 101.0))), &events);
        assert_eq!(r.outcome, Outcome::Pass, "{}", r.detail);
        let r = run(pwm(Some((0.19, 0.21)), None), &events);
        assert_eq!(r.outcome, Outcome::Fail);
        assert!(r.detail.contains("duty 30.196%"), "{}", r.detail);
    }

    #[test]
    fn constant_output_is_a_measured_zero_duty() {
        let events = vec![ev(0, "net:LED_GREEN", "high", None)];
        let r = run(
            check(
                Some((10, 20)),
                CheckKind::Pwm {
                    pin: "net:LED_GREEN".into(),
                    active_high: false,
                    duty: Some((0.1, 0.2)),
                    frequency: None,
                    period: None,
                },
            ),
            &events,
        );
        assert_eq!(r.outcome, Outcome::Fail);
        assert!(r.detail.contains("duty 0.000%"));
        // A single edge is not a period.
        let events = vec![
            ev(0, "net:LED_GREEN", "high", None),
            ev(15, "net:LED_GREEN", "low", None),
        ];
        let r = run(
            check(
                Some((10, 20)),
                CheckKind::Pwm {
                    pin: "net:LED_GREEN".into(),
                    active_high: true,
                    duty: Some((0.1, 0.2)),
                    frequency: None,
                    period: None,
                },
            ),
            &events,
        );
        assert_eq!(r.outcome, Outcome::Inconclusive);
    }

    #[test]
    fn level_held_uses_the_level_before_the_window() {
        let events = vec![
            ev(5, "net:PA3", "low", None),
            ev(100, "net:PA3", "high", None),
        ];
        let lvl = |w, e: &str| {
            check(
                Some(w),
                CheckKind::Level {
                    pin: "net:PA3".into(),
                    expected: e.into(),
                },
            )
        };
        assert_eq!(run(lvl((10, 90), "low"), &events).outcome, Outcome::Pass);
        let r = run(lvl((10, 110), "low"), &events);
        assert_eq!(r.outcome, Outcome::Fail);
        assert!(r.detail.contains("high at 100"));
        assert_eq!(
            run(lvl((0, 4), "low"), &events).outcome,
            Outcome::Inconclusive
        );
        // An undefined level is not low.
        let events = vec![ev(0, "net:PA3", "float", None)];
        assert_eq!(run(lvl((1, 2), "low"), &events).outcome, Outcome::Fail);
        assert_eq!(run(lvl((1, 2), "float"), &events).outcome, Outcome::Pass);
    }

    #[test]
    fn edge_counts_in_a_window() {
        // 32 Hz square: a change every 15.625 ms.
        let mut events = vec![ev(0, "net:PA4", "low", None)];
        for k in 1..=64 {
            let v = if k % 2 == 1 { "high" } else { "low" };
            events.push(ev(k * 15_625_000, "net:PA4", v, None));
        }
        let edges = |edge, min, max| {
            check(
                Some((0, 500_000_000)),
                CheckKind::Edges {
                    pin: "net:PA4".into(),
                    edge,
                    min,
                    max,
                },
            )
        };
        // 0..500 ms holds changes at 15.625 .. 500 ms: 32 changes.
        assert_eq!(
            run(edges(EdgeKind::Any, 32, 32), &events).outcome,
            Outcome::Pass
        );
        assert_eq!(
            run(edges(EdgeKind::Rising, 16, 16), &events).outcome,
            Outcome::Pass
        );
        let r = run(edges(EdgeKind::Falling, 17, u64::MAX), &events);
        assert_eq!(r.outcome, Outcome::Fail);
        assert!(r.detail.contains("16 falling edges"), "{}", r.detail);
    }

    #[test]
    fn analog_range_and_matching_by_key() {
        let events = vec![
            ev(0, "net:ADC1_AN6", "between", Some(1_000_000)),
            ev(10, "net:ADC1_AN6", "between", Some(1_050_000)),
            ev(20, "net:ADC1_AN6", "high", Some(2_500_000)),
            ev(10, "net:OTHER", "low", Some(0)),
        ];
        let a = |w| {
            check(
                Some(w),
                CheckKind::Analog {
                    pin: "IN".into(),
                    lo: 900_000,
                    hi: 1_100_000,
                },
            )
        };
        let key = |p: &str| (p == "IN").then(|| "net:ADC1_AN6".to_string());
        let r = evaluate_checks(&[a((0, 15))], &events, 0, 100, &key).remove(0);
        assert_eq!(r.outcome, Outcome::Pass, "{}", r.detail);
        let r = evaluate_checks(&[a((0, 25))], &events, 0, 100, &key).remove(0);
        assert_eq!(r.outcome, Outcome::Fail);
        // Without the key, "IN" matches nothing.
        let r = evaluate_checks(&[a((0, 25))], &events, 0, 100, &|_| None).remove(0);
        assert_eq!(r.outcome, Outcome::Inconclusive);
    }

    #[test]
    fn windows_are_relative_to_t0_and_default_to_the_run() {
        let events = vec![ev(1_000, "net:PA3", "high", None)];
        let c = check(
            None,
            CheckKind::Level {
                pin: "net:PA3".into(),
                expected: "high".into(),
            },
        );
        let r = evaluate_checks(std::slice::from_ref(&c), &events, 1_000, 50, &|_| None);
        assert_eq!(r[0].outcome, Outcome::Pass);
        let r = evaluate_checks(&[c], &events, 900, 50, &|_| None);
        assert_eq!(r[0].outcome, Outcome::Inconclusive);
    }
}
