// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

//! VCD export and import.
//!
//! Every channel is a 1-bit `wire` carrying its logic state (`float`/`z`
//! as Z, anything else that is not a level as X). A channel that carries
//! a voltage also gets a `real` variable named `<channel>.V` in volts,
//! unless analog output is turned off, in which case the report says so.
//! [`read_vcd`] reads such a file back for round-trip checks and replay.

use crate::{logic_level, vcd_scalar, CaptureError, CaptureEvent, ExportReport, LossKind};
use qsi_protocol::{Microvolts, Observe};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::path::Path;
use vcd::{Command, IdCode, ScopeItem, TimescaleUnit, Value, VarType};

/// Suffix of the `real` variable that holds a channel's voltage.
pub const VCD_ANALOG_SUFFIX: &str = ".V";

#[derive(Clone, Debug)]
pub struct VcdOptions {
    pub timescale_ns: u32,
    /// Write voltages as `real` variables.
    pub analog: bool,
}

impl Default for VcdOptions {
    fn default() -> Self {
        Self {
            timescale_ns: 1,
            analog: true,
        }
    }
}

fn is_scalar_state(value: &str) -> bool {
    logic_level(value).is_some() || matches!(value, "float" | "z" | "x")
}

/// Write a VCD file. Events must be in time order.
pub fn write_vcd(
    path: impl AsRef<Path>,
    events: &[CaptureEvent],
    opts: &VcdOptions,
) -> Result<ExportReport, CaptureError> {
    if opts.timescale_ns == 0 {
        return Err(CaptureError::Format(
            "VCD timescale must be positive".into(),
        ));
    }
    let mut report = ExportReport::new("vcd");
    let pins: BTreeSet<String> = events.iter().map(|e| e.channel().to_string()).collect();
    let analog_pins: BTreeSet<String> = events
        .iter()
        .filter(|e| e.observe.uv.is_some())
        .map(|e| e.channel().to_string())
        .collect();
    let file = BufWriter::new(File::create(path)?);
    let mut writer = vcd::Writer::new(file);
    writer.timescale(opts.timescale_ns, TimescaleUnit::NS)?;
    writer.add_module("qsi")?;
    let mut ids: BTreeMap<String, IdCode> = BTreeMap::new();
    let mut real_ids: BTreeMap<String, IdCode> = BTreeMap::new();
    for pin in &pins {
        ids.insert(pin.clone(), writer.add_wire(1, pin)?);
        if opts.analog && analog_pins.contains(pin) {
            let name = format!("{pin}{VCD_ANALOG_SUFFIX}");
            real_ids.insert(pin.clone(), writer.add_var(VarType::Real, 64, &name, None)?);
        }
    }
    writer.upscope()?;
    writer.enddefinitions()?;

    let scale = u64::from(opts.timescale_ns);
    let mut last: BTreeMap<String, Value> = BTreeMap::new();
    let mut last_uv: BTreeMap<String, i64> = BTreeMap::new();
    let mut t_written: Option<u64> = None;
    let mut non_logic: BTreeMap<String, u64> = BTreeMap::new();
    let mut analog_dropped: BTreeMap<String, u64> = BTreeMap::new();
    let mut zero_width: BTreeMap<String, u64> = BTreeMap::new();
    let mut last_change_t: BTreeMap<String, u64> = BTreeMap::new();
    let mut truncated = 0u64;
    let mut negative = 0u64;

    for ev in events {
        let pin = ev.channel().to_string();
        let raw_t = ev.observe.t;
        if raw_t < 0 {
            negative += 1;
        }
        let t_ns = raw_t.max(0) as u64;
        if t_ns % scale != 0 {
            truncated += 1;
        }
        let t = t_ns / scale;
        let mut stamp = |w: &mut vcd::Writer<BufWriter<File>>| -> Result<(), CaptureError> {
            if t_written != Some(t) {
                w.timestamp(t)?;
                t_written = Some(t);
            }
            Ok(())
        };

        if !is_scalar_state(&ev.observe.value) && ev.observe.uv.is_none() {
            *non_logic.entry(pin.clone()).or_default() += 1;
        }
        let val = vcd_scalar(&ev.observe.value);
        let write_logic = !(ev.observe.uv.is_some() && !is_scalar_state(&ev.observe.value));
        if write_logic && last.get(&pin) != Some(&val) {
            if let Some(code) = ids.get(&pin) {
                stamp(&mut writer)?;
                writer.change_scalar(*code, val)?;
                report.records += 1;
                if last_change_t.get(&pin) == Some(&t) {
                    *zero_width.entry(pin.clone()).or_default() += 1;
                }
                last_change_t.insert(pin.clone(), t);
                last.insert(pin.clone(), val);
            }
        }
        if let Some(uv) = ev.observe.uv {
            match real_ids.get(&pin) {
                Some(code) if last_uv.get(&pin) != Some(&uv.get()) => {
                    stamp(&mut writer)?;
                    writer.change_real(*code, uv.get() as f64 / 1e6)?;
                    report.records += 1;
                    last_uv.insert(pin.clone(), uv.get());
                }
                Some(_) => {}
                None => *analog_dropped.entry(pin.clone()).or_default() += 1,
            }
        }
    }
    writer.flush()?;

    for (pin, n) in &non_logic {
        report.add(
            LossKind::NonLogicValue,
            Some(pin),
            *n,
            "values that are not a logic level written as x",
        );
    }
    for (pin, n) in &analog_dropped {
        report.add(
            LossKind::AnalogDropped,
            Some(pin),
            *n,
            "voltages not written (analog output off)",
        );
    }
    for (pin, n) in &zero_width {
        report.add(
            LossKind::SameBinEdges,
            Some(pin),
            *n,
            "several changes at one VCD timestamp; readers keep only the last",
        );
    }
    report.add(
        LossKind::Resampled,
        None,
        truncated,
        format!(
            "event times truncated to the {} ns timescale",
            opts.timescale_ns
        ),
    );
    report.add(
        LossKind::Resampled,
        None,
        negative,
        "negative event times written as 0",
    );
    let extra = events
        .iter()
        .filter(|e| {
            let o = &e.observe;
            o.cause.is_some()
                || o.contention
                || o.direction.is_some()
                || o.function.is_some()
                || o.fault.is_some()
                || !o.adc.is_empty()
                || e.wall_ns.is_some()
        })
        .count() as u64;
    report.add(
        LossKind::FieldsDropped,
        None,
        extra,
        "cause, contention, direction, function, fault, adc and wall time are not in VCD",
    );
    Ok(report)
}

fn timescale_ns(ts: Option<(u32, TimescaleUnit)>) -> Result<f64, CaptureError> {
    let (n, unit) = ts.unwrap_or((1, TimescaleUnit::NS));
    let unit_ns = match unit {
        TimescaleUnit::S => 1e9,
        TimescaleUnit::MS => 1e6,
        TimescaleUnit::US => 1e3,
        TimescaleUnit::NS => 1.0,
        TimescaleUnit::PS => 1e-3,
        TimescaleUnit::FS => 1e-6,
    };
    Ok(f64::from(n) * unit_ns)
}

fn collect_vars(items: &[ScopeItem], out: &mut Vec<vcd::Var>) {
    for item in items {
        match item {
            ScopeItem::Var(v) => out.push(v.clone()),
            ScopeItem::Scope(s) => collect_vars(&s.items, out),
            _ => {}
        }
    }
}

fn read_event(t: i64, channel: &str, value: &str, uv: Option<i64>) -> CaptureEvent {
    CaptureEvent::from_observe(Observe {
        seq: 0,
        t,
        id: channel.to_string(),
        value: value.to_string(),
        net: None,
        pad: None,
        uv: uv.map(Microvolts),
        direction: None,
        function: None,
        cause: None,
        contention: false,
        fault: None,
        adc: vec![],
    })
}

/// Read a VCD file into capture events.
///
/// 1-bit variables become logic events (`low`, `high`, `float`, `x`);
/// `real` variables named `<channel>.V` become voltage events on
/// `<channel>` with value `analog`. Vectors and strings are refused with
/// `CaptureError::Unsupported`. Times are converted to nanoseconds.
pub fn read_vcd(path: impl AsRef<Path>) -> Result<Vec<CaptureEvent>, CaptureError> {
    let mut parser = vcd::Parser::new(BufReader::new(File::open(path)?));
    let header = parser.parse_header()?;
    let scale = timescale_ns(header.timescale)?;
    let mut vars = Vec::new();
    collect_vars(&header.items, &mut vars);
    let names: BTreeMap<IdCode, (String, VarType, u32)> = vars
        .into_iter()
        .map(|v| (v.code, (v.reference, v.var_type, v.size)))
        .collect();

    let mut events = Vec::new();
    let mut t: i64 = 0;
    let mut seq: i64 = 0;
    for cmd in parser {
        let mut push = |ev: CaptureEvent| {
            let mut ev = ev;
            ev.observe.seq = seq;
            seq += 1;
            events.push(ev);
        };
        match cmd? {
            Command::Timestamp(ts) => t = (ts as f64 * scale).round() as i64,
            Command::ChangeScalar(id, v) => {
                let Some((name, _, _)) = names.get(&id) else {
                    continue;
                };
                let value = match v {
                    Value::V0 => "low",
                    Value::V1 => "high",
                    Value::Z => "float",
                    Value::X => "x",
                };
                push(read_event(t, name, value, None));
            }
            Command::ChangeReal(id, v) => {
                let Some((name, _, _)) = names.get(&id) else {
                    continue;
                };
                let channel = name.strip_suffix(VCD_ANALOG_SUFFIX).unwrap_or(name);
                push(read_event(
                    t,
                    channel,
                    "analog",
                    Some((v * 1e6).round() as i64),
                ));
            }
            Command::ChangeVector(id, _) | Command::ChangeString(id, _) => {
                let name = names.get(&id).map(|n| n.0.as_str()).unwrap_or("?");
                return Err(CaptureError::Unsupported(format!(
                    "VCD variable {name} is a vector or string; only 1-bit and real variables are read"
                )));
            }
            _ => {}
        }
    }
    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signal::tests::obs;
    use crate::Signal;

    fn tmp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("qsi-vcd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    fn with_uv(mut e: CaptureEvent, uv: i64) -> CaptureEvent {
        e.observe.uv = Some(Microvolts(uv));
        e
    }

    #[test]
    fn round_trip_digital_and_analog() {
        let events = vec![
            obs(0, "PA0", "low"),
            obs(0, "PB1", "float"),
            with_uv(obs(0, "ADC1", "analog"), 1_234_567),
            obs(1_000, "PA0", "high"),
            obs(1_500, "PB1", "high"),
            with_uv(obs(2_000, "ADC1", "analog"), 2_500_000),
            obs(3_000, "PA0", "low"),
            with_uv(obs(3_000, "LED", "high"), 3_300_000),
        ];
        let p = tmp("rt.vcd");
        let r = write_vcd(&p, &events, &VcdOptions::default()).unwrap();
        assert!(r.is_lossless(), "{r}");
        let back = read_vcd(&p).unwrap();

        for pin in ["PA0", "PB1"] {
            assert_eq!(
                Signal::from_events(&back, pin).edges,
                Signal::from_events(&events, pin).edges,
                "{pin}"
            );
        }
        let pb1: Vec<_> = back.iter().filter(|e| e.channel() == "PB1").collect();
        assert_eq!(pb1[0].observe.value, "float");
        let adc: Vec<(i64, i64)> = back
            .iter()
            .filter(|e| e.channel() == "ADC1" && e.observe.uv.is_some())
            .map(|e| (e.observe.t, e.observe.uv.unwrap().get()))
            .collect();
        assert_eq!(adc, vec![(0, 1_234_567), (2_000, 2_500_000)]);
        // A net with a voltage keeps both its logic state and its voltage.
        assert!(back
            .iter()
            .any(|e| e.channel() == "LED" && e.observe.value == "high"));
        assert!(back
            .iter()
            .any(|e| e.channel() == "LED" && e.observe.uv == Some(Microvolts(3_300_000))));
    }

    #[test]
    fn analog_off_and_coarse_timescale_are_reported() {
        let events = vec![
            obs(0, "PA0", "low"),
            obs(1_500, "PA0", "high"),
            obs(1_700, "PA0", "low"),
            with_uv(obs(2_000, "ADC1", "analog"), 1_000_000),
            obs(2_100, "PA0", "weird"),
        ];
        let p = tmp("lossy.vcd");
        let r = write_vcd(
            &p,
            &events,
            &VcdOptions {
                timescale_ns: 1_000,
                analog: false,
            },
        )
        .unwrap();
        assert_eq!(r.count(LossKind::AnalogDropped), 1);
        assert_eq!(r.count(LossKind::NonLogicValue), 1);
        assert_eq!(r.count(LossKind::SameBinEdges), 1);
        assert_eq!(r.count(LossKind::Resampled), 3);
        let back = read_vcd(&p).unwrap();
        // 1 us timescale: times come back in nanoseconds on the grid.
        assert!(back.iter().all(|e| e.observe.t % 1_000 == 0));
    }
}
