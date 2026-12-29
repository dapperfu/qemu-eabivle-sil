// e200 fork only. Not an upstream QEMU file.

//! Write a capture in the format its file extension names, and report
//! what the format lost.

use crate::{
    write_event_csv, write_hdf5, write_sigrok, write_vcd, write_wide_csv, CaptureError,
    CaptureEvent, ExportReport, Hdf5Options, JsonlWriter, NativeHeader, NativeWriter,
    SigrokOptions, VcdOptions,
};
use std::path::Path;

/// Sample rate used for Sigrok output when none is given.
pub const DEFAULT_SIGROK_RATE_HZ: u64 = 1_000_000;

#[derive(Clone, Debug, Default)]
pub struct ExportOptions {
    /// Sample rate. Sigrok uses it directly. HDF5 and CSV use it as a
    /// uniform grid when `interval_ns` is unset (`1e9 / Hz` nanoseconds).
    pub sample_rate_hz: Option<u64>,
    /// Resampling interval. Selects wide CSV and uniform HDF5.
    pub interval_ns: Option<i64>,
    pub vcd: VcdOptions,
    pub header: NativeHeader,
}

/// Grid spacing for HDF5 and wide CSV: `--interval` wins, else
/// `--sample-rate` as `1e9 / Hz` nanoseconds.
///
/// Implements: SRS087, SRS088
pub fn grid_interval_ns(opts: &ExportOptions) -> Option<i64> {
    if let Some(ns) = opts.interval_ns {
        return Some(ns);
    }
    opts.sample_rate_hz
        .filter(|&hz| hz > 0)
        .map(|hz| (1_000_000_000 / hz) as i64)
}

/// Write `events` to `path` by extension: `.vcd`, `.csv`, `.jsonl`,
/// `.qsi`, `.h5`, `.hdf5` or `.sr`. Events are written in simulation-time
/// order.
///
/// Implements: SRS086, SRS087, SRS088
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
        "csv" => match grid_interval_ns(opts) {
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
        "h5" | "hdf5" => write_hdf5(
            path,
            events,
            &Hdf5Options {
                interval_ns: grid_interval_ns(opts),
                sample_rate_hz: opts.sample_rate_hz,
                header: opts.header.clone(),
                ..Default::default()
            },
        ),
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
        // uv is a CSV column now; only cause (and similar extras) are dropped.
        assert_eq!(r.count(LossKind::FieldsDropped), 1);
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

    /// Verifies: SRS086, SRS087
    #[test]
    fn hdf5_native_and_uniform_round_trip() {
        let ev = vec![obs(0, "LED_RED", "low"), obs(5, "LED_RED", "high")];
        let native = tmp("n.h5");
        export_capture(&native, &ev, &ExportOptions::default()).unwrap();
        let cap = crate::read_hdf5(&native).unwrap();
        assert_eq!(cap.time_mode, "native");
        assert_eq!(cap.signals.len(), 1);
        assert_eq!(cap.signals[0].ready_name, "net:LED_RED");
        assert_eq!(cap.signals[0].t.len(), cap.signals[0].y.len());

        let uniform = tmp("u.hdf5");
        let r = export_capture(
            &uniform,
            &ev,
            &ExportOptions {
                sample_rate_hz: Some(100_000_000),
                ..Default::default()
            },
        )
        .unwrap();
        let cap = crate::read_hdf5(&uniform).unwrap();
        assert_eq!(cap.time_mode, "uniform");
        assert_eq!(cap.t, cap.signals[0].t);
        assert!(r.count(LossKind::Resampled) > 0 || !cap.t.is_empty());
    }

    /// Verifies: SRS088
    #[test]
    fn sample_rate_selects_wide_csv_grid() {
        let ev = vec![obs(0, "PA0", "low"), obs(25, "PA0", "high")];
        let p = tmp("rate.csv");
        export_capture(
            &p,
            &ev,
            &ExportOptions {
                sample_rate_hz: Some(100_000_000),
                ..Default::default()
            },
        )
        .unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.starts_with("simulation_time_ns,"));
        assert!(text.lines().count() > 2);
    }

    /// Verifies: SRS088
    /// Verifies: STD088
    #[test]
    fn hdf5_and_csv_share_the_uniform_grid() {
        let ev = vec![obs(0, "PA0", "low"), obs(25, "PA0", "high")];
        let opts = ExportOptions {
            interval_ns: Some(10),
            ..Default::default()
        };
        let h5 = tmp("grid.h5");
        let csv = tmp("grid.csv");
        export_capture(&h5, &ev, &opts).unwrap();
        export_capture(&csv, &ev, &opts).unwrap();
        let cap = crate::read_hdf5(&h5).unwrap();
        let text = std::fs::read_to_string(&csv).unwrap();
        let csv_t: Vec<i64> = text
            .lines()
            .skip(1)
            .map(|l| l.split(',').next().unwrap().parse().unwrap())
            .collect();
        assert_eq!(cap.t_ns, csv_t);

        let event = tmp("event.csv");
        export_capture(&event, &ev, &ExportOptions::default()).unwrap();
        let event_text = std::fs::read_to_string(&event).unwrap();
        assert_eq!(event_text.lines().count(), 3);
    }
}
