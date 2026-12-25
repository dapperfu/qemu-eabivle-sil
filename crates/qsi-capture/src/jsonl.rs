// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

use crate::{CaptureError, CaptureEvent, ExportReport};
use serde_json::json;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

/// JSON Lines capture writer. Every OBSERVE field is kept, so the
/// report is lossless.
pub struct JsonlWriter {
    out: BufWriter<File>,
    records: u64,
}

impl JsonlWriter {
    pub fn create(path: impl AsRef<Path>) -> Result<Self, CaptureError> {
        Ok(Self {
            out: BufWriter::new(File::create(path)?),
            records: 0,
        })
    }

    pub fn write_raw(&mut self, value: &serde_json::Value) -> Result<(), CaptureError> {
        serde_json::to_writer(&mut self.out, value)?;
        self.out.write_all(b"\n")?;
        Ok(())
    }

    pub fn write_event(&mut self, event: &CaptureEvent) -> Result<(), CaptureError> {
        let o = &event.observe;
        let mut rec = json!({
            "simulation_time_ns": o.t,
            "seq": o.seq,
            "pin": o.pin_name(),
            "id": o.id,
            "value": o.value,
        });
        if let Some(net) = &o.net {
            rec["net"] = json!(net);
        }
        if let Some(uv) = o.uv {
            rec["uv"] = json!(uv.get());
        }
        // Digital pads stay digital even when the board also reports µV.
        if crate::logic_level(&o.value).is_some() || o.uv.is_none() {
            rec["signal_type"] = json!("digital");
        } else {
            rec["signal_type"] = json!("analog");
        }
        if let Some(wall) = event.wall_ns {
            rec["wall_ns"] = json!(wall);
        }
        rec["contention"] = json!(o.contention);
        for (key, val) in [
            ("cause", &o.cause),
            ("direction", &o.direction),
            ("function", &o.function),
            ("fault", &o.fault),
        ] {
            if let Some(v) = val {
                rec[key] = json!(v);
            }
        }
        if let Some(pad) = &o.pad {
            rec["pad"] = json!(pad);
        }
        if !o.adc.is_empty() {
            rec["adc"] = crate::native::adc_json(&o.adc);
        }
        self.records += 1;
        self.write_raw(&rec)
    }

    /// What was written. JSONL holds every field, so nothing is lost.
    pub fn report(&self) -> ExportReport {
        let mut r = ExportReport::new("jsonl");
        r.records = self.records;
        r
    }

    pub fn flush(&mut self) -> Result<(), CaptureError> {
        self.out.flush()?;
        Ok(())
    }
}
