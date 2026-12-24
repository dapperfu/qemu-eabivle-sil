// e200 fork only. Not an upstream QEMU file.

//! Read a capture file back into events: JSONL, native `.qsi` and VCD.

use crate::{read_hdf5, read_vcd, CaptureError, CaptureEvent};
use qsi_protocol::{Microvolts, Observe};
use std::path::Path;

/// Parse JSONL or `.qsi` text. The `.qsi` header line is skipped; times
/// come from `t` or `simulation_time_ns`.
pub fn parse_event_lines(text: &str) -> Result<Vec<CaptureEvent>, CaptureError> {
    let mut events = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let v: serde_json::Value = serde_json::from_str(line)?;
        if i == 0 && v.get("format").and_then(|f| f.as_str()) == Some("qsi") {
            continue;
        }
        let t = v
            .get("t")
            .or_else(|| v.get("simulation_time_ns"))
            .and_then(|x| x.as_i64())
            .ok_or_else(|| CaptureError::Format(format!("line {}: no time", i + 1)))?;
        let seq = v.get("seq").and_then(|x| x.as_i64()).unwrap_or(i as i64);
        let obs = Observe::from_value(&v, seq, t).ok_or_else(|| {
            CaptureError::Format(format!("line {}: not an OBSERVE record", i + 1))
        })?;
        let mut ev = CaptureEvent::from_observe(obs);
        ev.wall_ns = v.get("wall_ns").and_then(|x| x.as_i64());
        events.push(ev);
    }
    Ok(events)
}

/// Read `.jsonl`, `.qsi`, `.vcd`, `.h5` or `.hdf5` and return events in
/// simulation-time order.
///
/// Errors: `CaptureError::Unsupported` for other extensions (CSV and
/// Sigrok are sampled and lossy; keep the event capture).
pub fn read_capture(path: impl AsRef<Path>) -> Result<Vec<CaptureEvent>, CaptureError> {
    let path = path.as_ref();
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let mut events = match ext {
        "jsonl" | "qsi" => parse_event_lines(&std::fs::read_to_string(path)?)?,
        "vcd" => read_vcd(path)?,
        "h5" | "hdf5" => events_from_hdf5(path)?,
        _ => {
            return Err(CaptureError::Unsupported(format!(
                "cannot read {} as a capture; use .jsonl, .qsi, .vcd, .h5 or .hdf5",
                path.display()
            )))
        }
    };
    events.sort_by_key(|e| (e.observe.t, e.observe.seq));
    Ok(events)
}

fn events_from_hdf5(path: &Path) -> Result<Vec<CaptureEvent>, CaptureError> {
    let cap = read_hdf5(path)?;
    let mut events = Vec::new();
    let mut seq = 0i64;
    for sig in cap.signals {
        for (t, y) in sig.t_ns.iter().zip(sig.y.iter()) {
            let (value, uv) = if sig.kind == "analog" {
                let uv = if sig.unit == "uV" {
                    *y as i64
                } else if sig.unit == "mV" {
                    (*y * 1000.0) as i64
                } else {
                    (*y * 1_000_000.0) as i64
                };
                ("between".into(), Some(Microvolts(uv)))
            } else if sig.kind == "raw" {
                (format!("{}", *y as i64), None)
            } else if *y >= 0.5 {
                ("high".into(), None)
            } else {
                ("low".into(), None)
            };
            events.push(CaptureEvent::from_observe(Observe {
                seq,
                t: *t,
                id: sig.ready_name.clone(),
                value,
                net: sig.ready_name.strip_prefix("net:").map(str::to_string),
                pad: None,
                uv,
                direction: None,
                function: None,
                cause: None,
                contention: false,
                fault: None,
                adc: vec![],
            }));
            seq += 1;
        }
    }
    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qsi_header_skipped_and_fields_kept() {
        let text = r#"{"format":"qsi","qsi":1}
{"t":20,"seq":2,"id":"net:A","value":"high","pad":"PA0","wall_ns":7,"cause":"mcu"}
{"simulation_time_ns":10,"seq":1,"id":"net:A","value":"low","pad":"PA0"}
"#;
        let ev = parse_event_lines(text).unwrap();
        assert_eq!(ev.len(), 2);
        assert_eq!(ev[0].observe.t, 20);
        assert_eq!(ev[0].channel(), "PA0");
        assert_eq!(ev[0].wall_ns, Some(7));
        assert_eq!(ev[0].observe.cause.as_deref(), Some("mcu"));
        assert!(parse_event_lines("{\"id\":\"x\",\"value\":\"low\"}").is_err());
    }

    #[test]
    fn unsupported_extension() {
        assert!(matches!(
            read_capture("x.sr"),
            Err(CaptureError::Unsupported(_))
        ));
    }

    /// Verifies: SRS086
    #[test]
    fn hdf5_capture_reads_back_as_events() {
        let mut led = crate::signal::tests::obs(0, "LED_RED", "low");
        led.observe.id = "net:LED_RED".into();
        let dir = std::env::temp_dir().join(format!("qsi-read-h5-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.h5");
        crate::write_hdf5(&path, &[led], &crate::Hdf5Options::default()).unwrap();
        let ev = read_capture(&path).unwrap();
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].observe.id, "net:LED_RED");
        assert_eq!(ev[0].observe.value, "low");
    }
}
