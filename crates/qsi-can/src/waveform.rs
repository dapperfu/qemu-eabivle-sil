// e200 fork only. Not an upstream QEMU file.

//! A digital level over virtual time, kept as its edges.

use std::collections::VecDeque;

/// A level change at virtual time `t` (ns). `level` is true when recessive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edge {
    pub t: i64,
    pub level: bool,
}

#[derive(Clone, Debug)]
pub struct Waveform {
    /// Level before the first kept edge.
    initial: bool,
    edges: VecDeque<Edge>,
}

impl Waveform {
    pub fn new(initial: bool) -> Self {
        Self {
            initial,
            edges: VecDeque::new(),
        }
    }

    pub fn last_level(&self) -> bool {
        self.edges.back().map_or(self.initial, |e| e.level)
    }

    /// Record a level at `t`. Returns false, and records nothing, when the
    /// level is unchanged or `t` is before the newest edge.
    pub fn push(&mut self, t: i64, level: bool) -> bool {
        if level == self.last_level() || self.edges.back().is_some_and(|e| t < e.t) {
            return false;
        }
        self.edges.push_back(Edge { t, level });
        true
    }

    /// Level at `t`, an edge at `t` included.
    pub fn level_at(&self, t: i64) -> bool {
        let after = self.edges.partition_point(|e| e.t <= t);
        if after == 0 {
            self.initial
        } else {
            self.edges[after - 1].level
        }
    }

    /// First recessive-to-dominant edge in `(after, until]`.
    pub fn next_falling(&self, after: i64, until: i64) -> Option<i64> {
        let from = self.edges.partition_point(|e| e.t <= after);
        self.edges
            .range(from..)
            .take_while(|e| e.t <= until)
            .find(|e| !e.level)
            .map(|e| e.t)
    }

    /// Last recessive-to-dominant edge in `[from, to]`.
    pub fn last_falling_in(&self, from: i64, to: i64) -> Option<i64> {
        let end = self.edges.partition_point(|e| e.t <= to);
        self.edges
            .range(..end)
            .rev()
            .take_while(|e| e.t >= from)
            .find(|e| !e.level)
            .map(|e| e.t)
    }

    /// Edge times in `(after, until]`.
    pub fn times_in(&self, after: i64, until: i64) -> impl Iterator<Item = i64> + '_ {
        let from = self.edges.partition_point(|e| e.t <= after);
        self.edges
            .range(from..)
            .take_while(move |e| e.t <= until)
            .map(|e| e.t)
    }

    /// Forget edges that no query at or after `t` needs.
    pub fn prune(&mut self, t: i64) {
        while self.edges.len() > 1 && self.edges[1].t <= t {
            if let Some(edge) = self.edges.pop_front() {
                self.initial = edge.level;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_edges_and_pruning() {
        let mut w = Waveform::new(true);
        assert!(w.push(100, false));
        assert!(!w.push(150, false));
        assert!(w.push(200, true));
        assert!(w.push(300, false));
        assert!(w.level_at(99));
        assert!(!w.level_at(100));
        assert!(w.level_at(250));
        assert_eq!(w.next_falling(100, 400), Some(300));
        assert_eq!(w.next_falling(0, 99), None);
        assert_eq!(w.last_falling_in(50, 250), Some(100));
        assert_eq!(w.times_in(100, 300).collect::<Vec<_>>(), vec![200, 300]);
        w.prune(250);
        assert!(w.level_at(250));
        assert!(!w.level_at(300));
    }
}
