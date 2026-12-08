// e200 fork only. Not an upstream QEMU file.

//! Write a capture in the format its file extension names, and report
//! what the format lost.

use crate::{
    write_event_csv, write_sigrok, write_vcd, write_wide_csv, CaptureError, CaptureEvent,
    ExportReport, JsonlWriter, NativeHeader, NativeWriter, SigrokOptions, VcdOptions,
};
use std::path::Path;

/// Sample rate used for Sigrok output when none is given.
pub const DEFAULT_SIGROK_RATE_HZ: u64 = 1_000_000;

#[derive(Clone, Debug, Default)]
pub struct ExportOptions {
    /// Sigrok sample rate; `None` uses [`DEFAULT_SIGROK_RATE_HZ`].
    pub sample_rate_hz: Option<u64>,
    /// CSV: a resampling interval selects the wide (fixed-rate) layout.
    pub interval_ns: Option<i64>,
    pub vcd: VcdOptions,
    pub header: NativeHeader,
}

/// Write `events` to `path` by extension: `.vcd`, `.csv`, `.jsonl`,
/// `.qsi` or `.sr`. Events are written in simulation-time order.
///
/// Errors: `CaptureError::Unsupported` for an unknown extension; I/O and
/// format errors of the writer.
pub fn export_capture(
    path: &Path,
    events: &[CaptureEvent],
    opts: &ExportOptions,
) -> Result<ExportReport, CaptureError> {
    let mut sorted = events.to_vec();
    sorted.sort_by_key(|e| (e.observe.t, e.observe.seq));
    let events = &sorted[..];
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    match ext {
        "vcd" => write_vcd(path, events, &opts.vcd),
        "csv" => match opts.interval_ns {
            Some(ns) => write_wide_csv(path, events, ns),
            None => write_event_csv(path, events),
        },
        "jsonl" => {
            let mut w = JsonlWriter::create(path)?;
            for ev in events {
                w.write_event(ev)?;
            }
            w.flush()?;
            Ok(w.report())
        }
        "qsi" => {
            let mut w = NativeWriter::create(path, &opts.header)?;
            for ev in events {
                w.write_event(ev)?;
            }
            w.flush()?;
            Ok(w.report())
        }
        "sr" => write_sigrok(
            path,
            events,
            &SigrokOptions {
                sample_rate_hz: opts.sample_rate_hz.unwrap_or(DEFAULT_SIGROK_RATE_HZ),
            },
        ),
        _ => Err(CaptureError::Unsupported(format!(
            "no capture format for {}",
            path.display()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signal::tests::obs;
    use crate::LossKind;
    use qsi_protocol::Microvolts;

    fn tmp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("qsi-capture-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    #[test]
    fn csv_reports_dropped_fields_and_hidden_logic() {
        let mut a = obs(0, "PA0", "high");
        a.observe.uv = Some(Microvolts(3_300_000));
        let mut b = obs(10, "PA1", "low");
        b.observe.cause = Some("mcu".into());
        let r = export_capture(&tmp("e.csv"), &[a, b], &ExportOptions::default()).unwrap();
        assert_eq!(r.records, 2);
        assert_eq!(r.count(LossKind::FieldsDropped), 2);
    }

    #[test]
    fn wide_csv_reports_overwritten_changes_and_keeps_last_event() {
        let ev = vec![
            obs(0, "PA0", "low"),
            obs(3, "PA0", "high"),
            obs(4, "PA0", "low"),
            obs(25, "PA0", "high"),
        ];
        let p = tmp("w.csv");
        let r = export_capture(
            &p,
            &ev,
            &ExportOptions {
                interval_ns: Some(10),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r.count(LossKind::SameBinEdges), 1);
        assert!(r.count(LossKind::Resampled) >= 3);
        let text = std::fs::read_to_string(&p).unwrap();
        assert_eq!(text.lines().last().unwrap(), "30,1");
    }

    #[test]
    fn jsonl_and_native_are_lossless() {
        let ev = vec![obs(0, "PA0", "low"), obs(5, "PA0", "high")];
        for name in ["a.jsonl", "a.qsi"] {
            let r = export_capture(&tmp(name), &ev, &ExportOptions::default()).unwrap();
            assert!(r.is_lossless());
            assert_eq!(r.records, 2);
        }
    }

    #[test]
    fn unknown_extension_is_unsupported() {
        let e = export_capture(&tmp("a.bin"), &[], &ExportOptions::default()).unwrap_err();
        assert!(matches!(e, CaptureError::Unsupported(_)));
    }
}
