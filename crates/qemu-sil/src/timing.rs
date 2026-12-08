// e200 fork only. Not an upstream QEMU file.

//! Sessions that place stimuli in virtual time and stay connected until
//! they are done.
//!
//! The bridge drops every request still waiting for its time and stops
//! every wave when the harness disconnects (`CHR_EVENT_CLOSED` in
//! `hw/misc/e200_sil.c`, lines 1610-1640 at 76697269af), so a command
//! that schedules something waits, in virtual time, until its schedule
//! has played. In lockstep the command steps the machine itself and the
//! run is repeatable; in free mode it waits for a SAMPLE timed at the end.

use crate::cli::TimingArgs;
use anyhow::{Context, Result};
use qsi_client::{Action, Client, Hello, Schedule, Submitted};
use qsi_protocol::parse_duration_ns;
use std::path::Path;

/// Default lockstep quantum, as the bridge's own default (1 ms).
const DEFAULT_QUANTUM_NS: i64 = 1_000_000;

/// HELLO for the timing options: lockstep or free, and `on_disconnect`.
pub(crate) fn hello(timing: &TimingArgs, batch: bool) -> Result<Hello> {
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
    if batch {
        if !timing.lockstep {
            anyhow::bail!("--batch needs --lockstep: QEMU sends EDGE_BATCH before each SYNC");
        }
        hello.observe = Some("batch".into());
    }
    if timing.hold {
        hello.on_disconnect = Some("hold".into());
    }
    Ok(hello)
}

pub(crate) async fn connect(socket: &Path, hello: Hello) -> Result<Client> {
    let mut client = Client::connect(socket)
        .await
        .with_context(|| format!("connect {}", socket.display()))?;
    client.hello(hello).await?;
    Ok(client)
}

/// Send `schedule`, then wait in virtual time until it has played.
/// `probe` is a protocol id for the free-mode end-of-schedule SAMPLE.
pub(crate) async fn play(
    client: &mut Client,
    schedule: &Schedule,
    probe: &str,
) -> Result<Submitted> {
    let submitted = client.submit(schedule).await?;
    match client.wait_until(submitted.end_ns, probe).await {
        Ok(()) => Ok(submitted),
        Err(qsi_client::Error::Timeout) if !client.is_lockstep() => Err(anyhow::anyhow!(
            "virtual time did not reach {} ns: the machine is not running. A lockstep \
             session leaves it paused when it disconnects (e200-sil.rst, Disconnecting); \
             use --lockstep, or resume it with `qemu-sil --qmp PATH qmp cont`",
            submitted.end_ns
        )),
        Err(e) => Err(e).context("waiting in virtual time for the schedule to finish"),
    }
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
        let h = hello(&args(true, Some("250us"), true), true).unwrap();
        assert_eq!(h.mode.as_deref(), Some("lockstep"));
        assert_eq!(h.quantum_ns, Some(250_000));
        assert_eq!(h.observe.as_deref(), Some("batch"));
        assert_eq!(h.on_disconnect.as_deref(), Some("hold"));

        let h = hello(&args(false, None, false), false).unwrap();
        assert_eq!(h.mode.as_deref(), Some("free"));
        assert!(h.on_disconnect.is_none());

        assert!(hello(&args(false, Some("1ms"), false), false).is_err());
        assert!(hello(&args(false, None, false), true).is_err());
        assert!(hello(&args(true, Some("soon"), false), false).is_err());
    }
}
