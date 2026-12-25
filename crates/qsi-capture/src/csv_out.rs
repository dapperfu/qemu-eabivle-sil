// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

use crate::{CaptureError, CaptureEvent, ExportReport, LossKind};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

/// Fields the event CSV has no column for, per event.
fn extra_fields(ev: &CaptureEvent) -> bool {
    let o = &ev.observe;
    o.cause.is_some()
        || o.direction.is_some()
        || o.function.is_some()
        || o.fault.is_some()
        || !o.adc.is_empty()
        || ev.wall_ns.is_some()
}

/// One row per event. Digital pads stay digital 0/1 even when µV is
/// present; the voltage goes in `uv`. Contention has its own column.
/// Implements: SRS098
pub fn write_event_csv(
    path: impl AsRef<Path>,
    events: &[CaptureEvent],
) -> Result<ExportReport, CaptureError> {
    let mut report = ExportReport::new("csv");
    let mut w = csv::Writer::from_path(path)?;
    w.write_record([
        "simulation_time_ns",
        "pin",
        "id",
        "signal_type",
        "value",
        "unit",
        "uv",
        "contention",
    ])?;
    let mut extra = 0u64;
    for ev in events {
        let o = &ev.observe;
        report.records += 1;
        extra += u64::from(extra_fields(ev));
        let logic = crate::logic_level(&o.value);
        let uv = o.uv.map(|u| u.get().to_string()).unwrap_or_default();
        let contention = if o.contention { "1" } else { "0" };
        if let Some(level) = logic {
            w.write_record([
                o.t.to_string(),
                o.pin_name().to_string(),
                o.id.clone(),
                "digital".into(),
                if level { "1" } else { "0" }.into(),
                "logic".into(),
                uv,
                contention.into(),
            ])?;
        } else if let Some(uv_n) = o.uv {
            w.write_record([
                o.t.to_string(),
                o.pin_name().to_string(),
                o.id.clone(),
                "analog".into(),
                uv_n.get().to_string(),
                "uV".into(),
                uv_n.get().to_string(),
                contention.into(),
            ])?;
        } else {
            w.write_record([
                o.t.to_string(),
                o.pin_name().to_string(),
                o.id.clone(),
                "digital".into(),
                o.value.clone(),
                "logic".into(),
                uv,
                contention.into(),
            ])?;
        }
    }
    w.flush()?;
    report.add(
        LossKind::FieldsDropped,
        None,
        extra,
        "cause, direction, function, fault, adc and wall time have no column",
    );
    Ok(report)
}

/// Fixed-rate wide CSV. Digital channels hold the last known state;
/// analog channels hold the last microvolt sample. Gaps are not filled
/// with invented transitions. Changes that a later change in the same
/// interval overwrites are counted in the report.
pub fn write_wide_csv(
    path: impl AsRef<Path>,
    events: &[CaptureEvent],
    interval_ns: i64,
) -> Result<ExportReport, CaptureError> {
    let mut report = ExportReport::new("csv-wide");
    if interval_ns <= 0 {
        return Err(CaptureError::Format(
            "wide CSV resampling interval must be positive".into(),
        ));
    }
    let pins: BTreeSet<String> = events.iter().map(|e| e.channel().to_string()).collect();
    if pins.is_empty() {
        let mut f = File::create(path)?;
        writeln!(f, "simulation_time_ns")?;
        return Ok(report);
    }
    let t0 = events.iter().map(|e| e.observe.t).min().unwrap_or(0);
    let t1 = events.iter().map(|e| e.observe.t).max().unwrap_or(t0);

    let mut state: BTreeMap<String, String> =
        pins.iter().map(|p| (p.clone(), String::new())).collect();
    let mut ev_i = 0;
    let mut out = BufWriter::new(File::create(path)?);
    write!(out, "simulation_time_ns")?;
    for p in &pins {
        write!(out, ",{p}")?;
    }
    writeln!(out)?;

    let mut hidden: BTreeMap<String, u64> = BTreeMap::new();
    let mut off_grid = 0u64;
    let mut t = t0;
    // The last row is at or after the last event, so every event lands.
    loop {
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        while ev_i < events.len() && events[ev_i].observe.t <= t {
            if !seen.insert(events[ev_i].channel()) {
                *hidden
                    .entry(events[ev_i].channel().to_string())
                    .or_default() += 1;
            }
            if events[ev_i].observe.t != t {
                off_grid += 1;
            }
            let e = &events[ev_i];
            let val = if let Some(uv) = e.observe.uv {
                uv.get().to_string()
            } else {
                match e.observe.value.as_str() {
                    "high" | "1" | "on" => "1".into(),
                    "low" | "0" | "off" => "0".into(),
                    other => other.to_string(),
                }
            };
            state.insert(e.channel().to_string(), val);
            ev_i += 1;
        }
        write!(out, "{t}")?;
        for p in &pins {
            write!(out, ",{}", state.get(p).map(String::as_str).unwrap_or(""))?;
        }
        writeln!(out)?;
        report.records += 1;
        let next = t.saturating_add(interval_ns);
        if t >= t1 || next == t {
            break;
        }
        t = next;
    }
    out.flush()?;
    for (pin, n) in &hidden {
        report.add(
            LossKind::SameBinEdges,
            Some(pin),
            *n,
            format!("changes overwritten by a later change within one {interval_ns} ns interval"),
        );
    }
    report.add(
        LossKind::Resampled,
        None,
        off_grid,
        format!("event times moved to the next {interval_ns} ns grid point"),
    );
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CaptureEvent;
    use qsi_protocol::{Microvolts, Observe};

    /// Verifies: SRS098
    /// Verifies: STD098
    #[test]
    fn digital_pad_keeps_id_uv_and_contention() {
        let ev = CaptureEvent::from_observe(Observe {
            seq: 1,
            t: 10,
            id: "net:PB_SW1".into(),
            value: "high".into(),
            net: Some("PB_SW1".into()),
            pad: Some("PF12".into()),
            uv: Some(Microvolts::from_microvolts(3_300_000)),
            direction: None,
            function: None,
            cause: None,
            contention: true,
            fault: None,
            adc: Vec::new(),
        });
        let dir = std::env::temp_dir().join("qsi-csv-schema.csv");
        write_event_csv(&dir, &[ev]).unwrap();
        let text = std::fs::read_to_string(&dir).unwrap();
        let mut lines = text.lines();
        assert_eq!(
            lines.next().unwrap(),
            "simulation_time_ns,pin,id,signal_type,value,unit,uv,contention"
        );
        let row = lines.next().unwrap();
        assert!(row.contains("PF12"));
        assert!(row.contains("net:PB_SW1"));
        assert!(row.contains(",digital,1,logic,3300000,1"));
    }
}
