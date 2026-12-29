// e200 fork only. Not an upstream QEMU file.

//! `qemu-sil capture`: record what QEMU reports for a stretch of virtual
//! time.
//!
//! The duration is virtual time in both modes. In lockstep the command
//! steps the machine quantum by quantum to the end; with `--batch` QEMU
//! sends each quantum's OBSERVEs in one `EDGE_BATCH` before its SYNC
//! (`sil_send_sync()`, `hw/misc/e200_sil.c:885-907` at 76697269af) and
//! the client hands back every edge in it with its own `t` and seq. In
//! free mode the command waits for a SAMPLE timed at the end. Host time
//! is not used to end a capture.

use crate::cli::{CaptureCmd, TimingArgs};
use crate::timing;
use anyhow::{bail, Result};
use qsi_capture::{export_capture, measure_channel, CaptureEvent, ExportOptions, NativeHeader};
use qsi_client::{Address, Client, Event};
use qsi_protocol::{parse_duration_ns, parse_period_ns};
use std::path::Path;

pub(crate) async fn run(socket: &Address, cmd: CaptureCmd) -> Result<()> {
    let timing_args = TimingArgs {
        lockstep: cmd.lockstep,
        quantum: cmd.quantum.clone(),
        hold: false,
    };
    let wall0 = std::time::Instant::now();
    let mut client = timing::connect(socket, timing::hello(&timing_args, cmd.batch)?).await?;
    let duration = parse_duration_ns(&cmd.duration).map_err(anyhow::Error::msg)?;
    if duration <= 0 {
        bail!("--duration must be positive");
    }
    let pins = if cmd.all_pins {
        Vec::new()
    } else {
        cmd.pins
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
    };

    let probe = probe_id(&client, &pins)?;
    let start = client.virtual_now(&probe).await?;
    let end = start
        .checked_add(duration)
        .ok_or_else(|| anyhow::anyhow!("--duration ends out of range"))?;
    client.wait_until(end, &probe).await?;
    let events: Vec<CaptureEvent> = client
        .drain_pending()
        .into_iter()
        .filter_map(|ev| match ev {
            Event::Observe(o) if pins.is_empty() || pin_match(&o, &pins) => {
                Some(CaptureEvent::from_observe(o))
            }
            _ => None,
        })
        .collect();

    write_capture(
        &cmd.output,
        &events,
        cmd.sample_rate.as_deref(),
        cmd.interval.as_deref(),
        NativeHeader {
            board: client.ready().map(|r| r.board.clone()),
            soc: client.ready().map(|r| r.soc.clone()),
            map_hash: client.ready().map(|r| r.map_hash.clone()),
            ..Default::default()
        },
    )?;
    for pin in &pins {
        let m = measure_channel(&events, pin);
        if let Some(hz) = m.frequency_hz() {
            println!(
                "{pin}: rising={} falling={} freq={:.3}Hz duty={:.1}%",
                m.rising,
                m.falling,
                hz,
                m.mean_duty().unwrap_or(0.0) * 100.0
            );
        }
    }
    println!(
        "wrote {} events from t={start} ns to t={end} ns to {}",
        events.len(),
        cmd.output.display()
    );
    println!(
        "wall_ns {} virtual_ns {}",
        wall0.elapsed().as_nanos(),
        end.saturating_sub(start)
    );
    Ok(())
}

/// A protocol id to time the free-mode end of the capture with: the first
/// pin asked for, else the first net READY lists.
fn probe_id(client: &Client, pins: &[String]) -> Result<String> {
    if let Some(pin) = pins.first() {
        return Ok(client.resolve(pin)?.id);
    }
    let ready = client.ready().ok_or_else(|| anyhow::anyhow!("no READY"))?;
    match ready.nets.first() {
        Some(net) => Ok(format!("net:{net}")),
        None => bail!("READY lists no nets to time the capture with"),
    }
}

fn pin_match(o: &qsi_protocol::Observe, pins: &[String]) -> bool {
    pins.iter().any(|p| {
        o.pin_name() == p
            || o.id == *p
            || o.pad.as_deref() == Some(p)
            || o.net.as_deref() == Some(p)
    })
}

/// Implements: SRS086, SRS087, SRS088
pub(crate) fn write_capture(
    path: &Path,
    events: &[CaptureEvent],
    sample_rate: Option<&str>,
    interval: Option<&str>,
    header: NativeHeader,
) -> Result<()> {
    let opts = ExportOptions {
        sample_rate_hz: sample_rate
            .map(|s| {
                // Accept 10MHz or bare integer Hz.
                if let Ok(p) = parse_period_ns(s) {
                    Ok((1_000_000_000 / p) as u64)
                } else {
                    s.trim()
                        .trim_end_matches("Hz")
                        .trim_end_matches("hz")
                        .parse::<u64>()
                        .map_err(|e| anyhow::anyhow!("{e}"))
                }
            })
            .transpose()?,
        interval_ns: interval
            .map(parse_duration_ns)
            .transpose()
            .map_err(anyhow::Error::msg)?,
        header,
        ..Default::default()
    };
    write_export(path, events, &opts)?;
    if is_hdf5(path) {
        let csv = path.with_extension("csv");
        write_export(&csv, events, &opts)?;
        println!("wrote CSV companion {}", csv.display());
    }
    Ok(())
}

fn is_hdf5(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("h5") | Some("hdf5")
    )
}

fn write_export(path: &Path, events: &[CaptureEvent], opts: &ExportOptions) -> Result<()> {
    let report = export_capture(path, events, opts)?;
    for line in report.lines() {
        eprintln!("warning: lossy conversion: {line}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_match_by_pad_net_or_id() {
        let raw = serde_json::json!({"id": "net:PA3", "net": "PA3", "pad": "PA3", "value": "high"});
        let o = qsi_protocol::Observe::from_value(&raw, 4, 10).unwrap();
        assert!(pin_match(&o, &["PA3".into()]));
        assert!(pin_match(&o, &["net:PA3".into()]));
        assert!(!pin_match(&o, &["PB3".into()]));
    }

    #[test]
    fn unknown_capture_format_is_an_error() {
        let path = std::env::temp_dir().join("qsi-capture-test.unknown");
        assert!(write_capture(&path, &[], None, None, NativeHeader::default()).is_err());
    }
}
