// e200 fork only. Not an upstream QEMU file.

//! PWM decoder: one cycle per active edge, with period, active time and
//! duty, from exact simulation timestamps.
//!
//! Timer PWM output at the pins (FlexPWM, eTimer, eMIOS) is not modelled
//! by QEMU yet (HANDOFF item 13); this applies to GPIO-generated PWM,
//! harness-generated waves and replayed or HIL captures.

use crate::signal::Signal;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct PwmCycle {
    /// Active edge that starts the cycle.
    pub start_ns: i64,
    pub period_ns: i64,
    /// Time at the active level within the cycle.
    pub active_ns: i64,
    /// `active_ns / period_ns`, 0.0 to 1.0.
    pub duty: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PwmDecode {
    pub cycles: Vec<PwmCycle>,
    /// Active edge with no complete cycle after it (capture end).
    pub incomplete_tail: bool,
}

/// Decode PWM cycles. `active_high` chooses the active level and so the
/// edge that starts a cycle.
pub fn decode_pwm(signal: &Signal, active_high: bool) -> PwmDecode {
    let mut out = PwmDecode::default();
    let starts: Vec<usize> = signal
        .edges
        .iter()
        .enumerate()
        .filter(|(_, e)| e.level == active_high)
        .map(|(i, _)| i)
        .collect();
    for w in starts.windows(2) {
        let (a, b) = (signal.edges[w[0]], signal.edges[w[1]]);
        let period = b.t - a.t;
        let active = signal.edges[w[0] + 1].t - a.t;
        out.cycles.push(PwmCycle {
            start_ns: a.t,
            period_ns: period,
            active_ns: active,
            duty: if period > 0 {
                active as f64 / period as f64
            } else {
                0.0
            },
        });
    }
    out.incomplete_tail = !starts.is_empty();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pwm(period: i64, high: i64, n: i64) -> Signal {
        let mut edges = Vec::new();
        for i in 0..n {
            edges.push((i * period + 100, true));
            edges.push((i * period + 100 + high, false));
        }
        Signal::from_levels(false, &edges)
    }

    #[test]
    fn duty_and_period() {
        let d = decode_pwm(&pwm(1_000_000, 200_000, 5), true);
        assert_eq!(d.cycles.len(), 4);
        for c in &d.cycles {
            assert_eq!(c.period_ns, 1_000_000);
            assert_eq!(c.active_ns, 200_000);
            assert!((c.duty - 0.2).abs() < 1e-12);
        }
        assert!(d.incomplete_tail);
    }

    #[test]
    fn active_low() {
        let d = decode_pwm(&pwm(1_000, 250, 3), false);
        assert_eq!(d.cycles.len(), 2);
        assert_eq!(d.cycles[0].active_ns, 750);
    }

    #[test]
    fn flat_line_has_no_cycles() {
        let d = decode_pwm(&Signal::from_levels(true, &[]), true);
        assert!(d.cycles.is_empty());
        assert!(!d.incomplete_tail);
    }
}
