// e200 fork only. Not an upstream QEMU file.

//! Logic edge streams built from OBSERVE events.
//!
//! A [`Signal`] is one channel as an initial level plus the simulation
//! times at which it changed. Protocol decoders, triggers and
//! measurements work on these, never on resampled data, so an edge keeps
//! its exact virtual timestamp.

use crate::CaptureEvent;

/// Logic level of a board value, or `None` for a value that is not a
/// logic level (`float`, `z`, `x`, an analog-only reading).
pub fn logic_level(value: &str) -> Option<bool> {
    match value {
        "high" | "1" | "on" => Some(true),
        "low" | "0" | "off" => Some(false),
        _ => None,
    }
}

/// One logic channel: its level before the first edge and every change.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Signal {
    /// Level before the first edge. `None` when nothing was seen.
    pub initial: Option<bool>,
    /// Time of the first observation that set `initial`, if any.
    pub initial_t: Option<i64>,
    /// Strictly alternating level changes, in non-decreasing time.
    pub edges: Vec<Edge>,
    /// Events whose value was not a logic level (left out of `edges`).
    pub non_logic: u64,
}

/// One level change of a [`Signal`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edge {
    pub t: i64,
    /// Level after the change.
    pub level: bool,
}

/// A pulse removed by [`Signal::deglitch`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Glitch {
    pub start_ns: i64,
    pub end_ns: i64,
    /// Level of the short pulse.
    pub level: bool,
}

impl Signal {
    /// Build a signal from an explicit level history.
    pub fn from_levels(initial: bool, edges: &[(i64, bool)]) -> Self {
        let mut s = Signal {
            initial: Some(initial),
            initial_t: None,
            edges: Vec::with_capacity(edges.len()),
            non_logic: 0,
        };
        for (t, level) in edges {
            s.push(*t, *level);
        }
        s
    }

    /// Edge stream of one channel. Repeated levels are not edges.
    pub fn from_events(events: &[CaptureEvent], channel: &str) -> Self {
        let mut s = Signal::default();
        for ev in events.iter().filter(|e| e.channel() == channel) {
            match logic_level(&ev.observe.value) {
                Some(level) => {
                    if s.initial.is_none() {
                        s.initial = Some(level);
                        s.initial_t = Some(ev.observe.t);
                    } else {
                        s.push(ev.observe.t, level);
                    }
                }
                None => s.non_logic += 1,
            }
        }
        s
    }

    /// Append a level; nothing is recorded when the level is unchanged.
    pub fn push(&mut self, t: i64, level: bool) {
        if self.initial.is_none() {
            self.initial = Some(level);
            self.initial_t = Some(t);
            return;
        }
        if self.last_level() != Some(level) {
            self.edges.push(Edge { t, level });
        }
    }

    /// Level after the last edge.
    pub fn last_level(&self) -> Option<bool> {
        self.edges.last().map(|e| e.level).or(self.initial)
    }

    /// Level at time `t`. An edge at exactly `t` has already happened.
    pub fn level_at(&self, t: i64) -> Option<bool> {
        let n = self.edges.partition_point(|e| e.t <= t);
        if n == 0 {
            self.initial
        } else {
            Some(self.edges[n - 1].level)
        }
    }

    /// Index of the first edge strictly after `t`.
    pub fn next_edge_after(&self, t: i64) -> Option<&Edge> {
        let n = self.edges.partition_point(|e| e.t <= t);
        self.edges.get(n)
    }

    /// Remove pulses shorter than `min_width_ns` and report them.
    ///
    /// A pulse is the time between an edge and the next one. Removing a
    /// short pulse removes both of its edges, so the level outside the
    /// pulse is kept. The final level is never treated as a pulse.
    pub fn deglitch(&self, min_width_ns: i64) -> (Signal, Vec<Glitch>) {
        let mut out = Signal {
            initial: self.initial,
            initial_t: self.initial_t,
            edges: Vec::with_capacity(self.edges.len()),
            non_logic: self.non_logic,
        };
        let mut glitches = Vec::new();
        if min_width_ns <= 0 {
            out.edges.clone_from(&self.edges);
            return (out, glitches);
        }
        let mut i = 0;
        while i < self.edges.len() {
            let e = self.edges[i];
            if let Some(next) = self.edges.get(i + 1) {
                if next.t - e.t < min_width_ns {
                    glitches.push(Glitch {
                        start_ns: e.t,
                        end_ns: next.t,
                        level: e.level,
                    });
                    i += 2;
                    continue;
                }
            }
            if out.last_level() != Some(e.level) {
                out.edges.push(e);
            }
            i += 1;
        }
        (out, glitches)
    }

    /// Times of rising edges.
    pub fn rising(&self) -> impl Iterator<Item = i64> + '_ {
        self.edges.iter().filter(|e| e.level).map(|e| e.t)
    }

    /// Times of falling edges.
    pub fn falling(&self) -> impl Iterator<Item = i64> + '_ {
        self.edges.iter().filter(|e| !e.level).map(|e| e.t)
    }
}

/// One edge of a merged multi-channel stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MergedEdge {
    pub t: i64,
    /// Index of the signal in the slice given to [`merge_edges`].
    pub channel: usize,
    pub level: bool,
}

/// Merge several signals into one time-ordered edge list. Edges at the
/// same time keep the order of the input slice; decoders treat such
/// coincidences explicitly rather than relying on this order.
pub fn merge_edges(signals: &[&Signal]) -> Vec<MergedEdge> {
    let mut all: Vec<MergedEdge> = signals
        .iter()
        .enumerate()
        .flat_map(|(ch, s)| {
            s.edges.iter().map(move |e| MergedEdge {
                t: e.t,
                channel: ch,
                level: e.level,
            })
        })
        .collect();
    all.sort_by_key(|e| (e.t, e.channel));
    all
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use qsi_protocol::Observe;

    pub(crate) fn obs(t: i64, pin: &str, value: &str) -> CaptureEvent {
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
    fn from_events_skips_repeats_and_counts_non_logic() {
        let ev = vec![
            obs(0, "A", "low"),
            obs(10, "A", "low"),
            obs(20, "A", "high"),
            obs(25, "A", "float"),
            obs(30, "A", "low"),
            obs(30, "B", "high"),
        ];
        let s = Signal::from_events(&ev, "A");
        assert_eq!(s.initial, Some(false));
        assert_eq!(
            s.edges,
            vec![
                Edge { t: 20, level: true },
                Edge {
                    t: 30,
                    level: false
                }
            ]
        );
        assert_eq!(s.non_logic, 1);
        assert_eq!(s.level_at(19), Some(false));
        assert_eq!(s.level_at(20), Some(true));
        assert_eq!(s.next_edge_after(20).map(|e| e.t), Some(30));
    }

    #[test]
    fn deglitch_removes_short_pulse() {
        let s = Signal::from_levels(false, &[(100, true), (105, false), (200, true)]);
        let (clean, g) = s.deglitch(10);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].start_ns, 100);
        assert_eq!(clean.edges.len(), 1);
        assert_eq!(clean.edges[0].t, 200);
    }

    #[test]
    fn merge_orders_by_time() {
        let a = Signal::from_levels(false, &[(10, true), (30, false)]);
        let b = Signal::from_levels(true, &[(20, false)]);
        let m = merge_edges(&[&a, &b]);
        let times: Vec<i64> = m.iter().map(|e| e.t).collect();
        assert_eq!(times, vec![10, 20, 30]);
        assert_eq!(m[1].channel, 1);
    }
}
