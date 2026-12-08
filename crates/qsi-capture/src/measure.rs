// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

//! Timing measurements from simulation timestamps.
//!
//! Frequency, period, duty, pulse width, phase, edge-to-edge delay,
//! response latency (including ADC-input-to-output), min/max/mean/stddev,
//! jitter, transaction duration, bus utilization and error counts.
//! Edges in the SIL are instantaneous level changes of a modelled net, so
//! electrical rise and fall times are not reported: they are not
//! modelled and any number would be invented.

use crate::i2c::I2cDecode;
use crate::signal::{logic_level, Signal};
use crate::spi::SpiDecode;
use crate::uart::UartDecode;
use crate::CaptureEvent;
use serde::Serialize;

#[derive(Clone, Debug, Default)]
pub struct Measurement {
    pub rising: u64,
    pub falling: u64,
    pub periods_ns: Vec<i64>,
    pub high_ns: Vec<i64>,
    pub low_ns: Vec<i64>,
}

impl Measurement {
    pub fn mean_period_ns(&self) -> Option<f64> {
        mean(&self.periods_ns)
    }

    pub fn mean_duty(&self) -> Option<f64> {
        if self.periods_ns.is_empty() || self.high_ns.is_empty() {
            return None;
        }
        let n = self.periods_ns.len().min(self.high_ns.len());
        let duties: Vec<f64> = self.periods_ns[..n]
            .iter()
            .zip(self.high_ns[..n].iter())
            .filter(|(p, _)| **p > 0)
            .map(|(p, h)| *h as f64 / *p as f64)
            .collect();
        if duties.is_empty() {
            None
        } else {
            Some(duties.iter().sum::<f64>() / duties.len() as f64)
        }
    }

    pub fn frequency_hz(&self) -> Option<f64> {
        self.mean_period_ns().filter(|p| *p > 0.0).map(|p| 1e9 / p)
    }

    pub fn period_jitter_ns(&self) -> Option<f64> {
        let mean = self.mean_period_ns()?;
        if self.periods_ns.len() < 2 {
            return Some(0.0);
        }
        let var = self
            .periods_ns
            .iter()
            .map(|p| {
                let d = *p as f64 - mean;
                d * d
            })
            .sum::<f64>()
            / (self.periods_ns.len() as f64);
        Some(var.sqrt())
    }
}

fn mean(vals: &[i64]) -> Option<f64> {
    if vals.is_empty() {
        None
    } else {
        Some(vals.iter().map(|v| *v as f64).sum::<f64>() / vals.len() as f64)
    }
}

fn is_high(value: &str) -> Option<bool> {
    logic_level(value)
}

/// Summary statistics. `stddev` is the population standard deviation.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Stats {
    pub count: usize,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    pub stddev: f64,
}

impl Stats {
    pub fn of_f64(vals: &[f64]) -> Option<Stats> {
        if vals.is_empty() {
            return None;
        }
        let n = vals.len() as f64;
        let mean = vals.iter().sum::<f64>() / n;
        let var = vals.iter().map(|v| (v - mean) * (v - mean)).sum::<f64>() / n;
        Some(Stats {
            count: vals.len(),
            min: vals.iter().copied().fold(f64::INFINITY, f64::min),
            max: vals.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            mean,
            stddev: var.sqrt(),
        })
    }

    pub fn of_ns(vals: &[i64]) -> Option<Stats> {
        let v: Vec<f64> = vals.iter().map(|x| *x as f64).collect();
        Self::of_f64(&v)
    }
}

impl Measurement {
    pub fn period_stats(&self) -> Option<Stats> {
        Stats::of_ns(&self.periods_ns)
    }

    /// High pulse widths.
    pub fn high_stats(&self) -> Option<Stats> {
        Stats::of_ns(&self.high_ns)
    }

    /// Low pulse widths.
    pub fn low_stats(&self) -> Option<Stats> {
        Stats::of_ns(&self.low_ns)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgeKind {
    Rising,
    Falling,
    Any,
}

impl EdgeKind {
    fn matches(self, level: bool) -> bool {
        match self {
            EdgeKind::Rising => level,
            EdgeKind::Falling => !level,
            EdgeKind::Any => true,
        }
    }
}

fn edge_times(s: &Signal, kind: EdgeKind) -> Vec<i64> {
    s.edges
        .iter()
        .filter(|e| kind.matches(e.level))
        .map(|e| e.t)
        .collect()
}

/// Delay from each `kind_a` edge of `a` to the first `kind_b` edge of `b`
/// at or after it. Edges of `a` with no later edge of `b` are skipped.
pub fn edge_delays(a: &Signal, kind_a: EdgeKind, b: &Signal, kind_b: EdgeKind) -> Vec<i64> {
    let tb = edge_times(b, kind_b);
    edge_times(a, kind_a)
        .into_iter()
        .filter_map(|ta| {
            let i = tb.partition_point(|t| *t < ta);
            tb.get(i).map(|t| t - ta)
        })
        .collect()
}

/// Phase of `b` relative to `a` in degrees (0 to 360), per period of `a`:
/// the delay from each rising edge of `a` to the next rising edge of `b`,
/// divided by that period of `a`.
pub fn phase_deg(a: &Signal, b: &Signal) -> Option<Stats> {
    let ra = edge_times(a, EdgeKind::Rising);
    let rb = edge_times(b, EdgeKind::Rising);
    let phases: Vec<f64> = ra
        .windows(2)
        .filter_map(|w| {
            let period = w[1] - w[0];
            let i = rb.partition_point(|t| *t < w[0]);
            let tb = *rb.get(i)?;
            (tb < w[1] && period > 0).then(|| (tb - w[0]) as f64 * 360.0 / period as f64)
        })
        .collect();
    Stats::of_f64(&phases)
}

/// An occurrence in a capture, for latency measurement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Condition {
    Edge {
        channel: String,
        kind: EdgeKind,
    },
    /// Voltage crosses upward through `uv` (from at or below to above).
    Above {
        channel: String,
        uv: i64,
    },
    /// Voltage crosses downward through `uv`.
    Below {
        channel: String,
        uv: i64,
    },
}

impl Condition {
    /// Times at which the condition occurs.
    pub fn times(&self, events: &[CaptureEvent]) -> Vec<i64> {
        match self {
            Condition::Edge { channel, kind } => {
                edge_times(&Signal::from_events(events, channel), *kind)
            }
            Condition::Above { channel, uv } | Condition::Below { channel, uv } => {
                let up = matches!(self, Condition::Above { .. });
                let mut prev: Option<i64> = None;
                let mut out = Vec::new();
                for ev in events.iter().filter(|e| e.channel() == channel) {
                    let Some(v) = ev.observe.uv.map(|u| u.get()) else {
                        continue;
                    };
                    if let Some(p) = prev {
                        let crossed = if up {
                            p <= *uv && v > *uv
                        } else {
                            p >= *uv && v < *uv
                        };
                        if crossed {
                            out.push(ev.observe.t);
                        }
                    }
                    prev = Some(v);
                }
                out
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Latency {
    pub latencies_ns: Vec<i64>,
    pub stats: Option<Stats>,
    /// Stimuli with no response before the next stimulus or the timeout.
    pub missing: u64,
}

/// Response latency: for each stimulus, the time to the first response
/// at or after it, before the next stimulus and within `timeout_ns`.
/// Covers ADC-to-output latency with an `Above`/`Below` stimulus.
pub fn response_latency(
    events: &[CaptureEvent],
    stimulus: &Condition,
    response: &Condition,
    timeout_ns: i64,
) -> Latency {
    let st = stimulus.times(events);
    let rs = response.times(events);
    let mut lat = Vec::new();
    let mut missing = 0;
    for (i, ts) in st.iter().enumerate() {
        let next = st.get(i + 1).copied().unwrap_or(i64::MAX);
        let j = rs.partition_point(|t| t < ts);
        match rs.get(j) {
            Some(tr) if *tr < next && tr - ts <= timeout_ns => lat.push(tr - ts),
            _ => missing += 1,
        }
    }
    Latency {
        stats: Stats::of_ns(&lat),
        latencies_ns: lat,
        missing,
    }
}

/// Transaction timing and errors of a decoded bus.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BusStats {
    pub transactions: usize,
    pub duration: Option<Stats>,
    /// Busy time over the window, 0.0 to 1.0. Overlaps count once.
    pub utilization: Option<f64>,
    pub errors: u64,
}

/// Statistics over transaction spans. `window` defaults to the first
/// start to the last end.
pub fn bus_stats(spans: &[(i64, i64)], errors: u64, window: Option<(i64, i64)>) -> BusStats {
    let durations: Vec<i64> = spans.iter().map(|(a, b)| b - a).collect();
    let (w0, w1) = window.unwrap_or_else(|| {
        (
            spans.iter().map(|s| s.0).min().unwrap_or(0),
            spans.iter().map(|s| s.1).max().unwrap_or(0),
        )
    });
    let mut sorted: Vec<(i64, i64)> = spans
        .iter()
        .map(|(a, b)| ((*a).max(w0), (*b).min(w1)))
        .filter(|(a, b)| b > a)
        .collect();
    sorted.sort_unstable();
    let mut busy = 0i64;
    let mut cur: Option<(i64, i64)> = None;
    for (a, b) in sorted {
        cur = match cur {
            Some((ca, cb)) if a <= cb => Some((ca, cb.max(b))),
            Some((ca, cb)) => {
                busy += cb - ca;
                Some((a, b))
            }
            None => Some((a, b)),
        };
    }
    if let Some((ca, cb)) = cur {
        busy += cb - ca;
    }
    BusStats {
        transactions: spans.len(),
        duration: Stats::of_ns(&durations),
        utilization: (w1 > w0).then(|| busy as f64 / (w1 - w0) as f64),
        errors,
    }
}

pub fn i2c_bus_stats(d: &I2cDecode, window: Option<(i64, i64)>) -> BusStats {
    let spans: Vec<(i64, i64)> = d
        .transactions
        .iter()
        .map(|t| (t.start_ns, t.end_ns))
        .collect();
    bus_stats(&spans, d.error_count(), window)
}

pub fn spi_bus_stats(d: &SpiDecode, window: Option<(i64, i64)>) -> BusStats {
    let spans: Vec<(i64, i64)> = d
        .transactions
        .iter()
        .map(|t| (t.start_ns, t.end_ns))
        .collect();
    bus_stats(&spans, d.error_count(), window)
}

/// UART: one transaction per frame (or break).
pub fn uart_bus_stats(d: &UartDecode, window: Option<(i64, i64)>) -> BusStats {
    let spans: Vec<(i64, i64)> = d.events.iter().map(|e| (e.start_ns, e.end_ns)).collect();
    bus_stats(&spans, d.error_count(), window)
}

/// Timing from simulation timestamps of one channel.
pub fn measure_channel(events: &[CaptureEvent], pin: &str) -> Measurement {
    let mut m = Measurement::default();
    let mut last_level: Option<bool> = None;
    let mut last_t: Option<i64> = None;
    let mut last_rise: Option<i64> = None;
    let mut high_start: Option<i64> = None;
    let mut low_start: Option<i64> = None;

    for ev in events.iter().filter(|e| e.channel() == pin) {
        let Some(level) = is_high(&ev.observe.value) else {
            continue;
        };
        let t = ev.observe.t;
        if let (Some(prev), Some(pt)) = (last_level, last_t) {
            if level && !prev {
                m.rising += 1;
                if let Some(lr) = last_rise {
                    m.periods_ns.push(t - lr);
                }
                last_rise = Some(t);
                high_start = Some(t);
                if let Some(ls) = low_start {
                    m.low_ns.push(t - ls);
                }
            } else if !level && prev {
                m.falling += 1;
                low_start = Some(t);
                if let Some(hs) = high_start {
                    m.high_ns.push(t - hs);
                }
            } else if level == prev {
                // Same level: ignore duplicate samples.
                let _ = pt;
            }
        }
        last_level = Some(level);
        last_t = Some(t);
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use qsi_protocol::Observe;

    fn obs(t: i64, pin: &str, value: &str) -> CaptureEvent {
        CaptureEvent::from_observe(Observe {
            seq: 0,
            t,
            id: format!("net:{pin}"),
            value: value.into(),
            net: Some(pin.into()),
            pad: Some(pin.into()),
            uv: None,
            direction: None,
            function: None,
            cause: None,
            contention: false,
            fault: None,
            adc: vec![],
        })
    }

    #[test]
    fn pwm_25_percent() {
        // 1 kHz, 25% duty: high 250 us, low 750 us.
        let mut events = Vec::new();
        for i in 0..4 {
            let base = i * 1_000_000;
            events.push(obs(base, "PA0", "high"));
            events.push(obs(base + 250_000, "PA0", "low"));
        }
        let m = measure_channel(&events, "PA0");
        // The opening high is a level, not a rising edge from low.
        assert_eq!(m.rising, 3);
        assert_eq!(m.falling, 4);
        assert!((m.mean_duty().unwrap() - 0.25).abs() < 1e-9);
        assert!((m.frequency_hz().unwrap() - 1000.0).abs() < 1e-6);
        let hs = m.high_stats().unwrap();
        assert_eq!((hs.min, hs.max, hs.stddev), (250_000.0, 250_000.0, 0.0));
    }

    #[test]
    fn stats_values() {
        let s = Stats::of_ns(&[2, 4, 4, 4, 5, 5, 7, 9]).unwrap();
        assert_eq!(s.count, 8);
        assert_eq!((s.min, s.max, s.mean, s.stddev), (2.0, 9.0, 5.0, 2.0));
        assert!(Stats::of_ns(&[]).is_none());
    }

    #[test]
    fn phase_and_delay() {
        let a = Signal::from_levels(
            false,
            &[
                (0, true),
                (50, false),
                (100, true),
                (150, false),
                (200, true),
            ],
        );
        // b lags a by 25 ns: 90 degrees.
        let b = Signal::from_levels(false, &[(25, true), (75, false), (125, true), (175, false)]);
        let p = phase_deg(&a, &b).unwrap();
        assert_eq!(p.count, 2);
        assert!((p.mean - 90.0).abs() < 1e-9);
        assert_eq!(
            edge_delays(&a, EdgeKind::Rising, &b, EdgeKind::Falling),
            vec![75, 75]
        );
        assert_eq!(
            edge_delays(&a, EdgeKind::Any, &b, EdgeKind::Any),
            vec![25, 25, 25, 25]
        );
    }

    #[test]
    fn adc_to_output_latency_with_missing_response() {
        let mut ev = vec![obs(0, "OUT", "low")];
        for (t, uv) in [
            (0, 0),
            (1_000, 2_000_000),
            (3_000, 0),
            (5_000, 2_000_000),
            (9_000, 0),
        ] {
            let mut e = obs(t, "AN6", "analog");
            e.observe.uv = Some(qsi_protocol::Microvolts(uv));
            ev.push(e);
        }
        ev.push(obs(1_400, "OUT", "high"));
        ev.push(obs(3_200, "OUT", "low"));
        // No response to the second crossing at 5_000.
        ev.sort_by_key(|e| e.observe.t);
        let l = response_latency(
            &ev,
            &Condition::Above {
                channel: "AN6".into(),
                uv: 1_000_000,
            },
            &Condition::Edge {
                channel: "OUT".into(),
                kind: EdgeKind::Rising,
            },
            1_000,
        );
        assert_eq!(l.latencies_ns, vec![400]);
        assert_eq!(l.missing, 1);
        let below = Condition::Below {
            channel: "AN6".into(),
            uv: 1_000_000,
        };
        assert_eq!(below.times(&ev), vec![3_000, 9_000]);
    }

    #[test]
    fn utilization_merges_overlaps() {
        let b = bus_stats(&[(0, 10), (5, 20), (50, 60)], 2, Some((0, 100)));
        assert_eq!(b.transactions, 3);
        assert!((b.utilization.unwrap() - 0.30).abs() < 1e-12);
        assert_eq!(b.errors, 2);
        assert_eq!(b.duration.unwrap().max, 15.0);
    }

    #[test]
    fn bus_stats_from_decoders() {
        use crate::uart::{decode_uart, uart_synth, UartConfig};
        let cfg = UartConfig::default();
        let d = decode_uart(
            &uart_synth(&cfg, &[(1, false, false), (2, false, true)]),
            &cfg,
        )
        .unwrap();
        let b = uart_bus_stats(&d, None);
        assert_eq!(b.transactions, 2);
        assert_eq!(b.errors, 1);
        // Back-to-back frames: the bus is busy almost the whole window.
        assert!(b.utilization.unwrap() > 0.9);
        let frame_ns = 10.0 * 1e9 / 115_200.0;
        assert!((b.duration.unwrap().mean - frame_ns).abs() < 2.0);
    }
}
