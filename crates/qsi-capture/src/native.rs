// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

//! Native `.qsi` recording: a JSON header line plus the raw event JSONL.
//! Standard interchange formats remain mandatory for ordinary analysis.

use crate::{CaptureError, CaptureEvent, ExportReport};
use qsi_protocol::AdcReading;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

pub const QSI_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NativeHeader {
    pub qsi: u32,
    pub map_hash: Option<String>,
    pub session: Option<String>,
    pub board: Option<String>,
    pub soc: Option<String>,
    pub firmware: Option<String>,
}

impl Default for NativeHeader {
    fn default() -> Self {
        Self {
            qsi: QSI_VERSION,
            map_hash: None,
            session: None,
            board: None,
            soc: None,
            firmware: None,
        }
    }
}

/// ADC readings as JSON, shared by the JSONL and native writers.
pub(crate) fn adc_json(adc: &[AdcReading]) -> serde_json::Value {
    serde_json::Value::Array(
        adc.iter()
            .map(|a| {
                json!({
                    "input": a.input,
                    "code": a.code,
                    "bits": a.bits,
                    "vref_uv": a.vref_uv,
                    "undefined": a.undefined,
                })
            })
            .collect(),
    )
}

/// Native `.qsi` writer. Every OBSERVE field is kept.
pub struct NativeWriter {
    out: BufWriter<File>,
    records: u64,
}

impl NativeWriter {
    pub fn create(path: impl AsRef<Path>, header: &NativeHeader) -> Result<Self, CaptureError> {
        let mut out = BufWriter::new(File::create(path)?);
        let mut h = serde_json::to_value(header)?;
        h.as_object_mut()
            .unwrap()
            .insert("format".into(), json!("qsi"));
        serde_json::to_writer(&mut out, &h)?;
        out.write_all(b"\n")?;
        Ok(Self { out, records: 0 })
    }

    pub fn write_event(&mut self, event: &CaptureEvent) -> Result<(), CaptureError> {
        let o = &event.observe;
        let rec = json!({
            "t": o.t,
            "seq": o.seq,
            "id": o.id,
            "value": o.value,
            "net": o.net,
            "pad": o.pad,
            "uv": o.uv.map(|v| v.get()),
            "cause": o.cause,
            "contention": o.contention,
            "direction": o.direction,
            "function": o.function,
            "fault": o.fault,
            "adc": adc_json(&o.adc),
            "wall_ns": event.wall_ns,
        });
        self.records += 1;
        serde_json::to_writer(&mut self.out, &rec)?;
        self.out.write_all(b"\n")?;
        Ok(())
    }

    /// What was written. The native format is lossless.
    pub fn report(&self) -> ExportReport {
        let mut r = ExportReport::new("qsi");
        r.records = self.records;
        r
    }

    pub fn flush(&mut self) -> Result<(), CaptureError> {
        self.out.flush()?;
        Ok(())
    }
}
