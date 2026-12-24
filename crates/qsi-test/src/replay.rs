// e200 fork only. Not an upstream QEMU file.

//! Trace replay: a recorded or computed trace drives board signals as a
//! plant, scheduled in virtual time.
//!
//! Inputs, by extension:
//!
//! | Format | Shape |
//! | --- | --- |
//! | `.csv` | wide (a time column, one column per channel) or the event CSV `qemu-sil capture` writes (`simulation_time_ns,pin,signal_type,value,unit`) |
//! | `.jsonl`, `.json` | one object per line: an event (`pin`/`id`, `value`, `uv`, `simulation_time_ns`/`t`) or a wide record (a time key plus one key per channel) |
//! | `.qsi` | native capture: header line, then `t`, `id`, `pad`, `value`, `uv` records |
//! | `.vcd` | scalar wires (`0`, `1`, `z` releases, `x` is a missing sample) and `real` variables; vectors are refused |
//! | `.h5`, `.hdf5` | HDF5 capture: each `/signals` group uses its own `t_ns` and `y`; `source` matches `ready_name` or the sanitized group |
//!
//! The mapping file (`--map`):
//!
//! ```yaml
//! time_column: time      # wide CSV/JSONL; default: t_ns, time_ns, simulation_time_ns, t or time
//! time_unit: s           # of that column: s, ms, us, ns (default ns)
//! start: 0ms             # trace time that plays at the offset (default: first sample)
//! end: 2s                # trace time after which nothing plays
//! offset: 10ms           # virtual time from the start of the replay to start
//! repeat: 3              # play the trace this many times...
//! period: 500ms          # ...this far apart (default: the trace's length)
//! interpolation: linear  # or zoh; --interpolation overrides
//! step: 1ms              # spacing of linear points (default: the quantum)
//! release_at_end: true   # let go of every mapped signal at the end (default)
//! channels:
//!   - source: throttle   # column, pin, or VCD variable (scope.name or name)
//!     pin: net:ADC1_AN6
//!     kind: analog       # analog, digital or raw; default from the samples
//!     unit: V            # of the scaled value: V (default), mV, uV
//!     scale: 0.5         # value * scale + offset
//!     offset: 0.1
//!     time_offset: -2ms  # shifts this channel only
//!     missing: hold      # hold (default), interpolate, release or error
//!   - source: brake
//!     pin: J1-4
//!     kind: digital
//!     threshold: 0.5     # numeric samples above it are high
//!     invert: false
//! ```
//!
//! Digital channels are never interpolated: each change plays at its
//! own timestamp (edge preservation). Analog channels play each sample
//! (`zoh`) or a straight line between samples on a `step` grid that
//! includes every original sample (`linear`). A missing sample (an empty
//! cell, `nan`, `null`, VCD `x`) is held over, bridged, played as a
//! release, or refused, as `missing` says; with `hold` no line is drawn
//! across the gap.

use crate::exec::{ExecError, Lockstep, Op};
use qsi_client::DigitalState;
use qsi_protocol::{parse_duration_ns, Microvolts};
use serde::Deserialize;
use serde_json::Value as Json;
use std::collections::BTreeMap;
use std::io::BufRead;
use std::path::Path;
use thiserror::Error;

/// Why a replay cannot be built or run.
#[derive(Debug, Error)]
pub enum ReplayError {
    /// Reading a file.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The mapping file.
    #[error(transparent)]
    Yaml(#[from] serde_yaml::Error),
    /// A trace or mapping value that does not make sense.
    #[error("{0}")]
    Invalid(String),
    /// Running in lockstep.
    #[error(transparent)]
    Exec(#[from] ExecError),
}

fn invalid(msg: impl Into<String>) -> ReplayError {
    ReplayError::Invalid(msg.into())
}

/// How analog samples are joined.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Interpolation {
    /// Straight lines on a grid.
    Linear,
    /// Each sample held until the next (zero-order hold).
    Zoh,
}

impl Interpolation {
    /// `linear` or `zoh`.
    ///
    /// # Errors
    ///
    /// Anything else.
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "linear" => Ok(Self::Linear),
            "zoh" => Ok(Self::Zoh),
            other => Err(format!("interpolation is linear or zoh, not {other}")),
        }
    }
}

/// What a missing sample does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MissingPolicy {
    /// The last value stays; no line across the gap.
    #[default]
    Hold,
    /// The neighbours are joined across the gap (linear only).
    Interpolate,
    /// The signal is let go until the next sample.
    Release,
    /// The trace is refused.
    Error,
}

/// What a mapped signal is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelKind {
    /// Voltages.
    Analog,
    /// Levels.
    Digital,
    /// Integer part values, such as potentiometer travel 0 to 4095.
    Raw,
}

/// One trace channel onto one signal.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelMap {
    /// Trace channel.
    pub source: String,
    /// Board signal.
    pub pin: String,
    /// Default: digital when every sample is a level.
    #[serde(default)]
    pub kind: Option<ChannelKind>,
    /// Unit of `value * scale + offset` for analog: V, mV, uV.
    #[serde(default)]
    pub unit: Option<String>,
    /// Multiplier.
    #[serde(default)]
    pub scale: Option<f64>,
    /// Added after scaling.
    #[serde(default)]
    pub offset: Option<f64>,
    /// Shift of this channel, may be negative (`-2ms`).
    #[serde(default)]
    pub time_offset: Option<String>,
    /// Overrides the mapping's interpolation for this channel.
    #[serde(default)]
    pub interpolation: Option<Interpolation>,
    /// Missing samples.
    #[serde(default)]
    pub missing: Option<MissingPolicy>,
    /// Digital from numbers: above this is high. Default 0.5.
    #[serde(default)]
    pub threshold: Option<f64>,
    /// Digital: swap high and low.
    #[serde(default)]
    pub invert: bool,
}

/// The `--map` file.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayMapping {
    /// Time column of a wide trace.
    #[serde(default)]
    pub time_column: Option<String>,
    /// Unit of the time column.
    #[serde(default)]
    pub time_unit: Option<String>,
    /// Trace time that plays at `offset`.
    #[serde(default)]
    pub start: Option<String>,
    /// Trace time after which nothing plays.
    #[serde(default)]
    pub end: Option<String>,
    /// Virtual time from the start of the replay.
    #[serde(default)]
    pub offset: Option<String>,
    /// Number of plays.
    #[serde(default)]
    pub repeat: Option<u32>,
    /// Distance between plays.
    #[serde(default)]
    pub period: Option<String>,
    /// Default interpolation.
    #[serde(default)]
    pub interpolation: Option<Interpolation>,
    /// Spacing of linear points.
    #[serde(default)]
    pub step: Option<String>,
    /// Let go of every mapped signal at the end.
    #[serde(default)]
    pub release_at_end: Option<bool>,
    /// The channels.
    pub channels: Vec<ChannelMap>,
}

impl ReplayMapping {
    /// Read a mapping file.
    ///
    /// # Errors
    ///
    /// I/O or YAML.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ReplayError> {
        let m: Self = serde_yaml::from_str(&std::fs::read_to_string(path)?)?;
        if m.channels.is_empty() {
            return Err(invalid("the mapping has no channels"));
        }
        Ok(m)
    }
}

/// One trace sample.
#[derive(Clone, Debug, PartialEq)]
pub enum Sample {
    /// Digital level.
    Level(bool),
    /// A number, in the trace's own unit (volts for capture files).
    Number(f64),
    /// The source let go (`z`, `float`).
    Release,
    /// No value at this time.
    Missing,
}

/// A trace: samples per channel, in trace nanoseconds, in time order.
#[derive(Clone, Debug, Default)]
pub struct Trace {
    /// Channel name to samples.
    pub channels: BTreeMap<String, Vec<(i64, Sample)>>,
}

impl Trace {
    fn push(&mut self, ch: &str, t: i64, s: Sample) {
        self.channels
            .entry(ch.to_string())
            .or_default()
            .push((t, s));
    }

    fn finish(mut self) -> Self {
        for v in self.channels.values_mut() {
            v.sort_by_key(|(t, _)| *t);
        }
        self
    }
}

fn sample_from_text(s: &str) -> Sample {
    let t = s.trim();
    match t.to_ascii_lowercase().as_str() {
        "" | "nan" | "na" | "null" | "none" | "-" | "x" => Sample::Missing,
        "high" | "on" | "true" => Sample::Level(true),
        "low" | "off" | "false" => Sample::Level(false),
        "z" | "float" | "release" | "hiz" | "hi-z" => Sample::Release,
        _ => match t.parse::<f64>() {
            Ok(v) if v.is_finite() => Sample::Number(v),
            _ => Sample::Missing,
        },
    }
}

fn sample_from_json(v: &Json) -> Sample {
    match v {
        Json::Null => Sample::Missing,
        Json::Bool(b) => Sample::Level(*b),
        Json::Number(n) => n
            .as_f64()
            .filter(|x| x.is_finite())
            .map(Sample::Number)
            .unwrap_or(Sample::Missing),
        Json::String(s) => sample_from_text(s),
        _ => Sample::Missing,
    }
}

/// A 0 or 1 recorded for a digital signal is a level.
fn logic(s: Sample) -> Sample {
    match s {
        Sample::Number(v) if v.to_bits() == 0f64.to_bits() => Sample::Level(false),
        Sample::Number(v) if v.to_bits() == 1f64.to_bits() => Sample::Level(true),
        other => other,
    }
}

fn time_scale(unit: &str) -> Result<f64, ReplayError> {
    Ok(match unit {
        "s" => 1e9,
        "ms" => 1e6,
        "us" | "µs" => 1e3,
        "ns" => 1.0,
        other => {
            return Err(invalid(format!(
                "time_unit is s, ms, us or ns, not {other}"
            )))
        }
    })
}

fn to_ns(v: f64, scale: f64, what: &str) -> Result<i64, ReplayError> {
    let ns = (v * scale).round();
    if !ns.is_finite() || ns.abs() > 9.0e18 {
        return Err(invalid(format!(
            "{what}: time {v} does not fit in nanoseconds"
        )));
    }
    Ok(ns as i64)
}

const TIME_KEYS: [&str; 6] = [
    "t_ns",
    "time_ns",
    "simulation_time_ns",
    "t",
    "time",
    "timestamp",
];

/// Load a trace by extension.
///
/// # Errors
///
/// I/O, a malformed file, a time that is not a number.
pub fn load_trace(path: impl AsRef<Path>, map: &ReplayMapping) -> Result<Trace, ReplayError> {
    let path = path.as_ref();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let scale = time_scale(map.time_unit.as_deref().unwrap_or("ns"))?;
    if ext == "h5" || ext == "hdf5" {
        return Ok(read_hdf5(path)?.finish());
    }
    let file = std::fs::File::open(path)?;
    let reader = std::io::BufReader::new(file);
    let trace = match ext.as_str() {
        "csv" => read_csv(reader, map.time_column.as_deref(), scale)?,
        "jsonl" | "json" | "qsi" => read_jsonl(reader, map.time_column.as_deref(), scale)?,
        "vcd" => read_vcd(reader)?,
        other => {
            return Err(invalid(format!(
                "{}: replay reads .csv, .jsonl, .qsi, .vcd, .h5 and .hdf5, not .{other}",
                path.display()
            )))
        }
    };
    Ok(trace.finish())
}

/// Read an HDF5 capture. Each signal is a channel named by `ready_name`
/// and by the sanitized group, using that signal's own times.
///
/// Implements: SRS089
///
/// # Errors
///
/// The file is not a capture this reader wrote, or a dataset is missing.
pub fn read_hdf5(path: impl AsRef<Path>) -> Result<Trace, ReplayError> {
    let cap = qsi_capture::read_hdf5(path.as_ref()).map_err(|e| invalid(e.to_string()))?;
    let mut trace = Trace::default();
    for sig in cap.signals {
        if sig.t_ns.len() != sig.y.len() {
            return Err(invalid(format!(
                "{}: t_ns and y lengths differ",
                sig.ready_name
            )));
        }
        for (t, y) in sig.t_ns.iter().zip(sig.y.iter()) {
            let sample = hdf5_sample(&sig.kind, &sig.unit, *y);
            trace.push(&sig.ready_name, *t, sample.clone());
            if sig.group != sig.ready_name {
                trace.push(&sig.group, *t, sample.clone());
            }
            if let Some((_, short)) = sig.ready_name.rsplit_once(':') {
                if short != sig.ready_name && short != sig.group {
                    trace.push(short, *t, sample);
                }
            }
        }
    }
    Ok(trace)
}

fn hdf5_sample(kind: &str, unit: &str, y: f64) -> Sample {
    if !y.is_finite() {
        return Sample::Missing;
    }
    match kind {
        "digital" => {
            if y.to_bits() == 0f64.to_bits() {
                Sample::Level(false)
            } else if y.to_bits() == 1f64.to_bits() {
                Sample::Level(true)
            } else {
                Sample::Number(y)
            }
        }
        "analog" => match unit {
            "uV" => Sample::Number(y / 1e6),
            "mV" => Sample::Number(y / 1e3),
            _ => Sample::Number(y),
        },
        _ => Sample::Number(y),
    }
}

/// Read a CSV trace (wide or capture event CSV).
///
/// # Errors
///
/// A row without a numeric time, CSV syntax.
pub fn read_csv(
    reader: impl std::io::Read,
    time_column: Option<&str>,
    scale: f64,
) -> Result<Trace, ReplayError> {
    let mut rdr = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .from_reader(reader);
    let headers: Vec<String> = rdr
        .headers()
        .map_err(|e| invalid(format!("CSV header: {e}")))?
        .iter()
        .map(str::to_string)
        .collect();
    let col = |name: &str| headers.iter().position(|h| h == name);
    let mut trace = Trace::default();
    let event_csv =
        col("pin").is_some() && col("value").is_some() && col("simulation_time_ns").is_some();
    if event_csv && time_column.is_none() {
        let (ti, pi, vi) = (
            col("simulation_time_ns").unwrap_or(0),
            col("pin").unwrap_or(0),
            col("value").unwrap_or(0),
        );
        let (ki, ui) = (col("signal_type"), col("unit"));
        for (n, rec) in rdr.records().enumerate() {
            let rec = rec.map_err(|e| invalid(format!("CSV row {}: {e}", n + 2)))?;
            let t: i64 = rec
                .get(ti)
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| invalid(format!("CSV row {}: bad time", n + 2)))?;
            let pin = rec.get(pi).unwrap_or("");
            let raw = rec.get(vi).unwrap_or("");
            let analog = ki.and_then(|k| rec.get(k)) == Some("analog");
            let s = if analog {
                let unit = ui.and_then(|u| rec.get(u)).unwrap_or("uV");
                match (sample_from_text(raw), unit) {
                    (Sample::Number(v), "uV") => Sample::Number(v / 1e6),
                    (Sample::Number(v), "mV") => Sample::Number(v / 1e3),
                    (s, _) => s,
                }
            } else {
                logic(sample_from_text(raw))
            };
            trace.push(pin, t, s);
        }
        return Ok(trace);
    }
    let ti = match time_column {
        Some(c) => col(c).ok_or_else(|| invalid(format!("CSV has no time column {c}")))?,
        None => TIME_KEYS
            .iter()
            .find_map(|k| col(k))
            .ok_or_else(|| invalid("CSV has no time column; set time_column"))?,
    };
    for (n, rec) in rdr.records().enumerate() {
        let rec = rec.map_err(|e| invalid(format!("CSV row {}: {e}", n + 2)))?;
        let tv: f64 = rec
            .get(ti)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| invalid(format!("CSV row {}: time is not a number", n + 2)))?;
        let t = to_ns(tv, scale, &format!("CSV row {}", n + 2))?;
        for (i, h) in headers.iter().enumerate() {
            if i != ti {
                trace.push(h, t, sample_from_text(rec.get(i).unwrap_or("")));
            }
        }
    }
    Ok(trace)
}

/// Read JSON Lines: capture events, `.qsi` records or wide records.
///
/// # Errors
///
/// A line that is not a JSON object, a record without a time.
pub fn read_jsonl(
    reader: impl BufRead,
    time_column: Option<&str>,
    scale: f64,
) -> Result<Trace, ReplayError> {
    let mut trace = Trace::default();
    for (n, line) in reader.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let v: Json =
            serde_json::from_str(&line).map_err(|e| invalid(format!("line {}: {e}", n + 1)))?;
        let obj = v
            .as_object()
            .ok_or_else(|| invalid(format!("line {}: not a JSON object", n + 1)))?;
        if n == 0 && obj.get("format").and_then(Json::as_str) == Some("qsi") {
            continue;
        }
        let event =
            obj.contains_key("value") && (obj.contains_key("pin") || obj.contains_key("id"));
        if event && time_column.is_none() {
            let t = obj
                .get("simulation_time_ns")
                .or_else(|| obj.get("t"))
                .and_then(Json::as_i64)
                .ok_or_else(|| invalid(format!("line {}: event without t", n + 1)))?;
            let ch = obj
                .get("pin")
                .or_else(|| obj.get("pad").filter(|p| !p.is_null()))
                .or_else(|| obj.get("id"))
                .and_then(Json::as_str)
                .unwrap_or("");
            let s = match obj.get("uv").and_then(Json::as_f64) {
                Some(uv) => Sample::Number(uv / 1e6),
                None => logic(sample_from_json(&obj["value"])),
            };
            trace.push(ch, t, s);
            continue;
        }
        let key = match time_column {
            Some(c) => c,
            None => TIME_KEYS
                .iter()
                .copied()
                .find(|k| obj.contains_key(*k))
                .ok_or_else(|| invalid(format!("line {}: no time key; set time_column", n + 1)))?,
        };
        let tv = obj
            .get(key)
            .and_then(Json::as_f64)
            .ok_or_else(|| invalid(format!("line {}: {key} is not a number", n + 1)))?;
        let t = to_ns(tv, scale, &format!("line {}", n + 1))?;
        for (k, val) in obj {
            if k != key {
                trace.push(k, t, sample_from_json(val));
            }
        }
    }
    Ok(trace)
}

/// Read the scalar and real variables of a VCD file. Each variable is
/// listed as `scope.sub.name` and, when unambiguous, as `name`.
///
/// # Errors
///
/// VCD syntax, a timescale finer than 1 ns that does not divide evenly.
pub fn read_vcd(reader: impl BufRead) -> Result<Trace, ReplayError> {
    let mut parser = vcd::Parser::new(reader);
    let header = parser.parse_header()?;
    let (mult, div): (i128, i128) = match header.timescale {
        None => (1, 1),
        Some((n, unit)) => {
            let n = i128::from(n);
            match unit {
                vcd::TimescaleUnit::S => (n * 1_000_000_000, 1),
                vcd::TimescaleUnit::MS => (n * 1_000_000, 1),
                vcd::TimescaleUnit::US => (n * 1_000, 1),
                vcd::TimescaleUnit::NS => (n, 1),
                vcd::TimescaleUnit::PS => (n, 1_000),
                vcd::TimescaleUnit::FS => (n, 1_000_000),
            }
        }
    };
    let mut names: BTreeMap<vcd::IdCode, Vec<String>> = BTreeMap::new();
    let mut kinds: BTreeMap<vcd::IdCode, u32> = BTreeMap::new();
    let mut short: BTreeMap<String, usize> = BTreeMap::new();
    fn walk(
        items: &[vcd::ScopeItem],
        path: &str,
        names: &mut BTreeMap<vcd::IdCode, Vec<String>>,
        kinds: &mut BTreeMap<vcd::IdCode, u32>,
        short: &mut BTreeMap<String, usize>,
    ) {
        for item in items {
            match item {
                vcd::ScopeItem::Scope(s) => {
                    let p = if path.is_empty() {
                        s.identifier.clone()
                    } else {
                        format!("{path}.{}", s.identifier)
                    };
                    walk(&s.items, &p, names, kinds, short);
                }
                vcd::ScopeItem::Var(v) => {
                    let full = if path.is_empty() {
                        v.reference.clone()
                    } else {
                        format!("{path}.{}", v.reference)
                    };
                    names.entry(v.code).or_default().push(full);
                    *short.entry(v.reference.clone()).or_default() += 1;
                    names.entry(v.code).or_default().push(v.reference.clone());
                    kinds.insert(v.code, v.size);
                }
                _ => {}
            }
        }
    }
    walk(&header.items, "", &mut names, &mut kinds, &mut short);
    // A bare name shared by two variables is not offered.
    for list in names.values_mut() {
        let full = list[0].clone();
        list.retain(|n| *n == full || short.get(n) == Some(&1));
        list.dedup();
    }
    let mut trace = Trace::default();
    let mut now: i64 = 0;
    for cmd in parser {
        let cmd = cmd?;
        match cmd {
            vcd::Command::Timestamp(t) => {
                let ns = i128::from(t) * mult;
                if ns % div != 0 {
                    return Err(invalid(format!(
                        "VCD time {t} is not a whole nanosecond in this timescale"
                    )));
                }
                now = i64::try_from(ns / div)
                    .map_err(|_| invalid("VCD time does not fit in nanoseconds"))?;
            }
            vcd::Command::ChangeScalar(code, v) => {
                let s = match v {
                    vcd::Value::V0 => Sample::Level(false),
                    vcd::Value::V1 => Sample::Level(true),
                    vcd::Value::Z => Sample::Release,
                    vcd::Value::X => Sample::Missing,
                };
                for n in names.get(&code).into_iter().flatten() {
                    trace.push(n, now, s.clone());
                }
            }
            vcd::Command::ChangeReal(code, v) => {
                for n in names.get(&code).into_iter().flatten() {
                    trace.push(n, now, Sample::Number(v));
                }
            }
            vcd::Command::ChangeVector(code, _) => {
                let width = kinds.get(&code).copied().unwrap_or(0);
                for n in names.get(&code).into_iter().flatten() {
                    // Recorded as missing so a mapping of it is refused below.
                    trace.push(&format!("{n}#vector{width}"), now, Sample::Missing);
                }
            }
            _ => {}
        }
    }
    Ok(trace)
}

/// Ops in virtual time from the start of the replay.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReplaySchedule {
    /// (offset from the replay start, op), in order.
    pub ops: Vec<(i64, Op)>,
    /// Where the last play ends.
    pub end_ns: i64,
}

fn signed_duration(field: &str, s: &str) -> Result<i64, ReplayError> {
    let t = s.trim();
    let (neg, body) = match t.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, t),
    };
    let ns = parse_duration_ns(body).map_err(|e| invalid(format!("{field}: {e}")))?;
    Ok(if neg { -ns } else { ns })
}

fn duration(field: &str, s: &Option<String>) -> Result<Option<i64>, ReplayError> {
    s.as_deref()
        .map(|v| parse_duration_ns(v).map_err(|e| invalid(format!("{field}: {e}"))))
        .transpose()
}

#[derive(Clone, Debug, PartialEq)]
enum Point {
    Uv(i64),
    Level(bool),
    Raw(i64),
    Release,
    /// A gap: no line is drawn across it.
    Break,
}

/// Build the schedule. `interpolation` (from the command line) overrides
/// the mapping; `default_step_ns` is the linear spacing when the mapping
/// gives none.
///
/// # Errors
///
/// A source the trace does not have, a value that does not fit its kind,
/// a missing sample under `missing: error`, a repeat with no length.
pub fn build_schedule(
    trace: &Trace,
    map: &ReplayMapping,
    interpolation: Option<Interpolation>,
    default_step_ns: i64,
) -> Result<ReplaySchedule, ReplayError> {
    let step = duration("step", &map.step)?.unwrap_or(default_step_ns);
    if step <= 0 {
        return Err(invalid("step is not positive"));
    }
    let start_cut = duration("start", &map.start)?;
    let end_cut = duration("end", &map.end)?;
    let offset = duration("offset", &map.offset)?.unwrap_or(0);
    let repeat = map.repeat.unwrap_or(1);
    if repeat == 0 {
        return Err(invalid("repeat is at least 1"));
    }
    let mut seen_pins: Vec<&str> = Vec::new();
    let mut sources: Vec<(&ChannelMap, &Vec<(i64, Sample)>)> = Vec::new();
    for c in &map.channels {
        if seen_pins.contains(&c.pin.as_str()) {
            return Err(invalid(format!("{} is mapped twice", c.pin)));
        }
        seen_pins.push(&c.pin);
        let samples = trace.channels.get(&c.source).ok_or_else(|| {
            let vec = trace
                .channels
                .keys()
                .find(|k| k.starts_with(&format!("{}#vector", c.source)));
            match vec {
                Some(_) => invalid(format!(
                    "{}: a VCD vector; replay plays scalar and real variables only",
                    c.source
                )),
                None => invalid(format!(
                    "the trace has no channel {}; it has {}",
                    c.source,
                    trace
                        .channels
                        .keys()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                )),
            }
        })?;
        sources.push((c, samples));
    }
    let first = sources
        .iter()
        .filter_map(|(_, s)| s.first().map(|x| x.0))
        .min()
        .unwrap_or(0);
    let t_ref = start_cut.unwrap_or(first);

    let mut base: Vec<(i64, usize, Op)> = Vec::new();
    let mut span: i64 = 0;
    for (ci, (c, samples)) in sources.iter().enumerate() {
        let shift = match &c.time_offset {
            Some(s) => signed_duration(&format!("{}.time_offset", c.source), s)?,
            None => 0,
        };
        let kind = c.kind.unwrap_or_else(|| {
            if samples.iter().all(|(_, s)| !matches!(s, Sample::Number(_))) {
                ChannelKind::Digital
            } else {
                ChannelKind::Analog
            }
        });
        let missing = c.missing.unwrap_or_default();
        let interp = interpolation
            .or(c.interpolation)
            .or(map.interpolation)
            .unwrap_or(Interpolation::Zoh);
        let scale = c.scale.unwrap_or(1.0);
        let off = c.offset.unwrap_or(0.0);
        let unit = if kind == ChannelKind::Raw {
            1.0
        } else {
            match c.unit.as_deref().unwrap_or("V") {
                "V" => 1e6,
                "mV" => 1e3,
                "uV" => 1.0,
                other => {
                    return Err(invalid(format!(
                        "{}: unit is V, mV or uV, not {other}",
                        c.source
                    )))
                }
            }
        };
        let mut points: Vec<(i64, Point)> = Vec::new();
        for (t, s) in samples.iter() {
            if start_cut.is_some_and(|c| *t < c) || end_cut.is_some_and(|c| *t > c) {
                continue;
            }
            let rel = t - t_ref + shift;
            let p = match (s, kind) {
                (Sample::Missing, _) => match missing {
                    MissingPolicy::Hold => Point::Break,
                    MissingPolicy::Interpolate => continue,
                    MissingPolicy::Release => Point::Release,
                    MissingPolicy::Error => {
                        return Err(invalid(format!(
                            "{}: missing sample at {t} ns (missing: error)",
                            c.source
                        )))
                    }
                },
                (Sample::Release, _) => Point::Release,
                (Sample::Level(b), ChannelKind::Digital) => Point::Level(*b ^ c.invert),
                (Sample::Number(x), ChannelKind::Digital) => {
                    Point::Level(((x * scale + off) > c.threshold.unwrap_or(0.5)) ^ c.invert)
                }
                (Sample::Number(x), ChannelKind::Analog) => {
                    let uv = ((x * scale + off) * unit).round();
                    if !uv.is_finite() || uv.abs() > 1e15 {
                        return Err(invalid(format!(
                            "{}: {x} does not scale to a voltage",
                            c.source
                        )));
                    }
                    Point::Uv(uv as i64)
                }
                (Sample::Number(x), ChannelKind::Raw) => {
                    let v = (x * scale + off).round();
                    if !v.is_finite() || v.abs() > 1e15 {
                        return Err(invalid(format!(
                            "{}: {x} does not scale to a raw integer",
                            c.source
                        )));
                    }
                    let raw = v as i64;
                    if c.pin == "part:RV1" && !(0..=4095).contains(&raw) {
                        return Err(invalid(format!(
                            "{}: raw value {raw} is outside 0 to 4095",
                            c.pin
                        )));
                    }
                    Point::Raw(raw)
                }
                (Sample::Level(b), ChannelKind::Raw) => Point::Raw(i64::from(*b)),
                (Sample::Level(_), ChannelKind::Analog) => {
                    return Err(invalid(format!(
                        "{}: a digital level at {t} ns in an analog channel",
                        c.source
                    )))
                }
            };
            if rel < 0 {
                return Err(invalid(format!(
                    "{}: sample at {t} ns plays before the replay starts; raise offset or start",
                    c.source
                )));
            }
            points.push((rel, p));
        }
        if let Some(last) = points.last() {
            span = span.max(last.0);
        }
        for (t, op) in channel_ops(&c.pin, &points, kind, interp, step) {
            base.push((t, ci, op));
        }
    }

    let period = match duration("period", &map.period)? {
        Some(p) if p > 0 => p,
        Some(_) => return Err(invalid("period is not positive")),
        None if repeat > 1 && span == 0 => {
            return Err(invalid("repeat needs a period: the trace has no length"))
        }
        None => span,
    };
    let mut ops: Vec<(i64, usize, usize, Op)> = Vec::new();
    for k in 0..repeat {
        let shift = offset + i64::from(k) * period;
        for (n, (t, ci, op)) in base.iter().enumerate() {
            if repeat > 1 && *t > period {
                continue;
            }
            ops.push((shift + t, k as usize, n * sources.len() + ci, op.clone()));
        }
    }
    ops.sort_by_key(|(t, k, n, _)| (*t, *k, *n));
    // A play longer than the period is cut at the next play.
    let last_len = if repeat > 1 { span.min(period) } else { span };
    let end_ns = offset + (i64::from(repeat) - 1) * period + last_len;
    let mut ops: Vec<(i64, Op)> = ops.into_iter().map(|(t, _, _, op)| (t, op)).collect();
    if map.release_at_end.unwrap_or(true) {
        for c in &map.channels {
            ops.push((end_ns, Op::Release { pin: c.pin.clone() }));
        }
    }
    Ok(ReplaySchedule { ops, end_ns })
}

/// Ops of one channel, from points in time order.
fn channel_ops(
    pin: &str,
    points: &[(i64, Point)],
    kind: ChannelKind,
    interp: Interpolation,
    step: i64,
) -> Vec<(i64, Op)> {
    let mut out: Vec<(i64, Op)> = Vec::new();
    let mut last: Option<Point> = None;
    let mut emit = |t: i64, p: Point, out: &mut Vec<(i64, Op)>| {
        if last.as_ref() == Some(&p) {
            return;
        }
        let op = match &p {
            Point::Uv(uv) => Op::Analog {
                pin: pin.into(),
                uv: Microvolts(*uv),
            },
            // A button takes DRIVE value 1 (pressed) or 0, not a level.
            Point::Level(b) if pin.starts_with("part:") => Op::Raw {
                pin: pin.into(),
                value: i64::from(*b),
            },
            Point::Level(b) => Op::Digital {
                pin: pin.into(),
                state: if *b {
                    DigitalState::High
                } else {
                    DigitalState::Low
                },
            },
            Point::Raw(value) => Op::Raw {
                pin: pin.into(),
                value: *value,
            },
            Point::Release => Op::Release { pin: pin.into() },
            Point::Break => return,
        };
        // Same time twice: the later sample wins.
        if out.last().is_some_and(|(lt, _)| *lt == t) {
            out.pop();
        }
        out.push((t, op));
        last = Some(p);
    };
    let mut prev: Option<(i64, i64)> = None;
    for (t, p) in points {
        match p {
            Point::Uv(uv) => {
                if let (Interpolation::Linear, ChannelKind::Analog, Some((t0, v0))) =
                    (interp, kind, prev)
                {
                    let mut g = t0 + step;
                    while g < *t {
                        let v = v0 as f64 + (*uv - v0) as f64 * (g - t0) as f64 / (*t - t0) as f64;
                        emit(g, Point::Uv(v.round() as i64), &mut out);
                        g += step;
                    }
                }
                emit(*t, Point::Uv(*uv), &mut out);
                prev = Some((*t, *uv));
            }
            Point::Raw(raw) => {
                if let (Interpolation::Linear, ChannelKind::Raw, Some((t0, v0))) =
                    (interp, kind, prev)
                {
                    let mut g = t0 + step;
                    while g < *t {
                        let v = v0 as f64 + (*raw - v0) as f64 * (g - t0) as f64 / (*t - t0) as f64;
                        emit(g, Point::Raw(v.round() as i64), &mut out);
                        g += step;
                    }
                }
                emit(*t, Point::Raw(*raw), &mut out);
                prev = Some((*t, *raw));
            }
            Point::Break => prev = None,
            other => {
                emit(*t, other.clone(), &mut out);
                prev = None;
            }
        }
    }
    out
}

/// What a replay did.
#[derive(Clone, Debug)]
pub struct ReplayReport {
    /// Virtual time the replay started.
    pub t0: i64,
    /// Virtual time it ended.
    pub end: i64,
    /// Ops sent.
    pub ops: usize,
}

/// Play `schedule` from now, then run `tail_ns` more.
///
/// # Errors
///
/// A refusal (a voltage outside the supply, an unknown signal) or the
/// connection.
pub async fn run_replay(
    ls: &mut Lockstep<'_>,
    schedule: &ReplaySchedule,
    tail_ns: i64,
) -> Result<ReplayReport, ReplayError> {
    let t0 = ls.now();
    let timeline: Vec<(i64, Op)> = schedule
        .ops
        .iter()
        .map(|(t, op)| (t0 + t, op.clone()))
        .collect();
    let end = t0 + schedule.end_ns + tail_ns.max(0);
    ls.run_timeline(&timeline, end).await?;
    Ok(ReplayReport {
        t0,
        end,
        ops: timeline.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mapping(yaml: &str) -> ReplayMapping {
        serde_yaml::from_str(yaml).unwrap()
    }

    fn analog(ops: &[(i64, Op)]) -> Vec<(i64, i64)> {
        ops.iter()
            .filter_map(|(t, op)| match op {
                Op::Analog { uv, .. } => Some((*t, uv.get())),
                _ => None,
            })
            .collect()
    }

    const CSV: &str = "time,throttle,brake\n0,1.0,0\n0.010,2.0,0\n0.020,,1\n0.030,1.0,1\n";

    #[test]
    fn linear_and_zoh_from_a_wide_csv() {
        let trace = read_csv(CSV.as_bytes(), None, 1e9).unwrap().finish();
        let m = mapping(
            "time_unit: s\nrelease_at_end: false\nchannels:\n  - {source: throttle, pin: net:ADC1_AN6, missing: interpolate}\n",
        );
        let zoh = build_schedule(&trace, &m, Some(Interpolation::Zoh), 5_000_000).unwrap();
        assert_eq!(
            analog(&zoh.ops),
            vec![
                (0, 1_000_000),
                (10_000_000, 2_000_000),
                (30_000_000, 1_000_000)
            ]
        );
        let lin = build_schedule(&trace, &m, Some(Interpolation::Linear), 5_000_000).unwrap();
        // 5 ms grid plus every original sample; 20 ms is bridged.
        assert_eq!(
            analog(&lin.ops),
            vec![
                (0, 1_000_000),
                (5_000_000, 1_500_000),
                (10_000_000, 2_000_000),
                (15_000_000, 1_750_000),
                (20_000_000, 1_500_000),
                (25_000_000, 1_250_000),
                (30_000_000, 1_000_000),
            ]
        );
        assert_eq!(lin.end_ns, 30_000_000);
    }

    #[test]
    fn missing_samples_hold_release_or_refuse() {
        let trace = read_csv(CSV.as_bytes(), None, 1e9).unwrap().finish();
        let with = |policy: &str| {
            mapping(&format!(
                "release_at_end: false\nchannels:\n  - {{source: throttle, pin: P, missing: {policy}}}\n"
            ))
        };
        // hold: no line across the gap at 20 ms: 2 V holds until 30 ms.
        let hold = build_schedule(
            &trace,
            &with("hold"),
            Some(Interpolation::Linear),
            5_000_000,
        )
        .unwrap();
        assert_eq!(
            analog(&hold.ops),
            vec![
                (0, 1_000_000),
                (5_000_000, 1_500_000),
                (10_000_000, 2_000_000),
                (30_000_000, 1_000_000)
            ]
        );
        let rel = build_schedule(&trace, &with("release"), Some(Interpolation::Zoh), 1).unwrap();
        assert!(rel
            .ops
            .contains(&(20_000_000, Op::Release { pin: "P".into() })));
        assert!(build_schedule(&trace, &with("error"), None, 1)
            .unwrap_err()
            .to_string()
            .contains("missing sample at 20000000"));
    }

    #[test]
    fn digital_edges_keep_their_timestamps() {
        let trace = read_csv(CSV.as_bytes(), None, 1e9).unwrap().finish();
        let m = mapping("channels:\n  - {source: brake, pin: J1-4, kind: digital}\n");
        let s = build_schedule(&trace, &m, Some(Interpolation::Linear), 1_000).unwrap();
        assert_eq!(
            s.ops,
            vec![
                (
                    0,
                    Op::Digital {
                        pin: "J1-4".into(),
                        state: DigitalState::Low
                    }
                ),
                (
                    20_000_000,
                    Op::Digital {
                        pin: "J1-4".into(),
                        state: DigitalState::High
                    }
                ),
                (30_000_000, Op::Release { pin: "J1-4".into() }),
            ]
        );
    }

    #[test]
    fn buttons_get_raw_values() {
        let trace = read_csv(CSV.as_bytes(), None, 1e9).unwrap().finish();
        let m = mapping(
            "release_at_end: false\nchannels:\n  - {source: brake, pin: part:SW1, kind: digital}\n",
        );
        let s = build_schedule(&trace, &m, None, 1).unwrap();
        assert_eq!(
            s.ops,
            vec![
                (
                    0,
                    Op::Raw {
                        pin: "part:SW1".into(),
                        value: 0
                    }
                ),
                (
                    20_000_000,
                    Op::Raw {
                        pin: "part:SW1".into(),
                        value: 1
                    }
                ),
            ]
        );
    }

    #[test]
    fn scaling_offsets_and_repetition() {
        let trace = read_csv(CSV.as_bytes(), None, 1e9).unwrap().finish();
        let m = mapping(
            "offset: 1ms\nrepeat: 2\nperiod: 40ms\nrelease_at_end: false\nchannels:\n  - {source: throttle, pin: P, scale: 500, unit: mV, time_offset: 2ms}\n",
        );
        let s = build_schedule(&trace, &m, None, 1).unwrap();
        // 1.0 * 500 mV and 2.0 * 500 mV, shifted 1 ms + 2 ms, played twice
        // 40 ms apart; the gap at 20 ms holds.
        assert_eq!(
            analog(&s.ops),
            vec![
                (3_000_000, 500_000),
                (13_000_000, 1_000_000),
                (33_000_000, 500_000),
                (43_000_000, 500_000),
                (53_000_000, 1_000_000),
                (73_000_000, 500_000),
            ]
        );
        assert_eq!(s.end_ns, 1_000_000 + 40_000_000 + 32_000_000);
        let neg = mapping("channels:\n  - {source: throttle, pin: P, time_offset: -1ms}\n");
        assert!(build_schedule(&trace, &neg, None, 1)
            .unwrap_err()
            .to_string()
            .contains("before the replay starts"));
    }

    #[test]
    fn capture_jsonl_qsi_and_event_csv() {
        let jsonl = r#"{"simulation_time_ns":100,"seq":1,"pin":"PA3","id":"net:PA3","value":"high","signal_type":"digital"}
{"simulation_time_ns":200,"seq":2,"pin":"ADC1_AN6","id":"net:ADC1_AN6","value":"between","uv":1650000,"signal_type":"analog"}
{"simulation_time_ns":300,"seq":3,"pin":"PA3","id":"net:PA3","value":"low","signal_type":"digital"}
"#;
        let t = read_jsonl(jsonl.as_bytes(), None, 1.0).unwrap().finish();
        assert_eq!(
            t.channels["PA3"],
            vec![(100, Sample::Level(true)), (300, Sample::Level(false))]
        );
        assert_eq!(t.channels["ADC1_AN6"], vec![(200, Sample::Number(1.65))]);

        let qsi = r#"{"qsi":1,"format":"qsi","map_hash":null}
{"t":5,"seq":0,"id":"net:PA3","value":"float","net":"PA3","pad":"PA3","uv":null}
"#;
        let t = read_jsonl(qsi.as_bytes(), None, 1.0).unwrap();
        assert_eq!(t.channels["PA3"], vec![(5, Sample::Release)]);

        let wide = "{\"t\": 0.5, \"a\": 1.5, \"b\": null}\n";
        let t = read_jsonl(wide.as_bytes(), None, 1e3).unwrap();
        assert_eq!(t.channels["a"], vec![(500, Sample::Number(1.5))]);
        assert_eq!(t.channels["b"], vec![(500, Sample::Missing)]);

        let csv = "simulation_time_ns,pin,signal_type,value,unit\n10,PA3,digital,1,logic\n20,AN6,analog,2500000,uV\n";
        let t = read_csv(csv.as_bytes(), None, 1.0).unwrap();
        assert_eq!(t.channels["PA3"], vec![(10, Sample::Level(true))]);
        assert_eq!(t.channels["AN6"], vec![(20, Sample::Number(2.5))]);
    }

    #[test]
    fn vcd_scalars_reals_and_vectors() {
        let vcd = "$timescale 1 us $end\n$scope module qsi $end\n$var wire 1 ! PA3 $end\n$var real 64 \" AN6 $end\n$var wire 8 # bus $end\n$upscope $end\n$enddefinitions $end\n#0\n0!\nr1.5 \"\nb00000001 #\n#10\n1!\n#20\nz!\n#30\nx!\n";
        let t = read_vcd(vcd.as_bytes()).unwrap().finish();
        assert_eq!(
            t.channels["qsi.PA3"],
            vec![
                (0, Sample::Level(false)),
                (10_000, Sample::Level(true)),
                (20_000, Sample::Release),
                (30_000, Sample::Missing)
            ]
        );
        assert_eq!(t.channels["PA3"], t.channels["qsi.PA3"]);
        assert_eq!(t.channels["AN6"], vec![(0, Sample::Number(1.5))]);
        let m = mapping("channels:\n  - {source: bus, pin: P}\n");
        assert!(build_schedule(&t, &m, None, 1)
            .unwrap_err()
            .to_string()
            .contains("vector"));
        let m = mapping("channels:\n  - {source: nope, pin: P}\n");
        assert!(build_schedule(&t, &m, None, 1)
            .unwrap_err()
            .to_string()
            .contains("no channel nope"));
    }

    fn hdf5_ev(t: i64, id: &str, value: &str, uv: Option<i64>) -> qsi_capture::CaptureEvent {
        qsi_capture::CaptureEvent::from_observe(qsi_protocol::Observe {
            seq: 0,
            t,
            id: id.into(),
            value: value.into(),
            net: id.strip_prefix("net:").map(str::to_string),
            pad: None,
            uv: uv.map(qsi_protocol::Microvolts),
            direction: None,
            function: None,
            cause: None,
            contention: false,
            fault: None,
            adc: vec![],
        })
    }

    /// Verifies: SRS089
    /// Verifies: STD089
    #[test]
    fn hdf5_replay_matches_csv_schedule() {
        let dir = std::env::temp_dir().join(format!("qsi-replay-h5-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let events = vec![
            hdf5_ev(0, "net:LED_RED", "low", None),
            hdf5_ev(10_000_000, "net:ADC1_AN6", "between", Some(1_650_000)),
            hdf5_ev(20_000_000, "net:LED_RED", "high", None),
        ];
        let h5 = dir.join("cap.h5");
        let csv = dir.join("cap.csv");
        qsi_capture::write_hdf5(&h5, &events, &qsi_capture::Hdf5Options::default()).unwrap();
        qsi_capture::write_event_csv(&csv, &events).unwrap();
        let map_h5 = mapping(
            "release_at_end: false\nchannels:\n  - {source: net:LED_RED, pin: net:LED_RED, kind: digital}\n  - {source: ADC1_AN6, pin: net:ADC1_AN6, kind: analog, unit: V}\n",
        );
        let map_csv = mapping(
            "release_at_end: false\nchannels:\n  - {source: net:LED_RED, pin: net:LED_RED, kind: digital}\n  - {source: net:ADC1_AN6, pin: net:ADC1_AN6, kind: analog, unit: V}\n",
        );
        let from_h5 = build_schedule(&load_trace(&h5, &map_h5).unwrap(), &map_h5, None, 1).unwrap();
        let from_csv =
            build_schedule(&load_trace(&csv, &map_csv).unwrap(), &map_csv, None, 1).unwrap();
        assert_eq!(from_h5.ops, from_csv.ops);
        let grouped = mapping(
            "release_at_end: false\nchannels:\n  - {source: net_LED_RED, pin: net:LED_RED, kind: digital}\n",
        );
        let g = build_schedule(&load_trace(&h5, &grouped).unwrap(), &grouped, None, 1).unwrap();
        assert!(g.ops.iter().any(|(_, op)| matches!(op, Op::Digital { .. })));
    }

    /// Verifies: SRS090
    /// Verifies: STD090
    #[test]
    fn raw_pot_range_is_checked() {
        let csv = "simulation_time_ns,RV1\n0,0\n1000000,2048\n2000000,4095\n";
        let trace = read_csv(csv.as_bytes(), None, 1.0).unwrap().finish();
        let m = mapping(
            "release_at_end: false\nchannels:\n  - {source: RV1, pin: part:RV1, kind: raw}\n",
        );
        let s = build_schedule(&trace, &m, None, 1).unwrap();
        assert_eq!(
            s.ops,
            vec![
                (
                    0,
                    Op::Raw {
                        pin: "part:RV1".into(),
                        value: 0
                    }
                ),
                (
                    1_000_000,
                    Op::Raw {
                        pin: "part:RV1".into(),
                        value: 2048
                    }
                ),
                (
                    2_000_000,
                    Op::Raw {
                        pin: "part:RV1".into(),
                        value: 4095
                    }
                ),
            ]
        );
        let bad = "simulation_time_ns,RV1\n0,4096\n";
        let trace = read_csv(bad.as_bytes(), None, 1.0).unwrap().finish();
        let err = build_schedule(&trace, &m, None, 1).unwrap_err().to_string();
        assert!(err.contains("part:RV1"));
        assert!(err.contains("4096"));
        let bad = "simulation_time_ns,RV1\n0,-1\n";
        let trace = read_csv(bad.as_bytes(), None, 1.0).unwrap().finish();
        let err = build_schedule(&trace, &m, None, 1).unwrap_err().to_string();
        assert!(err.contains("part:RV1"));
        assert!(err.contains("-1"));
    }
}
