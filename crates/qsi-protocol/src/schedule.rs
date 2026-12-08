// e200 fork only. Not an upstream QEMU file.

//! Stimuli placed in virtual time, relative to a base the session picks.
//!
//! A [`Schedule`] holds `DRIVE`, `FAULT` and `WAVE` requests at offsets in
//! nanoseconds. It does no I/O and reads no clock: the same schedule, base
//! time and first seq always give the same lines, which is what makes a
//! lockstep run repeatable. The bridge applies requests "in the order of
//! their `t`, and those for the same time in the order of their `seq`"
//! (`docs/system/ppc/e200-sil.rst`, Ordering; `sil_defer()`,
//! `hw/misc/e200_sil.c:486-514` at 76697269af), so steps keep the order
//! they were added in among equal offsets.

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
    /// The wire line of this step with sequence number `seq` and request
    /// time `t` (`None`: now).
    pub fn line(&self, seq: i64, t: Option<i64>) -> Result<String, ProtocolError> {
        match &self.action {
            Action::Drive(drive) => drive.line(seq, &self.id, t),
            Action::Fault { kind, mv } => kind.line(seq, &self.id, *mv, t),
            Action::Wave(wave) => wave.line(seq, &self.id, t),
        }
    }

    /// True for a request that waits in the bridge's deferred queue when
    /// its time is still to come. `WAVE` does not: the bridge keeps one
    /// wave per net (`sil_op_wave()`, `e200_sil.c:1311-1422`).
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
    /// let lines = s.lines(1_000, 7).unwrap();
    /// assert!(lines[0].contains(r#""seq":7"#) && lines[0].contains(r#""t":1100"#));
    /// assert!(lines[1].contains(r#""seq":8"#) && lines[1].contains(r#""t":1500"#));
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

    /// Entries this schedule needs in the bridge's deferred queue at most:
    /// every `DRIVE` and `FAULT` after offset 0.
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

    /// Every line, with `t = base_ns + offset` and seqs from `first_seq`.
    /// This is exactly what a lockstep session sends at a SYNC at
    /// `base_ns`.
    pub fn lines(&self, base_ns: i64, first_seq: i64) -> Result<Vec<String>, ProtocolError> {
        self.steps
            .iter()
            .enumerate()
            .map(|(i, step)| {
                let seq = first_seq
                    .checked_add(i as i64)
                    .ok_or_else(|| ProtocolError::Invalid("seq out of range".into()))?;
                step.line(seq, Some(Self::time_of(step, base_ns)?))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::request::WaveShape;
    use crate::Frame;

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
    fn same_schedule_same_lines() {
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
        let a = build().lines(5_000_000, 3).unwrap();
        let b = build().lines(5_000_000, 3).unwrap();
        assert_eq!(a, b);
        let frames: Vec<Frame> = a.iter().map(|l| Frame::parse(l).unwrap()).collect();
        assert_eq!(
            frames
                .iter()
                .map(|f| (f.seq, f.i64("t"), f.kind.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (3, Some(5_000_000), "DRIVE"),
                (4, Some(5_000_250), "DRIVE"),
                (5, Some(5_001_000), "WAVE"),
            ]
        );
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
        assert!(s.lines(i64::MAX, 0).is_err());
        assert!(s.lines(0, i64::MAX).is_ok());
        s.extend_to(99).unwrap();
        assert_eq!(s.end_ns(), 99);
        assert!(!s.is_empty());
    }
}
