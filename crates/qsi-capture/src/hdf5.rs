// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

//! HDF5 capture interchange for Python (h5py) and MATLAB (h5read).
//!
//! Each file stores a shared time vector and, for every signal, its own
//! time vector and values. Native mode keeps OBSERVE timestamps; uniform
//! mode holds the last value on a fixed grid.

use crate::{logic_level, CaptureError, CaptureEvent, ExportReport, LossKind, NativeHeader};
use hdf5_reader::Hdf5File;
use hdf5_writer::{AttributeBuilder, DatasetBuilder, Hdf5Builder};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Write;
use std::path::Path;

/// How sample times are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hdf5TimeMode {
    /// Each signal keeps its OBSERVE timestamps.
    Native,
    /// Every signal is held on one sample grid.
    Uniform,
}

/// Options for [`write_hdf5`].
#[derive(Clone, Debug, Default)]
pub struct Hdf5Options {
    /// Uniform grid spacing in nanoseconds. `None` keeps native times.
    pub interval_ns: Option<i64>,
    /// Recorded when the grid came from a sample rate.
    pub sample_rate_hz: Option<u64>,
    /// Board identity written as root attributes (SRS041).
    pub header: NativeHeader,
    /// Board revision, when known.
    pub rev: Option<String>,
    /// Lockstep quantum, when known.
    pub quantum_ns: Option<i64>,
}

/// One signal read back from an HDF5 capture.
#[derive(Clone, Debug, PartialEq)]
pub struct Hdf5Signal {
    /// Sanitized group name under `/signals`.
    pub group: String,
    /// READY name stored in the `ready_name` attribute.
    pub ready_name: String,
    /// `digital`, `analog` or `raw`.
    pub kind: String,
    /// `logic`, `uV`, `V` or `raw`.
    pub unit: String,
    /// Sample times in seconds.
    pub t: Vec<f64>,
    /// Sample times in virtual nanoseconds.
    pub t_ns: Vec<i64>,
    /// Sample values.
    pub y: Vec<f64>,
}

/// A capture read from HDF5.
#[derive(Clone, Debug, PartialEq)]
pub struct Hdf5Capture {
    /// Shared times in seconds.
    pub t: Vec<f64>,
    /// Shared times in virtual nanoseconds.
    pub t_ns: Vec<i64>,
    /// `native` or `uniform`.
    pub time_mode: String,
    /// Sample rate when `time_mode` is `uniform`.
    pub sample_rate_hz: Option<f64>,
    /// Signals keyed by READY name.
    pub signals: Vec<Hdf5Signal>,
}

/// Replace characters that MATLAB and HDF5 path names cannot hold.
pub fn sanitize_group(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        out.push('_');
    }
    if out.as_bytes()[0].is_ascii_digit() {
        out.insert(0, '_');
    }
    out
}

fn ns_to_s(t_ns: i64) -> f64 {
    t_ns as f64 / 1_000_000_000.0
}

fn hdf5_err(e: impl std::fmt::Display) -> CaptureError {
    CaptureError::Format(e.to_string())
}

fn ready_name(ev: &CaptureEvent) -> String {
    ev.observe.id.clone()
}

fn sample_of(ev: &CaptureEvent) -> (f64, &'static str, &'static str) {
    if let Some(uv) = ev.observe.uv {
        (uv.get() as f64, "analog", "uV")
    } else if let Some(level) = logic_level(&ev.observe.value) {
        (if level { 1.0 } else { 0.0 }, "digital", "logic")
    } else if let Ok(v) = ev.observe.value.parse::<f64>() {
        (v, "raw", "raw")
    } else {
        (f64::NAN, "digital", "logic")
    }
}

struct Channel {
    ready_name: String,
    kind: String,
    unit: String,
    t_ns: Vec<i64>,
    y: Vec<f64>,
}

fn native_channels(events: &[CaptureEvent]) -> (BTreeMap<String, Channel>, u64) {
    let mut channels: BTreeMap<String, Channel> = BTreeMap::new();
    let mut non_logic = 0u64;
    for ev in events {
        let name = ready_name(ev);
        let (y, kind, unit) = sample_of(ev);
        if y.is_nan() {
            non_logic += 1;
            continue;
        }
        let ch = channels.entry(name.clone()).or_insert_with(|| Channel {
            ready_name: name,
            kind: kind.into(),
            unit: unit.into(),
            t_ns: Vec::new(),
            y: Vec::new(),
        });
        if kind == "analog" {
            ch.kind = "analog".into();
            ch.unit = "uV".into();
        }
        ch.t_ns.push(ev.observe.t);
        ch.y.push(y);
    }
    (channels, non_logic)
}

fn resample_channel(
    ch: &Channel,
    grid: &[i64],
    report: &mut ExportReport,
    interval_ns: i64,
) -> Channel {
    let mut y = Vec::with_capacity(grid.len());
    let mut i = 0usize;
    let mut last = ch.y.first().copied().unwrap_or(0.0);
    let mut hidden = 0u64;
    let mut off_grid = 0u64;
    for &t in grid {
        let mut seen = false;
        while i < ch.t_ns.len() && ch.t_ns[i] <= t {
            if seen {
                hidden += 1;
            }
            if ch.t_ns[i] != t {
                off_grid += 1;
            }
            last = ch.y[i];
            seen = true;
            i += 1;
        }
        y.push(last);
    }
    report.add(
        LossKind::SameBinEdges,
        Some(&ch.ready_name),
        hidden,
        format!("changes overwritten by a later change within one {interval_ns} ns interval"),
    );
    report.add(
        LossKind::Resampled,
        Some(&ch.ready_name),
        off_grid,
        format!("event times moved to the next {interval_ns} ns grid point"),
    );
    Channel {
        ready_name: ch.ready_name.clone(),
        kind: ch.kind.clone(),
        unit: ch.unit.clone(),
        t_ns: grid.to_vec(),
        y,
    }
}

fn uniform_grid(events: &[CaptureEvent], interval_ns: i64) -> Result<Vec<i64>, CaptureError> {
    if interval_ns <= 0 {
        return Err(CaptureError::Format(
            "HDF5 resampling interval must be positive".into(),
        ));
    }
    if events.is_empty() {
        return Ok(Vec::new());
    }
    let t0 = events.iter().map(|e| e.observe.t).min().unwrap_or(0);
    let t1 = events.iter().map(|e| e.observe.t).max().unwrap_or(t0);
    let mut grid = Vec::new();
    let mut t = t0;
    loop {
        grid.push(t);
        let next = t.saturating_add(interval_ns);
        if t >= t1 || next == t {
            break;
        }
        t = next;
    }
    Ok(grid)
}

fn unique_groups(names: &[String]) -> BTreeMap<String, String> {
    let mut used: BTreeSet<String> = BTreeSet::new();
    let mut map = BTreeMap::new();
    for name in names {
        let mut group = sanitize_group(name);
        let base = group.clone();
        let mut n = 2u32;
        while !used.insert(group.clone()) {
            group = format!("{base}_{n}");
            n += 1;
        }
        map.insert(name.clone(), group);
    }
    map
}

fn add_f64(builder: Hdf5Builder, path: &str, values: &[f64]) -> Result<Hdf5Builder, CaptureError> {
    let ds =
        DatasetBuilder::typed_data(path, vec![values.len() as u64], values).map_err(hdf5_err)?;
    Ok(builder.dataset(ds))
}

fn add_i64(builder: Hdf5Builder, path: &str, values: &[i64]) -> Result<Hdf5Builder, CaptureError> {
    let ds =
        DatasetBuilder::typed_data(path, vec![values.len() as u64], values).map_err(hdf5_err)?;
    Ok(builder.dataset(ds))
}

/// Write `events` as HDF5.
///
/// Purpose: Give Python and MATLAB a capture with a time vector on every signal.
/// Rationale: HDF5 is the interchange both h5py and MATLAB h5read already open.
/// Assumptions: Event times are virtual nanoseconds from the SIL bridge.
/// Constraints: Pure-Rust writer; no libhdf5. Group names cannot contain ':'.
/// Reference: Req: SRS086, plans/20261224_175323_hdf5-signal-log-csv-inject.md
/// Reference: Req: SRS087, plans/20261224_175323_hdf5-signal-log-csv-inject.md
// Implements: SRS086
// Implements: SRS087
// Implements: SRS041
pub fn write_hdf5(
    path: impl AsRef<Path>,
    events: &[CaptureEvent],
    opts: &Hdf5Options,
) -> Result<ExportReport, CaptureError> {
    let mut report = ExportReport::new("hdf5");
    let (native, non_logic) = native_channels(events);
    report.add(
        LossKind::NonLogicValue,
        None,
        non_logic,
        "events whose value is not a logic level, voltage or number were dropped",
    );

    let (mode, sample_rate_hz, channels, shared_ns) = if let Some(interval) = opts.interval_ns {
        let grid = uniform_grid(events, interval)?;
        let mut resampled = BTreeMap::new();
        for (name, ch) in &native {
            resampled.insert(
                name.clone(),
                resample_channel(ch, &grid, &mut report, interval),
            );
        }
        let hz = opts.sample_rate_hz.map(|h| h as f64).or_else(|| {
            if interval > 0 {
                Some(1_000_000_000.0 / interval as f64)
            } else {
                None
            }
        });
        (Hdf5TimeMode::Uniform, hz, resampled, grid)
    } else {
        let mut union: BTreeSet<i64> = BTreeSet::new();
        for ch in native.values() {
            union.extend(ch.t_ns.iter().copied());
        }
        (
            Hdf5TimeMode::Native,
            None,
            native,
            union.into_iter().collect(),
        )
    };

    let shared_s: Vec<f64> = shared_ns.iter().copied().map(ns_to_s).collect();
    let names: Vec<String> = channels.keys().cloned().collect();
    let groups = unique_groups(&names);

    let mut builder = Hdf5Builder::new()
        .attribute(AttributeBuilder::fixed_string("time_unit", "s"))
        .attribute(AttributeBuilder::fixed_string(
            "time_mode",
            match mode {
                Hdf5TimeMode::Native => "native",
                Hdf5TimeMode::Uniform => "uniform",
            },
        ));
    if let Some(board) = &opts.header.board {
        builder = builder.attribute(AttributeBuilder::fixed_string("board", board));
    }
    if let Some(rev) = &opts.rev {
        builder = builder.attribute(AttributeBuilder::fixed_string("rev", rev));
    }
    if let Some(soc) = &opts.header.soc {
        builder = builder.attribute(AttributeBuilder::fixed_string("soc", soc));
    }
    if let Some(hash) = &opts.header.map_hash {
        builder = builder.attribute(AttributeBuilder::fixed_string("map_hash", hash));
    }
    if let Some(hz) = sample_rate_hz {
        builder =
            builder.attribute(AttributeBuilder::scalar("sample_rate_hz", hz).map_err(hdf5_err)?);
    }
    if let Some(q) = opts.quantum_ns {
        builder = builder.attribute(AttributeBuilder::scalar("quantum_ns", q).map_err(hdf5_err)?);
    }

    builder = add_f64(builder, "t", &shared_s)?;
    builder = add_i64(builder, "t_ns", &shared_ns)?;

    for (name, ch) in &channels {
        let group = groups
            .get(name)
            .cloned()
            .unwrap_or_else(|| sanitize_group(name));
        let t_s: Vec<f64> = ch.t_ns.iter().copied().map(ns_to_s).collect();
        builder = add_f64(builder, &format!("signals/{group}/t"), &t_s)?;
        builder = add_i64(builder, &format!("signals/{group}/t_ns"), &ch.t_ns)?;
        let y_ds = DatasetBuilder::typed_data(
            format!("signals/{group}/y"),
            vec![ch.y.len() as u64],
            &ch.y,
        )
        .map_err(hdf5_err)?
        .attribute(AttributeBuilder::fixed_string("ready_name", &ch.ready_name))
        .attribute(AttributeBuilder::fixed_string("kind", &ch.kind))
        .attribute(AttributeBuilder::fixed_string("unit", &ch.unit));
        builder = builder.dataset(y_ds);
        builder = builder
            .group_attribute(
                format!("signals/{group}"),
                AttributeBuilder::fixed_string("ready_name", &ch.ready_name),
            )
            .group_attribute(
                format!("signals/{group}"),
                AttributeBuilder::fixed_string("kind", &ch.kind),
            )
            .group_attribute(
                format!("signals/{group}"),
                AttributeBuilder::fixed_string("unit", &ch.unit),
            );
        report.records += ch.y.len() as u64;
    }

    let plan = builder.into_plan().map_err(hdf5_err)?;
    let bytes = plan.encode(Default::default()).map_err(hdf5_err)?;
    let mut file = File::create(path)?;
    file.write_all(&bytes)?;
    file.flush()?;
    Ok(report)
}

fn read_f64(file: &Hdf5File, path: &str) -> Result<Vec<f64>, CaptureError> {
    let ds = file.dataset(path).map_err(hdf5_err)?;
    let n = ds.num_elements().map_err(hdf5_err)? as usize;
    let mut buf = vec![0.0f64; n];
    ds.read_into(&mut buf).map_err(hdf5_err)?;
    Ok(buf)
}

fn read_i64(file: &Hdf5File, path: &str) -> Result<Vec<i64>, CaptureError> {
    let ds = file.dataset(path).map_err(hdf5_err)?;
    let n = ds.num_elements().map_err(hdf5_err)? as usize;
    let mut buf = vec![0i64; n];
    ds.read_into(&mut buf).map_err(hdf5_err)?;
    Ok(buf)
}

fn attr_string(group: &hdf5_reader::group::Group, name: &str) -> Result<String, CaptureError> {
    group
        .attribute(name)
        .map_err(hdf5_err)?
        .read_string()
        .map_err(hdf5_err)
}

/// Read an HDF5 capture written by [`write_hdf5`].
///
/// Purpose: Replay and tests need the per-signal time and value vectors back.
/// Reference: Req: SRS086, plans/20261224_175323_hdf5-signal-log-csv-inject.md
/// Reference: Req: SRS089, plans/20261224_175323_hdf5-signal-log-csv-inject.md
// Implements: SRS086
pub fn read_hdf5(path: impl AsRef<Path>) -> Result<Hdf5Capture, CaptureError> {
    let file = Hdf5File::open(path.as_ref()).map_err(hdf5_err)?;
    let root = file.root_group().map_err(hdf5_err)?;
    let time_mode = root
        .attribute("time_mode")
        .ok()
        .and_then(|a| a.read_string().ok())
        .unwrap_or_else(|| "native".into());
    let sample_rate_hz = root
        .attribute("sample_rate_hz")
        .ok()
        .and_then(|a| a.read_as_f64().ok());
    let t = read_f64(&file, "/t")?;
    let t_ns = read_i64(&file, "/t_ns")?;
    let mut signals = Vec::new();
    if let Ok(signals_group) = file.group("/signals") {
        let (groups, _) = signals_group.members().map_err(hdf5_err)?;
        for g in groups {
            let group = g.name().to_string();
            let ready_name = attr_string(&g, "ready_name").unwrap_or_else(|_| group.clone());
            let kind = attr_string(&g, "kind").unwrap_or_else(|_| "digital".into());
            let unit = attr_string(&g, "unit").unwrap_or_else(|_| "logic".into());
            let prefix = format!("/signals/{group}");
            let st = read_f64(&file, &format!("{prefix}/t"))?;
            let st_ns = read_i64(&file, &format!("{prefix}/t_ns"))?;
            let y = read_f64(&file, &format!("{prefix}/y"))?;
            if st.len() != y.len() || st_ns.len() != y.len() {
                return Err(CaptureError::Format(format!(
                    "{ready_name}: t, t_ns and y lengths differ"
                )));
            }
            signals.push(Hdf5Signal {
                group,
                ready_name,
                kind,
                unit,
                t: st,
                t_ns: st_ns,
                y,
            });
        }
    }
    Ok(Hdf5Capture {
        t,
        t_ns,
        time_mode,
        sample_rate_hz,
        signals,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signal::tests::obs;
    use qsi_protocol::Microvolts;

    fn tmp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("qsi-hdf5-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    /// Verifies: SRS086
    /// Verifies: STD086
    #[test]
    fn hdf5_native_round_trip_keeps_per_signal_times() {
        let mut analog = obs(10, "AN6", "between");
        analog.observe.uv = Some(Microvolts(1_650_000));
        analog.observe.id = "net:ADC1_AN6".into();
        let mut led = obs(0, "LED_RED", "low");
        led.observe.id = "net:LED_RED".into();
        let mut led2 = obs(20, "LED_RED", "high");
        led2.observe.id = "net:LED_RED".into();
        let path = tmp("native.h5");
        write_hdf5(&path, &[led, analog, led2], &Hdf5Options::default()).unwrap();
        let cap = read_hdf5(&path).unwrap();
        assert_eq!(cap.time_mode, "native");
        assert_eq!(cap.t_ns, vec![0, 10, 20]);
        let led = cap
            .signals
            .iter()
            .find(|s| s.ready_name == "net:LED_RED")
            .unwrap();
        assert_eq!(led.group, "net_LED_RED");
        assert_eq!(led.t_ns, vec![0, 20]);
        assert_eq!(led.y, vec![0.0, 1.0]);
        assert_eq!(led.t.len(), led.y.len());
        let an = cap
            .signals
            .iter()
            .find(|s| s.ready_name == "net:ADC1_AN6")
            .unwrap();
        assert_eq!(an.kind, "analog");
        assert_eq!(an.unit, "uV");
        assert_eq!(an.y, vec![1_650_000.0]);
    }

    /// Verifies: SRS087
    /// Verifies: STD087
    #[test]
    fn hdf5_uniform_grid_holds_last_value() {
        let mut a0 = obs(0, "LED", "low");
        a0.observe.id = "net:LED".into();
        let mut a1 = obs(3, "LED", "high");
        a1.observe.id = "net:LED".into();
        let mut a2 = obs(4, "LED", "low");
        a2.observe.id = "net:LED".into();
        let mut a3 = obs(25, "LED", "high");
        a3.observe.id = "net:LED".into();
        let path = tmp("uniform.h5");
        let report = write_hdf5(
            &path,
            &[a0, a1, a2, a3],
            &Hdf5Options {
                interval_ns: Some(10),
                sample_rate_hz: Some(100_000_000),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(report.count(LossKind::SameBinEdges) >= 1);
        let cap = read_hdf5(&path).unwrap();
        assert_eq!(cap.time_mode, "uniform");
        assert_eq!(cap.t_ns, vec![0, 10, 20, 30]);
        let led = &cap.signals[0];
        assert_eq!(led.t_ns, cap.t_ns);
        assert_eq!(led.y, vec![0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn sanitize_replaces_colon() {
        assert_eq!(sanitize_group("net:LED_RED"), "net_LED_RED");
        assert_eq!(sanitize_group("part:RV1"), "part_RV1");
    }
}
