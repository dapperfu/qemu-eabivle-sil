//! Sessions that place stimuli in virtual time and stay connected until
//! they are done.
//!
//! The simulator advances only on request, so a command that schedules
//! something also runs the simulation to the end of its schedule. The run
//! is repeatable in both modes.

use crate::cli::TimingArgs;
use anyhow::{Context, Result};
use qsi_client::{Action, Client, Hello, Schedule, Submitted};
use qsi_protocol::parse_duration_ns;
use std::path::Path;

/// Default lockstep quantum, 1 ms.
const DEFAULT_QUANTUM_NS: i64 = 1_000_000;

/// Session options for the timing options: lockstep or free, and what
/// happens to the drives at the end.
pub(crate) fn hello(timing: &TimingArgs) -> Result<Hello> {
    let mut hello = if timing.lockstep {
        let quantum = timing
            .quantum
            .as_deref()
            .map(parse_duration_ns)
            .transpose()
            .map_err(anyhow::Error::msg)?
            .unwrap_or(DEFAULT_QUANTUM_NS);
        Hello::lockstep(quantum)
    } else {
        if timing.quantum.is_some() {
            anyhow::bail!("--quantum needs --lockstep");
        }
        Hello::default()
    };
    if timing.hold {
        hello.on_disconnect = Some("hold".into());
    }
    Ok(hello)
}

pub(crate) async fn connect(socket: &Path, hello: Hello) -> Result<Client> {
    let mut client = crate::connect_client(socket).await?;
    client.hello(hello).await?;
    Ok(client)
}

/// Send `schedule`, then run until it has played.
pub(crate) async fn play(client: &mut Client, schedule: &Schedule) -> Result<Submitted> {
    let submitted = client.submit(schedule).await?;
    client
        .wait_until(submitted.end_ns)
        .await
        .context("running to the end of the schedule")?;
    Ok(submitted)
}

/// One line about what was scheduled where in virtual time.
pub(crate) fn describe(schedule: &Schedule, submitted: &Submitted) -> String {
    let waves = schedule
        .steps()
        .iter()
        .filter(|s| matches!(s.action, Action::Wave(_)))
        .count();
    format!(
        "{} requests ({} WAVE, {} deferred) from t={} ns to t={} ns",
        schedule.steps().len(),
        waves,
        schedule.deferred_len(),
        submitted.base_ns,
        submitted.end_ns
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(lockstep: bool, quantum: Option<&str>, hold: bool) -> TimingArgs {
        TimingArgs {
            lockstep,
            quantum: quantum.map(str::to_string),
            hold,
        }
    }

    #[test]
    fn hello_follows_the_options() {
        let h = hello(&args(true, Some("250us"), true)).unwrap();
        assert_eq!(h.mode.as_deref(), Some("lockstep"));
        assert_eq!(h.quantum_ns, Some(250_000));
        assert_eq!(h.on_disconnect.as_deref(), Some("hold"));

        let h = hello(&args(false, None, false)).unwrap();
        assert_eq!(h.mode.as_deref(), Some("free"));
        assert!(h.on_disconnect.is_none());

        assert!(hello(&args(false, Some("1ms"), false)).is_err());
        assert!(hello(&args(true, Some("soon"), false)).is_err());
    }
}
