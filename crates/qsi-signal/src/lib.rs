// SPDX-License-Identifier: GPL-2.0-or-later
//! Waveform expansion and stimulus scheduling for the e200 SIL harness.
//!
//! e200 fork only. Not an upstream QEMU file. Every stimulus is placed in
//! virtual time as a [`Schedule`] of timed requests; nothing here sleeps
//! or reads a clock.
//!
//! A waveform goes on the wire in one of two equivalent forms. Short ones
//! expand to timed `DRIVE` requests, one per level change or analog
//! sample, which wait in the bridge's deferred queue. That queue holds
//! [`BRIDGE_MAX_DEFERRED`] requests (`E200_SIL_MAX_DEFERRED`,
//! `include/hw/misc/e200_sil.h:32` in QEMU at 76697269af; the bridge
//! answers `queue_full` beyond it, `hw/misc/e200_sil.c:491-494`). Longer
//! ones go as one compact `WAVE`, which QEMU plays from its own virtual
//! timer (`sil_op_wave()` and `sil_wave_timer()`, `e200_sil.c:1218-1422`,
//! added in 76697269af "hw/misc: Add SIL WAVE, pad map and on_disconnect
//! hold"). The expansions here reproduce the bridge's samples and end
//! times exactly, so both forms put the same levels on the net at the
//! same virtual times.

use qsi_protocol::{
    Action, Drive, FaultKind, Microvolts, ProtocolError, Schedule, Wave, WaveShape,
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SignalError {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
}

/// Requests the bridge's deferred queue holds (`E200_SIL_MAX_DEFERRED`).
/// `READY` reports the live value as `max_deferred`; prefer that.
pub const BRIDGE_MAX_DEFERRED: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimedDrive {
    pub t_offset_ns: i64,
    pub drive: Drive,
}

/// Expand a square / PWM into timed drives. `count` is the number of
/// periods; with `release_at_end` the net is let go at the end of the
/// last period, where the bridge's `WAVE` lets go of it.
pub fn expand_square(
    period_ns: i64,
    high_ns: i64,
    count: u64,
    release_at_end: bool,
) -> Result<Vec<TimedDrive>, SignalError> {
    if period_ns <= 0 {
        return Err(SignalError::Invalid("period must be positive".into()));
    }
    if high_ns < 0 || high_ns > period_ns {
        return Err(SignalError::Invalid(
            "high time is outside the period".into(),
        ));
    }
    let end = periods_ns(count, period_ns)?;
    let mut out = Vec::new();
    for i in 0..count {
        let base = i as i64 * period_ns;
        if high_ns == 0 {
            out.push(TimedDrive {
                t_offset_ns: base,
                drive: Drive::Strong(0),
            });
        } else if high_ns == period_ns {
            out.push(TimedDrive {
                t_offset_ns: base,
                drive: Drive::Strong(1),
            });
        } else {
            out.push(TimedDrive {
                t_offset_ns: base,
                drive: Drive::Strong(1),
            });
            out.push(TimedDrive {
                t_offset_ns: base + high_ns,
                drive: Drive::Strong(0),
            });
        }
    }
    if release_at_end {
        out.push(TimedDrive {
            t_offset_ns: end,
            drive: Drive::Release,
        });
    }
    Ok(out)
}

/// One pulse: high at `delay_ns`, low `width_ns` later.
pub fn expand_pulse(width_ns: i64, delay_ns: i64) -> Result<Vec<TimedDrive>, SignalError> {
    expand_pulse_train(&PulseTrain::single(delay_ns, width_ns))
}

/// Pulses on a digital net: `count` pulses of `width_ns`, the first at
/// `delay_ns`, one every `period_ns`. The net is driven low between and
/// after the pulses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PulseTrain {
    pub delay_ns: i64,
    pub width_ns: i64,
    /// Required when `count > 1`; longer than `width_ns`.
    pub period_ns: Option<i64>,
    pub count: u64,
}

impl PulseTrain {
    pub fn single(delay_ns: i64, width_ns: i64) -> Self {
        Self {
            delay_ns,
            width_ns,
            period_ns: None,
            count: 1,
        }
    }

    pub fn validate(&self) -> Result<(), SignalError> {
        if self.width_ns <= 0 {
            return Err(SignalError::Invalid("pulse width must be positive".into()));
        }
        if self.delay_ns < 0 {
            return Err(SignalError::Invalid("delay is negative".into()));
        }
        if self.count == 0 {
            return Err(SignalError::Invalid(
                "pulse count must be at least 1".into(),
            ));
        }
        match self.period_ns {
            None if self.count > 1 => Err(SignalError::Invalid(
                "more than one pulse needs a period".into(),
            )),
            Some(p) if p <= self.width_ns => Err(SignalError::Invalid(
                "the period must be longer than the pulse width, or the pulses merge".into(),
            )),
            _ => {
                self.last_fall_ns()?;
                Ok(())
            }
        }
    }

    fn period(&self) -> i64 {
        self.period_ns.unwrap_or(self.width_ns)
    }

    /// Offset of the last falling edge.
    fn last_fall_ns(&self) -> Result<i64, SignalError> {
        periods_ns(self.count - 1, self.period())?
            .checked_add(self.delay_ns)
            .and_then(|t| t.checked_add(self.width_ns))
            .ok_or_else(|| SignalError::Invalid("the pulses end out of range".into()))
    }
}

pub fn expand_pulse_train(train: &PulseTrain) -> Result<Vec<TimedDrive>, SignalError> {
    train.validate()?;
    let period = train.period();
    let mut out = Vec::new();
    for i in 0..train.count {
        let rise = train.delay_ns + i as i64 * period;
        out.push(TimedDrive {
            t_offset_ns: rise,
            drive: Drive::Strong(1),
        });
        out.push(TimedDrive {
            t_offset_ns: rise + train.width_ns,
            drive: Drive::Strong(0),
        });
    }
    Ok(out)
}

/// A pulse train on `id` as timed `DRIVE`s, or as one `WAVE` square when
/// the drives would not fit in `max_deferred` queue entries.
///
/// ```
/// use qsi_signal::{plan_pulse, PulseTrain};
/// let train = PulseTrain { delay_ns: 1_000, width_ns: 100, period_ns: Some(400), count: 3 };
/// let drives = plan_pulse("J1-2", &train, 4096).unwrap();
/// assert_eq!(drives.steps().len(), 6);
/// assert_eq!(drives.end_ns(), 1_000 + 2 * 400 + 100);
/// let wave = plan_pulse("J1-2", &train, 4).unwrap();
/// assert_eq!(wave.steps().len(), 1);
/// assert_eq!(wave.end_ns(), 1_000 + 3 * 400);
/// ```
pub fn plan_pulse(
    id: &str,
    train: &PulseTrain,
    max_deferred: usize,
) -> Result<Schedule, SignalError> {
    train.validate()?;
    let mut schedule = Schedule::new();
    let edges = (train.count as u128) * 2;
    if edges <= max_deferred as u128 {
        for edge in expand_pulse_train(train)? {
            schedule.push(edge.t_offset_ns, id, Action::Drive(edge.drive))?;
        }
    } else {
        // count > 1 here, so the period is set and longer than the width:
        // the square is high for width_ns of each period and stays low
        // after the last one (sil_wave_timer() stops it without release).
        let wave = Wave {
            shape: WaveShape::Square {
                period_ns: train.period(),
                high_ns: train.width_ns,
                count: train.count,
            },
            release: false,
        };
        schedule.push(train.delay_ns, id, Action::Wave(wave))?;
    }
    Ok(schedule)
}

fn periods_ns(count: u64, period_ns: i64) -> Result<i64, SignalError> {
    i64::try_from(count)
        .ok()
        .and_then(|c| c.checked_mul(period_ns))
        .ok_or_else(|| SignalError::Invalid("the waveform ends out of range".into()))
}

/// Samples of a periodic analog wave at the bridge's times: sample `k` is
/// at `k * step_ns`, with phase `(k * step_ns) % period_ns`, for
/// `k < (period_ns / step_ns) * count` (`sil_wave_timer()`,
/// `e200_sil.c:1287-1305`).
fn analog_samples(
    period_ns: i64,
    step_ns: i64,
    count: u64,
    sample: impl Fn(i64) -> i64,
) -> Result<Vec<TimedDrive>, SignalError> {
    if period_ns <= 0 || step_ns <= 0 {
        return Err(SignalError::Invalid(
            "period and step must be positive".into(),
        ));
    }
    let steps_per = period_ns / step_ns;
    if steps_per <= 0 {
        return Err(SignalError::Invalid(
            "step is longer than the period".into(),
        ));
    }
    let total = periods_ns(count, steps_per)?;
    total
        .checked_mul(step_ns)
        .ok_or_else(|| SignalError::Invalid("the waveform ends out of range".into()))?;
    let mut out = Vec::new();
    for k in 0..total {
        let t = k * step_ns;
        out.push(TimedDrive {
            t_offset_ns: t,
            drive: Drive::Analog(Microvolts(sample(t % period_ns))),
        });
    }
    Ok(out)
}

/// `llrint()` in the default rounding mode: halves go to even.
fn rint(x: f64) -> i64 {
    x.round_ties_even() as i64
}

/// The bridge's `sil_wave_sample_uv()` (`e200_sil.c:1106-1140`).
fn sine_uv(period_ns: i64, offset_uv: i64, amplitude_uv: i64, phase: i64) -> i64 {
    let angle = 2.0 * std::f64::consts::PI * (phase as f64) / (period_ns as f64);
    offset_uv + rint(amplitude_uv as f64 * angle.sin())
}

fn triangle_uv(period_ns: i64, offset_uv: i64, amplitude_uv: i64, phase: i64) -> i64 {
    let half = period_ns / 2;
    let tri = if half == 0 {
        0.0
    } else if phase <= half {
        -1.0 + 2.0 * (phase as f64) / (half as f64)
    } else {
        1.0 - 2.0 * ((phase - half) as f64) / (half as f64)
    };
    offset_uv + rint(amplitude_uv as f64 * tri)
}

fn sawtooth_uv(period_ns: i64, offset_uv: i64, amplitude_uv: i64, phase: i64) -> i64 {
    let saw = if period_ns == 0 {
        0.0
    } else {
        -1.0 + 2.0 * (phase as f64) / (period_ns as f64)
    };
    offset_uv + rint(amplitude_uv as f64 * saw)
}

pub fn expand_sine(
    period_ns: i64,
    step_ns: i64,
    offset_uv: i64,
    amplitude_uv: i64,
    count: u64,
) -> Result<Vec<TimedDrive>, SignalError> {
    analog_samples(period_ns, step_ns, count, |phase| {
        sine_uv(period_ns, offset_uv, amplitude_uv, phase)
    })
}

pub fn expand_triangle(
    period_ns: i64,
    step_ns: i64,
    offset_uv: i64,
    amplitude_uv: i64,
    count: u64,
) -> Result<Vec<TimedDrive>, SignalError> {
    analog_samples(period_ns, step_ns, count, |phase| {
        triangle_uv(period_ns, offset_uv, amplitude_uv, phase)
    })
}

pub fn expand_sawtooth(
    period_ns: i64,
    step_ns: i64,
    offset_uv: i64,
    amplitude_uv: i64,
    count: u64,
) -> Result<Vec<TimedDrive>, SignalError> {
    analog_samples(period_ns, step_ns, count, |phase| {
        sawtooth_uv(period_ns, offset_uv, amplitude_uv, phase)
    })
}

/// Ramp samples at `s * step_ns` for `s` in `0..=duration_ns / step_ns`,
/// valued `from + (to - from) * (s * step_ns) / duration_ns` as the
/// bridge computes them (`e200_sil.c:1131-1136`, 1266-1282).
pub fn expand_ramp(
    from_uv: i64,
    to_uv: i64,
    duration_ns: i64,
    step_ns: i64,
) -> Result<Vec<TimedDrive>, SignalError> {
    if duration_ns <= 0 || step_ns <= 0 {
        return Err(SignalError::Invalid(
            "duration and step must be positive".into(),
        ));
    }
    let steps = duration_ns / step_ns;
    let mut out = Vec::with_capacity(usize::try_from(steps).unwrap_or(0).saturating_add(1));
    for s in 0..=steps {
        let t = s * step_ns;
        let delta = (i128::from(to_uv) - i128::from(from_uv)) * i128::from(t);
        let uv = i128::from(from_uv) + delta / i128::from(duration_ns);
        out.push(TimedDrive {
            t_offset_ns: t,
            drive: Drive::Analog(Microvolts(
                i64::try_from(uv)
                    .map_err(|_| SignalError::Invalid("ramp voltage out of range".into()))?,
            )),
        });
    }
    Ok(out)
}

/// Number of timed drives [`expand_wave`] makes for `wave`, without
/// expanding it.
pub fn expanded_len(wave: &Wave) -> u128 {
    let samples: u128 = match &wave.shape {
        WaveShape::Square {
            count,
            high_ns,
            period_ns,
        } => {
            let per = if *high_ns == 0 || high_ns == period_ns {
                1
            } else {
                2
            };
            u128::from(*count) * per
        }
        WaveShape::Sine {
            period_ns,
            step_ns,
            count,
            ..
        }
        | WaveShape::Triangle {
            period_ns,
            step_ns,
            count,
            ..
        }
        | WaveShape::Sawtooth {
            period_ns,
            step_ns,
            count,
            ..
        } => {
            let steps = u128::try_from(*period_ns / (*step_ns).max(1)).unwrap_or(0);
            steps * u128::from(*count)
        }
        WaveShape::Ramp {
            duration_ns,
            step_ns,
            ..
        } => u128::try_from(*duration_ns / (*step_ns).max(1)).unwrap_or(0) + 1,
    };
    samples + u128::from(wave.release)
}

/// True when the expanded drives would not fit in `max_deferred` entries
/// of the bridge's queue, so the wave goes as a compact `WAVE`.
pub fn prefer_compact(wave: &Wave, max_deferred: usize) -> bool {
    expanded_len(wave) > max_deferred as u128
}

/// Expand a wave into the timed drives that put the same levels on the
/// net as the bridge's `WAVE` would, release included.
pub fn expand_wave(wave: &Wave) -> Result<Vec<TimedDrive>, SignalError> {
    wave.validate()?;
    let mut out = match &wave.shape {
        WaveShape::Square {
            period_ns,
            high_ns,
            count,
        } => expand_square(*period_ns, *high_ns, *count, false)?,
        WaveShape::Sine {
            period_ns,
            step_ns,
            offset_uv,
            amplitude_uv,
            count,
        } => expand_sine(*period_ns, *step_ns, *offset_uv, *amplitude_uv, *count)?,
        WaveShape::Triangle {
            period_ns,
            step_ns,
            offset_uv,
            amplitude_uv,
            count,
        } => expand_triangle(*period_ns, *step_ns, *offset_uv, *amplitude_uv, *count)?,
        WaveShape::Sawtooth {
            period_ns,
            step_ns,
            offset_uv,
            amplitude_uv,
            count,
        } => expand_sawtooth(*period_ns, *step_ns, *offset_uv, *amplitude_uv, *count)?,
        WaveShape::Ramp {
            from_uv,
            to_uv,
            duration_ns,
            step_ns,
        } => expand_ramp(*from_uv, *to_uv, *duration_ns, *step_ns)?,
    };
    if wave.release {
        out.push(TimedDrive {
            t_offset_ns: wave
                .end_ns()
                .ok_or_else(|| SignalError::Invalid("the waveform ends out of range".into()))?,
            drive: Drive::Release,
        });
    }
    Ok(out)
}

/// A wave on `id` starting at `offset_ns`: timed drives when they fit in
/// `max_deferred` queue entries, else one compact `WAVE`. Either way the
/// schedule ends when the bridge would stop the wave.
///
/// ```
/// use qsi_protocol::{Action, Wave, WaveShape};
/// use qsi_signal::plan_wave;
/// let pwm = Wave { shape: WaveShape::Square { period_ns: 1_000, high_ns: 250, count: 5_000 },
///                  release: true };
/// let s = plan_wave("J1-2", 0, &pwm, 4096).unwrap();
/// assert!(matches!(s.steps()[0].action, Action::Wave(_)));
/// assert_eq!(s.end_ns(), 5_000_000);
/// ```
pub fn plan_wave(
    id: &str,
    offset_ns: i64,
    wave: &Wave,
    max_deferred: usize,
) -> Result<Schedule, SignalError> {
    wave.validate()?;
    let mut schedule = Schedule::new();
    if prefer_compact(wave, max_deferred) {
        schedule.push(offset_ns, id, Action::Wave(wave.clone()))?;
        return Ok(schedule);
    }
    for edge in expand_wave(wave)? {
        let t = offset_ns
            .checked_add(edge.t_offset_ns)
            .ok_or_else(|| SignalError::Invalid("the waveform ends out of range".into()))?;
        schedule.push(t, id, Action::Drive(edge.drive))?;
    }
    let end = wave
        .end_ns()
        .and_then(|d| offset_ns.checked_add(d))
        .ok_or_else(|| SignalError::Invalid("the waveform ends out of range".into()))?;
    schedule.extend_to(end)?;
    Ok(schedule)
}

/// A fault on `id` from `at_ns`, released `duration_ns` later when given.
///
/// The release is `FAULT none`, except for `analog_out_of_range`: the
/// bridge applies that one as an analog drive on the net
/// (`sil_do_fault()`, `e200_sil.c:696-705`), which `FAULT none` does not
/// clear, so it is released with `DRIVE release`.
///
/// ```
/// use qsi_protocol::{Action, FaultKind};
/// use qsi_signal::plan_fault;
/// let s = plan_fault("J1-2", FaultKind::ShortGnd, None, 100_000_000, Some(50_000_000)).unwrap();
/// assert_eq!(s.steps().iter().map(|st| st.offset_ns).collect::<Vec<_>>(),
///            vec![100_000_000, 150_000_000]);
/// assert_eq!(s.end_ns(), 150_000_000);
/// ```
/// Seeded uniform noise around `offset_uv`, amplitude `amplitude_uv`, one
/// sample every `step_ns` for `duration_ns`. Reproducible for a given seed
/// (SRS037). Always expands to timed DRIVEs (no compact WAVE for noise).
///
/// ```
/// use qsi_signal::{expand_noise, plan_noise};
/// let edges = expand_noise(1_650_000, 10_000, 100_000, 1_000_000, 1).unwrap();
/// assert_eq!(edges.len(), 10);
/// let a = plan_noise("net:ADC", 0, 1_650_000, 10_000, 100_000, 500_000, 42).unwrap();
/// let b = plan_noise("net:ADC", 0, 1_650_000, 10_000, 100_000, 500_000, 42).unwrap();
/// assert_eq!(a, b);
/// ```
pub fn expand_noise(
    offset_uv: i64,
    amplitude_uv: i64,
    step_ns: i64,
    duration_ns: i64,
    seed: u64,
) -> Result<Vec<TimedDrive>, SignalError> {
    if step_ns <= 0 || duration_ns <= 0 {
        return Err(SignalError::Invalid(
            "step and duration must be positive".into(),
        ));
    }
    if amplitude_uv < 0 {
        return Err(SignalError::Invalid(
            "noise amplitude must not be negative".into(),
        ));
    }
    let samples = duration_ns / step_ns;
    if samples <= 0 {
        return Err(SignalError::Invalid(
            "duration is shorter than the step".into(),
        ));
    }
    let mut state = seed | 1; // never zero
    let mut out = Vec::with_capacity(samples as usize);
    for k in 0..samples {
        // LCG (Numerical Recipes); reproducible across hosts.
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1);
        let unit = (state >> 33) as i64; // 0..2^31
        let span = amplitude_uv.saturating_mul(2).max(1);
        let delta = (unit % (span + 1)) - amplitude_uv;
        out.push(TimedDrive {
            t_offset_ns: k * step_ns,
            drive: Drive::Analog(Microvolts(offset_uv.saturating_add(delta))),
        });
    }
    Ok(out)
}

/// Place seeded noise on `id` starting at `offset_ns`.
pub fn plan_noise(
    id: &str,
    offset_ns: i64,
    offset_uv: i64,
    amplitude_uv: i64,
    step_ns: i64,
    duration_ns: i64,
    seed: u64,
) -> Result<Schedule, SignalError> {
    if offset_ns < 0 {
        return Err(SignalError::Invalid("the start time is negative".into()));
    }
    let mut schedule = Schedule::new();
    for edge in expand_noise(offset_uv, amplitude_uv, step_ns, duration_ns, seed)? {
        let t = offset_ns
            .checked_add(edge.t_offset_ns)
            .ok_or_else(|| SignalError::Invalid("the waveform ends out of range".into()))?;
        schedule.push(t, id, Action::Drive(edge.drive))?;
    }
    let end = offset_ns
        .checked_add(duration_ns)
        .ok_or_else(|| SignalError::Invalid("the waveform ends out of range".into()))?;
    schedule.extend_to(end)?;
    Ok(schedule)
}

pub fn plan_fault(
    id: &str,
    kind: FaultKind,
    mv: Option<i64>,
    at_ns: i64,
    duration_ns: Option<i64>,
) -> Result<Schedule, SignalError> {
    if at_ns < 0 {
        return Err(SignalError::Invalid("the fault time is negative".into()));
    }
    if kind == FaultKind::AnalogOutOfRange && mv.is_none() {
        return Err(SignalError::Invalid(
            "analog_out_of_range needs a voltage in mV".into(),
        ));
    }
    let mut schedule = Schedule::new();
    schedule.push(at_ns, id, Action::Fault { kind, mv })?;
    if let Some(duration) = duration_ns {
        if duration <= 0 {
            return Err(SignalError::Invalid(
                "the fault duration must be positive".into(),
            ));
        }
        if kind == FaultKind::None {
            return Err(SignalError::Invalid(
                "a duration needs a fault to release".into(),
            ));
        }
        let release_at = at_ns
            .checked_add(duration)
            .ok_or_else(|| SignalError::Invalid("the fault ends out of range".into()))?;
        let release = if kind == FaultKind::AnalogOutOfRange {
            Action::Drive(Drive::Release)
        } else {
            Action::Fault {
                kind: FaultKind::None,
                mv: None,
            }
        };
        schedule.push(release_at, id, release)?;
    }
    Ok(schedule)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pwm_edges_release_at_the_end_of_the_last_period() {
        let edges = expand_square(1_000_000, 250_000, 2, true).unwrap();
        assert_eq!(edges.len(), 5);
        assert_eq!(edges[0].drive, Drive::Strong(1));
        assert_eq!(edges[1].t_offset_ns, 250_000);
        assert_eq!(edges[3].t_offset_ns, 1_250_000);
        assert_eq!(edges[4].drive, Drive::Release);
        assert_eq!(edges[4].t_offset_ns, 2_000_000);
    }

    #[test]
    fn expand_wave_release_matches_the_bridge_end() {
        let wave = Wave {
            shape: WaveShape::Square {
                period_ns: 100,
                high_ns: 30,
                count: 3,
            },
            release: true,
        };
        let edges = expand_wave(&wave).unwrap();
        assert_eq!(edges.len() as u128, expanded_len(&wave));
        assert_eq!(edges.last().unwrap().t_offset_ns, 300);
        assert_eq!(Some(300), wave.end_ns());

        let ramp = Wave {
            shape: WaveShape::Ramp {
                from_uv: 0,
                to_uv: 1_000,
                duration_ns: 1_000,
                step_ns: 300,
            },
            release: true,
        };
        let edges = expand_wave(&ramp).unwrap();
        assert_eq!(edges.len() as u128, expanded_len(&ramp));
        let last = edges.last().unwrap();
        assert_eq!((last.t_offset_ns, &last.drive), (1_200, &Drive::Release));
    }

    #[test]
    fn analog_samples_follow_the_bridge_when_step_does_not_divide_period() {
        // period 100, step 30: the bridge samples every 30 ns with phase
        // (k * 30) % 100, 3 samples a period, 6 for two periods.
        let edges = expand_sawtooth(100, 30, 0, 1_000_000, 2).unwrap();
        let times: Vec<i64> = edges.iter().map(|e| e.t_offset_ns).collect();
        assert_eq!(times, vec![0, 30, 60, 90, 120, 150]);
        // Phase of the fifth sample is 120 % 100 = 20: -1 + 2 * 0.2 = -0.6.
        assert_eq!(edges[4].drive, Drive::Analog(Microvolts(-600_000)));
    }

    #[test]
    fn ramp_values_use_the_bridge_formula() {
        // duration 1000, step 300: samples at 0, 300, 600, 900.
        let edges = expand_ramp(0, 1_000_000, 1_000, 300).unwrap();
        let values: Vec<Drive> = edges.iter().map(|e| e.drive.clone()).collect();
        assert_eq!(
            values,
            vec![
                Drive::Analog(Microvolts(0)),
                Drive::Analog(Microvolts(300_000)),
                Drive::Analog(Microvolts(600_000)),
                Drive::Analog(Microvolts(900_000)),
            ]
        );
    }

    #[test]
    fn halves_round_to_even_like_llrint() {
        assert_eq!(rint(2.5), 2);
        assert_eq!(rint(3.5), 4);
        assert_eq!(rint(-2.5), -2);
        // A quarter period of a sine is exactly the amplitude.
        assert_eq!(sine_uv(400, 10, 1_000, 100), 1_010);
        assert_eq!(triangle_uv(400, 0, 1_000, 200), 1_000);
    }

    #[test]
    fn pulse_trains() {
        assert!(PulseTrain::single(0, 0).validate().is_err());
        assert!(PulseTrain::single(-1, 10).validate().is_err());
        let mut t = PulseTrain::single(5, 10);
        t.count = 2;
        assert!(t.validate().is_err(), "count > 1 needs a period");
        t.period_ns = Some(10);
        assert!(t.validate().is_err(), "period must exceed width");
        t.period_ns = Some(i64::MAX);
        assert!(t.validate().is_err(), "end out of range");
        t.period_ns = Some(25);
        let edges = expand_pulse_train(&t).unwrap();
        let times: Vec<i64> = edges.iter().map(|e| e.t_offset_ns).collect();
        assert_eq!(times, vec![5, 15, 30, 40]);
        assert_eq!(expand_pulse(10, 5).unwrap(), edges[..2].to_vec());
    }

    #[test]
    fn compact_wave_when_the_queue_would_overflow() {
        let train = PulseTrain {
            delay_ns: 0,
            width_ns: 1,
            period_ns: Some(2),
            count: 2_048,
        };
        assert_eq!(
            plan_pulse("n", &train, BRIDGE_MAX_DEFERRED)
                .unwrap()
                .steps()
                .len(),
            4_096
        );
        let more = PulseTrain {
            count: 2_049,
            ..train
        };
        let s = plan_pulse("n", &more, BRIDGE_MAX_DEFERRED).unwrap();
        assert_eq!(s.steps().len(), 1);
        assert_eq!(s.deferred_len(), 0);
        match &s.steps()[0].action {
            Action::Wave(w) => assert_eq!(
                w.shape,
                WaveShape::Square {
                    period_ns: 2,
                    high_ns: 1,
                    count: 2_049
                }
            ),
            other => panic!("expected WAVE, got {other:?}"),
        }
    }

    #[test]
    fn planned_wave_drives_and_compact_wave_end_together() {
        let wave = Wave {
            shape: WaveShape::Triangle {
                period_ns: 1_000,
                step_ns: 100,
                offset_uv: 1_000_000,
                amplitude_uv: 500_000,
                count: 3,
            },
            release: true,
        };
        let drives = plan_wave("net:ADC", 7, &wave, BRIDGE_MAX_DEFERRED).unwrap();
        let compact = plan_wave("net:ADC", 7, &wave, 1).unwrap();
        assert_eq!(drives.steps().len(), 31);
        assert_eq!(compact.steps().len(), 1);
        assert_eq!(drives.end_ns(), compact.end_ns());
        assert_eq!(drives.end_ns(), 7 + 3_000);
    }

    #[test]
    fn faults() {
        let s = plan_fault("J1-2", FaultKind::StuckHigh, None, 0, None).unwrap();
        assert_eq!(s.steps().len(), 1);
        assert!(plan_fault("J1-2", FaultKind::StuckHigh, None, -1, None).is_err());
        assert!(plan_fault("J1-2", FaultKind::StuckHigh, None, 0, Some(0)).is_err());
        assert!(plan_fault("J1-2", FaultKind::None, None, 0, Some(5)).is_err());
        assert!(plan_fault("J1-2", FaultKind::AnalogOutOfRange, None, 0, None).is_err());
        let s = plan_fault(
            "J1-2",
            FaultKind::AnalogOutOfRange,
            Some(6_000),
            10,
            Some(5),
        )
        .unwrap();
        assert_eq!(s.steps()[1].action, Action::Drive(Drive::Release));
        assert_eq!(s.steps()[1].offset_ns, 15);
        let s = plan_fault("J1-2", FaultKind::Open, None, 10, Some(5)).unwrap();
        assert_eq!(
            s.steps()[1].action,
            Action::Fault {
                kind: FaultKind::None,
                mv: None
            }
        );
    }
}
