// e200 fork only. Not an upstream QEMU file.

//! `qemu-sil generate`: pulses and waveforms placed in virtual time.
//!
//! Each stimulus becomes a [`qsi_protocol::Schedule`]: timed `DRIVE`s when
//! they fit in the bridge's deferred queue (READY `max_deferred`), else a
//! compact `WAVE`. Nothing is timed by the host.

use crate::cli::{GenerateCmd, TimingArgs};
use crate::timing;
use anyhow::{bail, Result};
use qsi_client::{Microvolts, Wave, WaveShape};
use qsi_protocol::{high_ns_from_duty, parse_duration_ns, parse_period_ns, Schedule};
use qsi_signal::{plan_noise, plan_pulse, plan_wave, PulseTrain};
use std::path::Path;

// Implements: SRS030
// Implements: SRS032
// Implements: SRS037
pub(crate) async fn run(socket: &Path, cmd: GenerateCmd) -> Result<()> {
    if let GenerateCmd::Drive { events, timing } = cmd {
        return run_drive(socket, events, timing).await;
    }
    let (pin, timing_args, build): (String, TimingArgs, Plan) = match cmd {
        GenerateCmd::Pwm {
            pin,
            frequency,
            duty,
            duration,
            delay,
            timing,
        } => {
            let period = ns(parse_period_ns(&frequency))?;
            let high = ns(high_ns_from_duty(&duty, period))?;
            let dur = ns(parse_duration_ns(&duration))?;
            let wave = Wave {
                shape: WaveShape::Square {
                    period_ns: period,
                    high_ns: high,
                    count: periods(dur, period)?,
                },
                release: true,
            };
            (pin, timing, Plan::Wave(opt_ns(delay)?, wave))
        }
        GenerateCmd::Pulse {
            pin,
            width,
            delay,
            period,
            count,
            timing,
        } => {
            let train = PulseTrain {
                delay_ns: opt_ns(delay)?,
                width_ns: ns(parse_duration_ns(&width))?,
                period_ns: period
                    .as_deref()
                    .map(parse_duration_ns)
                    .transpose()
                    .map_err(anyhow::Error::msg)?,
                count,
            };
            (pin, timing, Plan::Pulse(train))
        }
        GenerateCmd::Sine {
            pin,
            offset,
            amplitude,
            frequency,
            update_interval,
            duration,
            delay,
            timing,
        } => {
            let period = ns(parse_period_ns(&frequency))?;
            let dur = ns(parse_duration_ns(&duration))?;
            let wave = Wave {
                shape: WaveShape::Sine {
                    period_ns: period,
                    step_ns: ns(parse_duration_ns(&update_interval))?,
                    offset_uv: uv(&offset)?,
                    amplitude_uv: uv(&amplitude)?,
                    count: periods(dur, period)?,
                },
                release: false,
            };
            (pin, timing, Plan::Wave(opt_ns(delay)?, wave))
        }
        GenerateCmd::Ramp {
            pin,
            from,
            to,
            duration,
            update_interval,
            delay,
            timing,
        } => {
            let wave = Wave {
                shape: WaveShape::Ramp {
                    from_uv: uv(&from)?,
                    to_uv: uv(&to)?,
                    duration_ns: ns(parse_duration_ns(&duration))?,
                    step_ns: ns(parse_duration_ns(&update_interval))?,
                },
                release: false,
            };
            (pin, timing, Plan::Wave(opt_ns(delay)?, wave))
        }
        GenerateCmd::Noise {
            pin,
            offset,
            amplitude,
            update_interval,
            duration,
            seed,
            delay,
            timing,
        } => (
            pin,
            timing,
            Plan::Noise {
                delay_ns: opt_ns(delay)?,
                offset_uv: uv(&offset)?,
                amplitude_uv: uv(&amplitude)?,
                step_ns: ns(parse_duration_ns(&update_interval))?,
                duration_ns: ns(parse_duration_ns(&duration))?,
                seed,
            },
        ),
        GenerateCmd::Drive { .. } => unreachable!(),
    };

    let mut client = timing::connect(socket, timing::hello(&timing_args, false)?).await?;
    let id = client.resolve_drivable(&pin)?.id;
    let schedule = build.schedule(&id, client.max_deferred())?;
    let submitted = timing::play(&mut client, &schedule, &id).await?;
    println!("{pin}: {}", timing::describe(&schedule, &submitted));
    Ok(())
}

/// What to place on the pin, before its protocol id is known.
enum Plan {
    Pulse(PulseTrain),
    Wave(i64, Wave),
    Noise {
        delay_ns: i64,
        offset_uv: i64,
        amplitude_uv: i64,
        step_ns: i64,
        duration_ns: i64,
        seed: u64,
    },
}

impl Plan {
    fn schedule(&self, id: &str, max_deferred: usize) -> Result<Schedule> {
        Ok(match self {
            Plan::Pulse(train) => plan_pulse(id, train, max_deferred)?,
            Plan::Wave(delay, wave) => plan_wave(id, *delay, wave, max_deferred)?,
            Plan::Noise {
                delay_ns,
                offset_uv,
                amplitude_uv,
                step_ns,
                duration_ns,
                seed,
            } => plan_noise(
                id,
                *delay_ns,
                *offset_uv,
                *amplitude_uv,
                *step_ns,
                *duration_ns,
                *seed,
            )?,
        })
    }
}

/// Implements: SRS095
async fn run_drive(socket: &Path, mut events: Vec<String>, timing: TimingArgs) -> Result<()> {
    if events.is_empty() {
        use std::io::BufRead;
        for line in std::io::stdin().lock().lines() {
            let line = line?;
            if !line.trim().is_empty() {
                events.push(line);
            }
        }
    }
    if events.is_empty() {
        bail!("generate drive needs T:PIN=V events");
    }
    let mut client = timing::connect(socket, timing::hello(&timing, false)?).await?;
    let mut schedule = Schedule::new();
    let mut probe = String::new();
    for raw in &events {
        let (t, pin, value) = parse_drive_event(raw)?;
        let id = client.resolve_drivable(&pin)?.id;
        if probe.is_empty() {
            probe = id.clone();
        }
        let action = drive_action(&value)?;
        schedule.push(t, id, action).map_err(anyhow::Error::msg)?;
    }
    let submitted = timing::play(&mut client, &schedule, &probe).await?;
    println!("{}", timing::describe(&schedule, &submitted));
    Ok(())
}

/// Parse `T:PIN=V`. T is a duration from the start of the schedule.
pub fn parse_drive_event(text: &str) -> Result<(i64, String, String)> {
    let text = text.trim();
    let (time, rest) = text
        .split_once(':')
        .ok_or_else(|| anyhow::anyhow!("drive event is T:PIN=V, not {text}"))?;
    let (pin, value) = rest
        .split_once('=')
        .ok_or_else(|| anyhow::anyhow!("drive event is T:PIN=V, not {text}"))?;
    let t = parse_duration_ns(time).map_err(anyhow::Error::msg)?;
    if pin.is_empty() || value.is_empty() {
        bail!("drive event is T:PIN=V, not {text}");
    }
    Ok((t, pin.to_string(), value.to_string()))
}

fn drive_action(value: &str) -> Result<qsi_protocol::Action> {
    if let Ok(state) = qsi_client::DigitalState::parse(value) {
        return Ok(qsi_protocol::Action::Drive(state.to_drive()));
    }
    let uv = Microvolts::parse(value).map_err(anyhow::Error::msg)?;
    Ok(qsi_protocol::Action::Drive(qsi_protocol::Drive::Analog(uv)))
}

fn ns(r: Result<i64, String>) -> Result<i64> {
    r.map_err(anyhow::Error::msg)
}

fn opt_ns(text: Option<String>) -> Result<i64> {
    let delay = text
        .as_deref()
        .map(parse_duration_ns)
        .transpose()
        .map_err(anyhow::Error::msg)?
        .unwrap_or(0);
    if delay < 0 {
        bail!("--delay is a time from now, not negative");
    }
    Ok(delay)
}

fn uv(text: &str) -> Result<i64> {
    Ok(Microvolts::parse(text).map_err(anyhow::Error::msg)?.get())
}

/// Whole periods in `duration_ns`, at least one.
fn periods(duration_ns: i64, period_ns: i64) -> Result<u64> {
    if period_ns <= 0 || duration_ns <= 0 {
        bail!("duration and period must be positive");
    }
    Ok(u64::try_from((duration_ns / period_ns).max(1))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use qsi_protocol::{Action, Drive};

    /// Verifies: SRS095
    #[test]
    fn drive_event_parses_time_pin_and_value() {
        let (t, pin, value) = parse_drive_event("1ms:net:PA0=high").unwrap();
        assert_eq!(t, 1_000_000);
        assert_eq!(pin, "net:PA0");
        assert_eq!(value, "high");
        assert!(parse_drive_event("bad").is_err());
    }

    #[test]
    fn pulse_plan_is_in_virtual_time() {
        let plan = Plan::Pulse(PulseTrain {
            delay_ns: 5_000,
            width_ns: 1_000,
            period_ns: Some(4_000),
            count: 2,
        });
        let s = plan.schedule("J1-2", 4096).unwrap();
        let steps: Vec<(i64, &Action)> = s
            .steps()
            .iter()
            .map(|st| (st.offset_ns, &st.action))
            .collect();
        assert_eq!(
            steps,
            vec![
                (5_000, &Action::Drive(Drive::Strong(1))),
                (6_000, &Action::Drive(Drive::Strong(0))),
                (9_000, &Action::Drive(Drive::Strong(1))),
                (10_000, &Action::Drive(Drive::Strong(0))),
            ]
        );
    }

    #[test]
    fn long_pwm_is_one_wave() {
        let wave = Wave {
            shape: WaveShape::Square {
                period_ns: 1_000,
                high_ns: 500,
                count: periods(10_000_000, 1_000).unwrap(),
            },
            release: true,
        };
        let s = Plan::Wave(0, wave).schedule("J1-2", 4096).unwrap();
        assert_eq!(s.steps().len(), 1);
        assert_eq!(s.end_ns(), 10_000_000);
    }

    #[test]
    fn options_are_checked() {
        assert!(opt_ns(Some("-1ms".into())).is_err());
        assert_eq!(opt_ns(None).unwrap(), 0);
        assert!(periods(0, 10).is_err());
        assert_eq!(periods(5, 10).unwrap(), 1);
    }
}
