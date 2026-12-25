// e200 fork only. Not an upstream QEMU file.

//! `qemu-sil fault inject`: activation and release in virtual time.
//!
//! `--at` is a virtual-time delay from now (the lockstep SYNC, or in free
//! mode the time QEMU stamps on the activation); `--duration` schedules
//! the release that long after activation. Both go to the bridge as timed
//! `FAULT` requests (or `DRIVE release` for `analog_out_of_range`, which
//! the bridge applies as a drive). The command then waits in virtual time
//! for the release, because a disconnect drops requests still waiting.

use crate::cli::FaultCmd;
use crate::timing;
use anyhow::{bail, Result};
use qsi_client::FaultKind;
use qsi_protocol::parse_duration_ns;
use qsi_signal::plan_fault;
use std::path::Path;

pub(crate) async fn run(socket: &Path, cmd: FaultCmd) -> Result<()> {
    match cmd {
        FaultCmd::Types => {
            // Implements: SRS104
            for kind in [
                FaultKind::StuckLow,
                FaultKind::StuckHigh,
                FaultKind::ShortGnd,
                FaultKind::ShortSupply,
                FaultKind::Open,
                FaultKind::Contention,
                FaultKind::AnalogOutOfRange,
            ] {
                println!("{}", kind.wire());
            }
            Ok(())
        }
        FaultCmd::Inject {
            pin,
            type_,
            at,
            duration,
            mv,
            timing: timing_args,
        } => {
            let kind = FaultKind::parse(&type_).map_err(anyhow::Error::msg)?;
            let at_ns = delay_ns(at.as_deref(), "--at")?.unwrap_or(0);
            let duration_ns = delay_ns(duration.as_deref(), "--duration")?;
            if duration_ns.is_none() && !timing_args.hold && kind != FaultKind::None {
                eprintln!(
                    "warning: the bridge lets go of the fault when this command disconnects; \
                     pass --duration to release it in virtual time or --hold to keep it"
                );
            }
            let mut client = timing::connect(socket, timing::hello(&timing_args, false)?).await?;
            let id = client.resolve(&pin)?.id;
            let schedule = plan_fault(&id, kind, mv, at_ns, duration_ns)?;
            let submitted = timing::play(&mut client, &schedule, &id).await?;
            println!(
                "{pin}: {} {}",
                kind.wire(),
                timing::describe(&schedule, &submitted)
            );
        }
    }
    Ok(())
}

fn delay_ns(text: Option<&str>, flag: &str) -> Result<Option<i64>> {
    let Some(text) = text else {
        return Ok(None);
    };
    let ns = parse_duration_ns(text).map_err(anyhow::Error::msg)?;
    if ns < 0 {
        bail!("{flag} is a virtual time from now, not negative");
    }
    Ok(Some(ns))
}

#[cfg(test)]
mod tests {
    use super::*;
    use qsi_protocol::Action;

    #[test]
    /// Verifies: SRS104
    /// Verifies: STD104
    #[test]
    fn lists_every_accepted_fault_kind() {
        let kinds = [
            FaultKind::StuckLow,
            FaultKind::StuckHigh,
            FaultKind::ShortGnd,
            FaultKind::ShortSupply,
            FaultKind::Open,
            FaultKind::Contention,
            FaultKind::AnalogOutOfRange,
        ];
        let names: Vec<_> = kinds.iter().map(|k| k.wire()).collect();
        assert_eq!(
            names,
            [
                "stuck_low",
                "stuck_high",
                "short_gnd",
                "short_supply",
                "open",
                "contention",
                "analog_out_of_range"
            ]
        );
    }

    #[test]
    fn at_and_duration_are_virtual_offsets() {
        let at = delay_ns(Some("100ms"), "--at").unwrap().unwrap();
        let dur = delay_ns(Some("50ms"), "--duration").unwrap();
        let s = plan_fault("J1-2", FaultKind::StuckLow, None, at, dur).unwrap();
        let steps: Vec<(i64, &Action)> = s
            .steps()
            .iter()
            .map(|st| (st.offset_ns, &st.action))
            .collect();
        assert_eq!(
            steps,
            vec![
                (
                    100_000_000,
                    &Action::Fault {
                        kind: FaultKind::StuckLow,
                        mv: None
                    }
                ),
                (
                    150_000_000,
                    &Action::Fault {
                        kind: FaultKind::None,
                        mv: None
                    }
                ),
            ]
        );
        assert_eq!(s.end_ns(), 150_000_000);
        assert_eq!(delay_ns(None, "--at").unwrap(), None);
    }
}
