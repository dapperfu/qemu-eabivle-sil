// e200 fork only. Not an upstream QEMU file.

use crate::{vcd_scalar, CaptureError, CaptureEvent, ExportReport, LossKind};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use vcd::{TimescaleUnit, Value};

#[derive(Clone, Debug)]
pub struct VcdOptions {
    pub timescale_ns: u32,
}

impl Default for VcdOptions {
    fn default() -> Self {
        Self { timescale_ns: 1 }
    }
}

pub fn write_vcd(
    path: impl AsRef<Path>,
    events: &[CaptureEvent],
    opts: &VcdOptions,
) -> Result<ExportReport, CaptureError> {
    let mut report = ExportReport::new("vcd");
    let mut analog: BTreeMap<String, u64> = BTreeMap::new();
    let pins: BTreeSet<String> = events.iter().map(|e| e.channel().to_string()).collect();
    let file = BufWriter::new(File::create(path)?);
    let mut writer = vcd::Writer::new(file);
    writer.timescale(opts.timescale_ns, TimescaleUnit::NS)?;
    writer.add_module("qsi")?;
    let mut ids: BTreeMap<String, vcd::IdCode> = BTreeMap::new();
    for pin in &pins {
        let id = writer.add_wire(1, pin)?;
        ids.insert(pin.clone(), id);
    }
    writer.upscope()?;
    writer.enddefinitions()?;

    let mut last: BTreeMap<String, Value> = BTreeMap::new();
    let mut t_written: Option<u64> = None;
    for ev in events {
        if ev.observe.uv.is_some() {
            *analog.entry(ev.channel().to_string()).or_default() += 1;
            continue;
        }
        let pin = ev.channel().to_string();
        let Some(code) = ids.get(&pin) else {
            continue;
        };
        let val = vcd_scalar(&ev.observe.value);
        if last.get(&pin) == Some(&val) {
            continue;
        }
        let t = (ev.observe.t.max(0) as u64) / u64::from(opts.timescale_ns.max(1));
        if t_written != Some(t) {
            writer.timestamp(t)?;
            t_written = Some(t);
        }
        writer.change_scalar(*code, val)?;
        report.records += 1;
        last.insert(pin, val);
    }
    for (pin, n) in &analog {
        report.add(
            LossKind::AnalogDropped,
            Some(pin),
            *n,
            "events with a voltage are not written to VCD",
        );
    }
    Ok(report)
}
