// SPDX-License-Identifier: GPL-2.0-or-later

//! Stimuli placed in virtual time, relative to a base the session picks.
//!
//! A [`Schedule`] holds drives, faults and waves at offsets in
//! nanoseconds. It does no I/O and reads no clock: the same schedule and
//! base time always give the same requests, which is what makes a lockstep
//! run repeatable. Steps keep the order they were added in among equal
//! offsets, and the simulator applies requests for one time in the order
//! it received them.

use crate::frame::ProtocolError;
use crate::request::{Drive, FaultKind, Wave};

/// One request of a schedule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Drive(Drive),
    Fault { kind: FaultKind, mv: Option<i64> },
    Wave(Wave),
}

/// An action on one protocol `id` at `offset_ns` from the schedule's base.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub offset_ns: i64,
    pub id: String,
    pub action: Action,
}

impl Step {
    /// True for a request that waits for its time on its own. A wave is
    /// one request with many points.
    pub fn uses_deferred_queue(&self) -> bool {
        !matches!(self.action, Action::Wave(_))
    }
}

/// Timed requests, ordered by offset and, for equal offsets, by insertion.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Schedule {
    steps: Vec<Step>,
    end_ns: i64,
}

impl Schedule {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a step. Offsets are not negative; a `WAVE` is validated and
    /// extends the end of the schedule to the end of the wave.
    ///
    /// ```
    /// use qsi_protocol::{Action, Drive, Schedule};
    /// let mut s = Schedule::new();
    /// s.push(500, "net:A", Action::Drive(Drive::Strong(0))).unwrap();
    /// s.push(100, "net:A", Action::Drive(Drive::Strong(1))).unwrap();
    /// let first = &s.steps()[0];
    /// assert_eq!(Schedule::time_of(first, 1_000).unwrap(), 1_100);
    /// assert_eq!(s.end_ns(), 500);
    /// ```
    pub fn push(
        &mut self,
        offset_ns: i64,
        id: impl Into<String>,
        action: Action,
    ) -> Result<(), ProtocolError> {
        if offset_ns < 0 {
            return Err(ProtocolError::Invalid(format!(
                "a schedule offset is not negative, not {offset_ns}"
            )));
        }
        let mut end = offset_ns;
        if let Action::Wave(wave) = &action {
            wave.validate()?;
            end = wave
                .end_ns()
                .and_then(|d| offset_ns.checked_add(d))
                .ok_or_else(|| ProtocolError::Invalid("the wave ends out of range".into()))?;
        }
        let at = self.steps.partition_point(|s| s.offset_ns <= offset_ns);
        self.steps.insert(
            at,
            Step {
                offset_ns,
                id: id.into(),
                action,
            },
        );
        self.end_ns = self.end_ns.max(end);
        Ok(())
    }

    /// The schedule lasts at least until `end_ns` (for example a pulse
    /// train's last period, or a quiet time after a fault is released).
    pub fn extend_to(&mut self, end_ns: i64) -> Result<(), ProtocolError> {
        if end_ns < 0 {
            return Err(ProtocolError::Invalid(format!(
                "a schedule end is not negative, not {end_ns}"
            )));
        }
        self.end_ns = self.end_ns.max(end_ns);
        Ok(())
    }

    pub fn steps(&self) -> &[Step] {
        &self.steps
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// Offset at which every step has happened and every wave ended.
    pub fn end_ns(&self) -> i64 {
        self.end_ns
    }

    /// Requests of this schedule that wait for their time: every drive and
    /// fault after offset 0.
    pub fn deferred_len(&self) -> usize {
        self.steps
            .iter()
            .filter(|s| s.offset_ns > 0 && s.uses_deferred_queue())
            .count()
    }

    /// Absolute request time of a step for a base time.
    pub fn time_of(step: &Step, base_ns: i64) -> Result<i64, ProtocolError> {
        base_ns
            .checked_add(step.offset_ns)
            .ok_or_else(|| ProtocolError::Invalid("request time out of range".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::request::WaveShape;

    fn drive(v: u8) -> Action {
        Action::Drive(Drive::Strong(v))
    }

    #[test]
    fn equal_offsets_keep_insertion_order() {
        let mut s = Schedule::new();
        s.push(10, "net:A", drive(1)).unwrap();
        s.push(0, "net:B", drive(1)).unwrap();
        s.push(10, "net:B", drive(0)).unwrap();
        s.push(
            10,
            "net:A",
            Action::Fault {
                kind: FaultKind::ShortGnd,
                mv: None,
            },
        )
        .unwrap();
        let order: Vec<(i64, &str)> = s
            .steps()
            .iter()
            .map(|st| (st.offset_ns, st.id.as_str()))
            .collect();
        assert_eq!(
            order,
            vec![(0, "net:B"), (10, "net:A"), (10, "net:B"), (10, "net:A")]
        );
        assert_eq!(s.deferred_len(), 3);
    }

    #[test]
    fn same_schedule_same_times() {
        let build = || {
            let mut s = Schedule::new();
            s.push(0, "J1-2", drive(1)).unwrap();
            s.push(250, "J1-2", drive(0)).unwrap();
            s.push(
                1_000,
                "net:ADC",
                Action::Wave(Wave {
                    shape: WaveShape::Ramp {
                        from_uv: 0,
                        to_uv: 3_300_000,
                        duration_ns: 1_000,
                        step_ns: 100,
                    },
                    release: true,
                }),
            )
            .unwrap();
            s
        };
        assert_eq!(build(), build());
        let times: Vec<i64> = build()
            .steps()
            .iter()
            .map(|s| Schedule::time_of(s, 5_000_000).unwrap())
            .collect();
        assert_eq!(times, vec![5_000_000, 5_000_250, 5_001_000]);
        // The ramp plays 11 samples and ends one step later.
        assert_eq!(build().end_ns(), 1_000 + 1_100);
        assert_eq!(build().deferred_len(), 1);
    }

    #[test]
    fn rejects_bad_offsets_waves_and_overflow() {
        let mut s = Schedule::new();
        assert!(s.push(-1, "net:A", drive(1)).is_err());
        assert!(s.extend_to(-1).is_err());
        let bad = Wave {
            shape: WaveShape::Square {
                period_ns: 10,
                high_ns: 20,
                count: 1,
            },
            release: false,
        };
        assert!(s.push(0, "net:A", Action::Wave(bad)).is_err());
        s.push(10, "net:A", drive(1)).unwrap();
        assert!(Schedule::time_of(&s.steps()[0], i64::MAX).is_err());
        s.extend_to(99).unwrap();
        assert_eq!(s.end_ns(), 99);
        assert!(!s.is_empty());
    }
}
