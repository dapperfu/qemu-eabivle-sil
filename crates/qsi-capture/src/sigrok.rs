// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

//! Sigrok session (`.sr`, srzip version 2) export.
//!
//! Layout follows libsigrok `src/output/srzip.c` and the loader in
//! `src/session_file.c`: a `version` member holding `2`; a `metadata`
//! key file whose `[device 1]` section has `capturefile=logic-1`,
//! `total probes`, `samplerate`, `total analog`, `probeN`, `analogN` and
//! `unitsize`; logic samples in `logic-1-1`; and one `analog-1-N-1`
//! member per analog channel. `unitsize` is ceil(probes / 8) bytes per
//! sample, little-endian, with probe 1 in bit 0 (the libsigrok logic
//! datafeed convention). Analog channels are numbered after all logic
//! channels and hold 32-bit little-endian floats, here in volts.
//!
//! Logic analyzers sample, so event times move to a grid and edges that
//! share a sample period merge. Both are reported. Keep the event
//! capture too.

use crate::{logic_level, CaptureError, CaptureEvent, ExportReport, LossKind};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

/// Samples per export at most, so a high rate over a long capture fails
/// with a message instead of exhausting memory.
pub const SIGROK_MAX_SAMPLES: u64 = 1 << 28;

#[derive(Clone, Debug)]
pub struct SigrokOptions {
    pub sample_rate_hz: u64,
}

/// Rate text in the form `sr_samplerate_string` writes.
fn samplerate_string(hz: u64) -> String {
    if hz % 1_000_000_000 == 0 {
        format!("{} GHz", hz / 1_000_000_000)
    } else if hz % 1_000_000 == 0 {
        format!("{} MHz", hz / 1_000_000)
    } else if hz % 1_000 == 0 {
        format!("{} kHz", hz / 1_000)
    } else {
        format!("{hz} Hz")
    }
}

fn parse_samplerate(text: &str) -> Option<u64> {
    let t = text.trim();
    let (num, mult) = if let Some(n) = t.strip_suffix("GHz") {
        (n, 1_000_000_000)
    } else if let Some(n) = t.strip_suffix("MHz") {
        (n, 1_000_000)
    } else if let Some(n) = t.strip_suffix("kHz") {
        (n, 1_000)
    } else {
        (t.strip_suffix("Hz").unwrap_or(t), 1)
    };
    let v: f64 = num.trim().parse().ok()?;
    Some((v * mult as f64).round() as u64)
}

/// Write a Sigrok session. Events must be in time order.
///
/// Logic channels are the channels with at least one logic-level value;
/// analog channels are the channels with at least one voltage. A net with
/// both appears in both lists.
pub fn write_sigrok(
    path: impl AsRef<Path>,
    events: &[CaptureEvent],
    opts: &SigrokOptions,
) -> Result<ExportReport, CaptureError> {
    if opts.sample_rate_hz == 0 {
        return Err(CaptureError::Format("sample rate must be positive".into()));
    }
    let period_ns = 1_000_000_000u64 / opts.sample_rate_hz;
    if period_ns == 0 {
        return Err(CaptureError::Format(
            "sample rate is above 1 GHz, finer than the 1 ns event resolution".into(),
        ));
    }
    let mut report = ExportReport::new("sigrok");
    if 1_000_000_000 % opts.sample_rate_hz != 0 {
        report.add(
            LossKind::Resampled,
            None,
            1,
            format!(
                "{} Hz has no whole-nanosecond period; samples are {period_ns} ns apart",
                opts.sample_rate_hz
            ),
        );
    }
    let logic_pins: Vec<String> = events
        .iter()
        .filter(|e| logic_level(&e.observe.value).is_some())
        .map(|e| e.channel().to_string())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let analog_pins: Vec<String> = events
        .iter()
        .filter(|e| e.observe.uv.is_some())
        .map(|e| e.channel().to_string())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if logic_pins.is_empty() && analog_pins.is_empty() {
        return Err(CaptureError::Format("no channels to export".into()));
    }

    let t0 = events.iter().map(|e| e.observe.t).min().unwrap_or(0).max(0) as u64;
    let t1 = events.iter().map(|e| e.observe.t).max().unwrap_or(0).max(0) as u64;
    let n_samples = ((t1 - t0) / period_ns) + 1;
    if n_samples > SIGROK_MAX_SAMPLES {
        return Err(CaptureError::Format(format!(
            "{n_samples} samples at {} Hz exceed the {SIGROK_MAX_SAMPLES} sample limit; lower the rate",
            opts.sample_rate_hz
        )));
    }
    let bin = |t: i64| -> u64 { ((t.max(0) as u64).saturating_sub(t0)) / period_ns };

    let logic_index: BTreeMap<&str, usize> = logic_pins
        .iter()
        .enumerate()
        .map(|(i, p)| (p.as_str(), i))
        .collect();
    let analog_index: BTreeMap<&str, usize> = analog_pins
        .iter()
        .enumerate()
        .map(|(i, p)| (p.as_str(), i))
        .collect();
    let unitsize = logic_pins.len().div_ceil(8);

    // Losses, counted per channel.
    let mut same_bin: BTreeMap<String, u64> = BTreeMap::new();
    let mut analog_same_bin: BTreeMap<String, u64> = BTreeMap::new();
    let mut non_logic: BTreeMap<String, u64> = BTreeMap::new();
    let mut precision: BTreeMap<String, u64> = BTreeMap::new();
    let mut off_grid = 0u64;
    let mut last_bin: BTreeMap<(bool, &str), u64> = BTreeMap::new();
    for ev in events {
        let ch = ev.channel();
        let b = bin(ev.observe.t);
        if (ev.observe.t.max(0) as u64 - t0) % period_ns != 0 {
            off_grid += 1;
        }
        if logic_index.contains_key(ch) {
            if logic_level(&ev.observe.value).is_some() {
                if last_bin.insert((false, ch), b) == Some(b) {
                    *same_bin.entry(ch.to_string()).or_default() += 1;
                }
            } else if ev.observe.uv.is_none() {
                *non_logic.entry(ch.to_string()).or_default() += 1;
            }
        }
        if let Some(uv) = ev.observe.uv {
            if last_bin.insert((true, ch), b) == Some(b) {
                *analog_same_bin.entry(ch.to_string()).or_default() += 1;
            }
            let f = (uv.get() as f64 / 1e6) as f32;
            if (f64::from(f) * 1e6).round() as i64 != uv.get() {
                *precision.entry(ch.to_string()).or_default() += 1;
            }
        }
    }

    // Zero-order hold onto the grid: an event at time t is visible from
    // the first sample at or after t.
    let n = n_samples as usize;
    let mut logic = vec![0u8; n * unitsize];
    let mut analog: Vec<Vec<f32>> = vec![vec![0.0; n]; analog_pins.len()];
    let mut level = vec![false; logic_pins.len()];
    let mut volts = vec![0.0f32; analog_pins.len()];
    let mut ev_i = 0;
    for s in 0..n {
        let t = t0 + s as u64 * period_ns;
        while ev_i < events.len() && (events[ev_i].observe.t.max(0) as u64) <= t {
            let e = &events[ev_i];
            if let (Some(i), Some(l)) =
                (logic_index.get(e.channel()), logic_level(&e.observe.value))
            {
                level[*i] = l;
            }
            if let (Some(i), Some(uv)) = (analog_index.get(e.channel()), e.observe.uv) {
                volts[*i] = (uv.get() as f64 / 1e6) as f32;
            }
            ev_i += 1;
        }
        let unit = &mut logic[s * unitsize..(s + 1) * unitsize];
        for (i, l) in level.iter().enumerate() {
            if *l {
                unit[i / 8] |= 1 << (i % 8);
            }
        }
        for (i, v) in volts.iter().enumerate() {
            analog[i][s] = *v;
        }
    }

    let file = File::create(path)?;
    let mut zip = ZipWriter::new(file);
    let opts_zip =
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("version", opts_zip)?;
    zip.write_all(b"2")?;
    zip.start_file("metadata", opts_zip)?;
    let mut meta = String::from("[global]\nsigrok version=0.5.2\n\n[device 1]\n");
    if !logic_pins.is_empty() {
        meta.push_str("capturefile=logic-1\n");
        meta.push_str(&format!("total probes={}\n", logic_pins.len()));
    }
    meta.push_str(&format!(
        "samplerate={}\n",
        samplerate_string(opts.sample_rate_hz)
    ));
    meta.push_str(&format!("total analog={}\n", analog_pins.len()));
    for (i, pin) in logic_pins.iter().enumerate() {
        meta.push_str(&format!("probe{}={pin}\n", i + 1));
    }
    let first_analog = if logic_pins.is_empty() {
        1
    } else {
        logic_pins.len() + 1
    };
    for (i, pin) in analog_pins.iter().enumerate() {
        meta.push_str(&format!("analog{}={pin}\n", first_analog + i));
    }
    if !logic_pins.is_empty() {
        meta.push_str(&format!("unitsize={unitsize}\n"));
    }
    zip.write_all(meta.as_bytes())?;
    if !logic_pins.is_empty() {
        zip.start_file("logic-1-1", opts_zip)?;
        zip.write_all(&logic)?;
    }
    for (i, samples) in analog.iter().enumerate() {
        zip.start_file(format!("analog-1-{}-1", first_analog + i), opts_zip)?;
        let mut bytes = Vec::with_capacity(samples.len() * 4);
        for v in samples {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        zip.write_all(&bytes)?;
    }
    zip.finish()?;

    report.records = n_samples;
    for (pin, c) in &same_bin {
        report.add(
            LossKind::SameBinEdges,
            Some(pin),
            *c,
            format!(
                "transitions share a sample bin at {} Hz; keep the event capture",
                opts.sample_rate_hz
            ),
        );
    }
    for (pin, c) in &analog_same_bin {
        report.add(
            LossKind::SameBinEdges,
            Some(pin),
            *c,
            "voltage changes within one sample period; only the last is written",
        );
    }
    for (pin, c) in &non_logic {
        report.add(
            LossKind::NonLogicValue,
            Some(pin),
            *c,
            "values that are not a logic level hold the previous level",
        );
    }
    for (pin, c) in &precision {
        report.add(
            LossKind::Precision,
            Some(pin),
            *c,
            "microvolts not exact as 32-bit float volts",
        );
    }
    report.add(
        LossKind::Resampled,
        None,
        off_grid,
        format!("event times moved to the next {period_ns} ns sample"),
    );
    report.add(
        LossKind::FieldsDropped,
        None,
        events
            .iter()
            .filter(|e| {
                e.observe.cause.is_some() || e.observe.contention || e.observe.fault.is_some()
            })
            .count() as u64,
        "cause, contention and fault are not in Sigrok sessions",
    );
    Ok(report)
}

/// A Sigrok session read back from disk.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SigrokSession {
    pub sample_rate_hz: u64,
    pub probes: Vec<String>,
    pub unitsize: usize,
    pub logic: Vec<u8>,
    /// (name, samples in volts) per analog channel.
    pub analog: Vec<(String, Vec<f32>)>,
}

impl SigrokSession {
    pub fn samples(&self) -> usize {
        self.logic
            .len()
            .checked_div(self.unitsize)
            .unwrap_or_else(|| self.analog.first().map(|a| a.1.len()).unwrap_or(0))
    }

    /// Level of probe `probe` (0-based) at sample `s`.
    pub fn bit(&self, s: usize, probe: usize) -> bool {
        self.logic[s * self.unitsize + probe / 8] >> (probe % 8) & 1 == 1
    }
}

/// Read a session written by [`write_sigrok`] (or by libsigrok with a
/// single logic chunk and one chunk per analog channel).
pub fn read_sigrok(path: impl AsRef<Path>) -> Result<SigrokSession, CaptureError> {
    let mut zip = ZipArchive::new(File::open(path)?)?;
    let mut text = String::new();
    zip.by_name("version")?.read_to_string(&mut text)?;
    if text.trim() != "2" {
        return Err(CaptureError::Unsupported(format!(
            "sigrok session version {}",
            text.trim()
        )));
    }
    let mut meta = String::new();
    zip.by_name("metadata")?.read_to_string(&mut meta)?;
    let mut s = SigrokSession::default();
    let mut probes: BTreeMap<usize, String> = BTreeMap::new();
    let mut analog_names: BTreeMap<usize, String> = BTreeMap::new();
    let mut has_logic = false;
    for line in meta.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        if k == "samplerate" {
            s.sample_rate_hz = parse_samplerate(v)
                .ok_or_else(|| CaptureError::Format(format!("bad samplerate {v}")))?;
        } else if k == "unitsize" {
            s.unitsize = v
                .parse()
                .map_err(|_| CaptureError::Format(format!("bad unitsize {v}")))?;
        } else if k == "capturefile" {
            has_logic = true;
        } else if let Some(n) = k.strip_prefix("probe").and_then(|n| n.parse().ok()) {
            probes.insert(n, v.to_string());
        } else if let Some(n) = k.strip_prefix("analog").and_then(|n| n.parse().ok()) {
            analog_names.insert(n, v.to_string());
        }
    }
    s.probes = probes.into_values().collect();
    if has_logic {
        zip.by_name("logic-1-1")?.read_to_end(&mut s.logic)?;
    }
    for (n, name) in analog_names {
        let mut bytes = Vec::new();
        zip.by_name(&format!("analog-1-{n}-1"))?
            .read_to_end(&mut bytes)?;
        let samples = bytes
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        s.analog.push((name, samples));
    }
    Ok(s)
}

/// Result of asking `sigrok-cli` to load a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SigrokCliCheck {
    /// sigrok-cli loaded the file; its output is kept.
    Loaded(String),
    /// sigrok-cli ran and rejected the file.
    Rejected(String),
    /// sigrok-cli is not installed (or not runnable).
    Unavailable(String),
}

/// Load a session with `sigrok-cli -i FILE -O csv` when the tool exists.
/// Never reports success without running it.
pub fn sigrok_cli_check(path: impl AsRef<Path>) -> SigrokCliCheck {
    let out = std::process::Command::new("sigrok-cli")
        .arg("-i")
        .arg(path.as_ref())
        .arg("-O")
        .arg("csv")
        .output();
    match out {
        Err(e) => SigrokCliCheck::Unavailable(format!("sigrok-cli not runnable: {e}")),
        Ok(o) if o.status.success() => {
            SigrokCliCheck::Loaded(String::from_utf8_lossy(&o.stdout).into_owned())
        }
        Ok(o) => SigrokCliCheck::Rejected(format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signal::tests::obs;
    use qsi_protocol::Microvolts;

    fn tmp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("qsi-sr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    fn twelve_channels_and_analog() -> Vec<crate::CaptureEvent> {
        let mut ev = Vec::new();
        for i in 0..12 {
            ev.push(obs(0, &format!("P{i:02}"), "low"));
        }
        // Channel i goes high at (i + 1) us.
        for i in 0..12 {
            ev.push(obs((i + 1) * 1_000, &format!("P{i:02}"), "high"));
        }
        let mut a = obs(0, "ADC", "analog");
        a.observe.uv = Some(Microvolts(500_000));
        ev.push(a);
        let mut a = obs(6_000, "ADC", "analog");
        a.observe.uv = Some(Microvolts(2_750_000));
        ev.push(a);
        ev.sort_by_key(|e| e.observe.t);
        ev
    }

    #[test]
    fn more_than_eight_channels_and_analog_round_trip() {
        let p = tmp("wide.sr");
        let ev = twelve_channels_and_analog();
        let r = write_sigrok(
            &p,
            &ev,
            &SigrokOptions {
                sample_rate_hz: 1_000_000,
            },
        )
        .unwrap();
        assert!(r.is_lossless(), "{r}");
        let s = read_sigrok(&p).unwrap();
        assert_eq!(s.sample_rate_hz, 1_000_000);
        assert_eq!(s.probes.len(), 12);
        assert_eq!(s.unitsize, 2);
        assert_eq!(s.samples(), 13);
        for i in 0..12 {
            assert!(!s.bit(i, i), "P{i:02} low before its edge");
            assert!(s.bit(i + 1, i), "P{i:02} high after its edge");
        }
        assert_eq!(s.analog.len(), 1);
        assert_eq!(s.analog[0].0, "ADC");
        assert_eq!(s.analog[0].1[5], 0.5);
        assert_eq!(s.analog[0].1[6], 2.75);
    }

    #[test]
    fn same_bin_edges_and_resampling_reported() {
        let ev = vec![
            obs(0, "A", "low"),
            obs(100, "A", "high"),
            obs(200, "A", "low"),
            obs(300, "A", "float"),
            obs(1_000, "A", "high"),
        ];
        let p = tmp("coarse.sr");
        let r = write_sigrok(
            &p,
            &ev,
            &SigrokOptions {
                sample_rate_hz: 1_000_000,
            },
        )
        .unwrap();
        assert_eq!(r.count(LossKind::SameBinEdges), 2);
        assert_eq!(r.count(LossKind::NonLogicValue), 1);
        assert_eq!(r.count(LossKind::Resampled), 3);
    }

    #[test]
    fn sample_limit_and_rate_errors() {
        let ev = vec![obs(0, "A", "low"), obs(10_000_000_000, "A", "high")];
        let p = tmp("big.sr");
        assert!(write_sigrok(
            &p,
            &ev,
            &SigrokOptions {
                sample_rate_hz: 1_000_000_000
            }
        )
        .is_err());
        assert!(write_sigrok(&p, &ev, &SigrokOptions { sample_rate_hz: 0 }).is_err());
    }

    #[test]
    fn samplerate_text() {
        assert_eq!(samplerate_string(1_000_000), "1 MHz");
        assert_eq!(samplerate_string(250_000), "250 kHz");
        assert_eq!(samplerate_string(1_234), "1234 Hz");
        assert_eq!(parse_samplerate("1 MHz"), Some(1_000_000));
        assert_eq!(parse_samplerate("1234 Hz"), Some(1_234));
    }

    /// Loads the export with the real sigrok-cli. Run with
    /// `cargo test -p qsi-capture -- --ignored`. Fails, rather than
    /// passing, when sigrok-cli is missing.
    #[test]
    #[ignore = "requires sigrok-cli on PATH"]
    fn sigrok_cli_loads_export() {
        let p = tmp("cli.sr");
        write_sigrok(
            &p,
            &twelve_channels_and_analog(),
            &SigrokOptions {
                sample_rate_hz: 1_000_000,
            },
        )
        .unwrap();
        match sigrok_cli_check(&p) {
            SigrokCliCheck::Loaded(out) => assert!(!out.is_empty()),
            SigrokCliCheck::Rejected(msg) => panic!("sigrok-cli rejected the export: {msg}"),
            SigrokCliCheck::Unavailable(msg) => {
                panic!("not validated: {msg}; install sigrok-cli to run this check")
            }
        }
    }
}
