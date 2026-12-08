// e200 fork only. Not an upstream QEMU file.

//! SPI decoder over SCLK/MOSI/MISO/CS edge streams.
//!
//! Supports CPOL/CPHA modes 0-3, MSB- or LSB-first bit order, frame widths
//! of 1 to 32 bits and active-low or active-high chip select. Data is the
//! level held just before the sampling edge; a data edge at the same
//! instant as a sampling edge is reported as a setup violation.

use crate::signal::{merge_edges, Signal};
use crate::CaptureError;
use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BitOrder {
    #[default]
    MsbFirst,
    LsbFirst,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpiConfig {
    /// SPI mode 0-3: bit 1 is CPOL, bit 0 is CPHA.
    pub mode: u8,
    pub bit_order: BitOrder,
    /// Bits per word, 1 to 32.
    pub word_bits: u8,
    /// Chip select asserts low (the usual case).
    pub cs_active_low: bool,
}

impl Default for SpiConfig {
    fn default() -> Self {
        Self {
            mode: 0,
            bit_order: BitOrder::MsbFirst,
            word_bits: 8,
            cs_active_low: true,
        }
    }
}

impl SpiConfig {
    pub fn cpol(&self) -> bool {
        self.mode & 2 != 0
    }

    pub fn cpha(&self) -> bool {
        self.mode & 1 != 0
    }

    /// Data is sampled on the rising edge when CPOL equals CPHA.
    pub fn samples_on_rising(&self) -> bool {
        self.cpol() == self.cpha()
    }

    fn validate(&self) -> Result<(), CaptureError> {
        if self.mode > 3 {
            return Err(CaptureError::Format(format!(
                "SPI mode {} is not 0-3",
                self.mode
            )));
        }
        if self.word_bits == 0 || self.word_bits > 32 {
            return Err(CaptureError::Format(format!(
                "SPI word width {} is not 1-32 bits",
                self.word_bits
            )));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpiError {
    /// Chip select deasserted after this many bits of a word.
    PartialWord { bits: u8 },
    /// SCLK was not at its CPOL idle level when CS asserted.
    ClockNotIdleAtSelect,
    /// SCLK toggled while CS was deasserted (counted once per gap).
    ClockWhileDeselected,
    /// A data line changed at the same instant as a sampling edge.
    DataEdgeAtSample,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpiEventKind {
    Select,
    Deselect,
    Word {
        mosi: Option<u32>,
        miso: Option<u32>,
    },
    Error(SpiError),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SpiEvent {
    pub start_ns: i64,
    pub end_ns: i64,
    pub kind: SpiEventKind,
}

/// One chip-select assertion (or the whole capture without CS).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SpiTransaction {
    pub start_ns: i64,
    pub end_ns: i64,
    pub mosi: Vec<u32>,
    pub miso: Vec<u32>,
    pub errors: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpiDecode {
    pub events: Vec<SpiEvent>,
    pub transactions: Vec<SpiTransaction>,
}

impl SpiDecode {
    pub fn error_count(&self) -> u64 {
        self.events
            .iter()
            .filter(|e| matches!(e.kind, SpiEventKind::Error(_)))
            .count() as u64
    }
}

struct Word {
    bits: u8,
    mosi: u32,
    miso: u32,
    start: i64,
}

fn level_before(s: &Signal, t: i64) -> Option<bool> {
    s.level_at(t.saturating_sub(1))
}

fn has_edge_at(s: &Signal, t: i64) -> bool {
    let i = s.edges.partition_point(|e| e.t < t);
    s.edges.get(i).is_some_and(|e| e.t == t)
}

/// Decode SPI. MOSI and MISO are optional (a one-direction bus); CS is
/// optional, in which case the capture is one transaction.
///
/// Errors: `CaptureError::Format` for an invalid configuration or a line
/// with no logic level.
pub fn decode_spi(
    sclk: &Signal,
    mosi: Option<&Signal>,
    miso: Option<&Signal>,
    cs: Option<&Signal>,
    cfg: &SpiConfig,
) -> Result<SpiDecode, CaptureError> {
    cfg.validate()?;
    if sclk.initial.is_none() {
        return Err(CaptureError::Format("SPI SCLK has no logic level".into()));
    }
    if mosi.is_none() && miso.is_none() {
        return Err(CaptureError::Format(
            "SPI decode needs MOSI, MISO or both".into(),
        ));
    }
    let active = !cfg.cs_active_low;
    let empty = Signal::default();
    let cs_sig = cs.unwrap_or(&empty);
    if cs.is_some() && cs_sig.initial.is_none() {
        return Err(CaptureError::Format("SPI CS has no logic level".into()));
    }

    let mut out = SpiDecode::default();
    let mut selected = match cs {
        Some(c) => c.initial == Some(active),
        None => true,
    };
    let mut tr: Option<SpiTransaction> = None;
    let mut word = Word {
        bits: 0,
        mosi: 0,
        miso: 0,
        start: 0,
    };
    let mut gap_reported = false;
    let sample_level = cfg.samples_on_rising();
    let n = u32::from(cfg.word_bits);

    let open = |t: i64| SpiTransaction {
        start_ns: t,
        end_ns: t,
        ..Default::default()
    };
    if selected {
        tr = Some(open(sclk.initial_t.unwrap_or(0)));
    }

    for e in merge_edges(&[sclk, cs_sig]) {
        if e.channel == 1 {
            if e.level == active && !selected {
                selected = true;
                gap_reported = false;
                word.bits = 0;
                tr = Some(open(e.t));
                out.events.push(SpiEvent {
                    start_ns: e.t,
                    end_ns: e.t,
                    kind: SpiEventKind::Select,
                });
                if sclk.level_at(e.t) != Some(cfg.cpol()) {
                    push_err(&mut out, &mut tr, e.t, SpiError::ClockNotIdleAtSelect);
                }
            } else if e.level != active && selected {
                selected = false;
                if word.bits != 0 {
                    let bits = word.bits;
                    word.bits = 0;
                    push_err(&mut out, &mut tr, e.t, SpiError::PartialWord { bits });
                }
                out.events.push(SpiEvent {
                    start_ns: e.t,
                    end_ns: e.t,
                    kind: SpiEventKind::Deselect,
                });
                if let Some(mut t) = tr.take() {
                    t.end_ns = e.t;
                    out.transactions.push(t);
                }
            }
            continue;
        }
        if !selected {
            if !gap_reported {
                gap_reported = true;
                push_err(&mut out, &mut tr, e.t, SpiError::ClockWhileDeselected);
            }
            continue;
        }
        if e.level != sample_level {
            continue;
        }
        if word.bits == 0 {
            word.start = e.t;
            word.mosi = 0;
            word.miso = 0;
        }
        let i = u32::from(word.bits);
        for (line, acc) in [(mosi, &mut word.mosi), (miso, &mut word.miso)] {
            let Some(line) = line else { continue };
            let bit = u32::from(level_before(line, e.t).unwrap_or(false));
            match cfg.bit_order {
                BitOrder::MsbFirst => *acc = (*acc << 1) | bit,
                BitOrder::LsbFirst => *acc |= bit << i,
            }
        }
        if mosi.is_some_and(|s| has_edge_at(s, e.t)) || miso.is_some_and(|s| has_edge_at(s, e.t)) {
            push_err(&mut out, &mut tr, e.t, SpiError::DataEdgeAtSample);
        }
        word.bits += 1;
        if u32::from(word.bits) == n {
            word.bits = 0;
            let w_mosi = mosi.map(|_| word.mosi);
            let w_miso = miso.map(|_| word.miso);
            out.events.push(SpiEvent {
                start_ns: word.start,
                end_ns: e.t,
                kind: SpiEventKind::Word {
                    mosi: w_mosi,
                    miso: w_miso,
                },
            });
            if let Some(t) = tr.as_mut() {
                t.end_ns = e.t;
                if let Some(v) = w_mosi {
                    t.mosi.push(v);
                }
                if let Some(v) = w_miso {
                    t.miso.push(v);
                }
            }
        }
    }
    if let Some(t) = tr.take() {
        if word.bits != 0 {
            let bits = word.bits;
            out.events.push(SpiEvent {
                start_ns: word.start,
                end_ns: t.end_ns,
                kind: SpiEventKind::Error(SpiError::PartialWord { bits }),
            });
            let mut t = t;
            t.errors += 1;
            out.transactions.push(t);
        } else if !t.mosi.is_empty() || !t.miso.is_empty() || t.errors > 0 {
            out.transactions.push(t);
        }
    }
    Ok(out)
}

fn push_err(out: &mut SpiDecode, tr: &mut Option<SpiTransaction>, t: i64, err: SpiError) {
    if let Some(tr) = tr.as_mut() {
        tr.errors += 1;
    }
    out.events.push(SpiEvent {
        start_ns: t,
        end_ns: t,
        kind: SpiEventKind::Error(err),
    });
}

/// Synthetic SPI waveform builder for tests and examples.
#[derive(Clone, Debug)]
pub struct SpiSynth {
    pub cfg: SpiConfig,
    pub half_ns: i64,
    pub t: i64,
    pub sclk: Vec<(i64, bool)>,
    pub mosi: Vec<(i64, bool)>,
    pub miso: Vec<(i64, bool)>,
    pub cs: Vec<(i64, bool)>,
}

impl SpiSynth {
    pub fn new(cfg: SpiConfig, half_ns: i64) -> Self {
        Self {
            cfg,
            half_ns,
            t: half_ns,
            sclk: Vec::new(),
            mosi: Vec::new(),
            miso: Vec::new(),
            cs: Vec::new(),
        }
    }

    pub fn select(&mut self, on: bool) {
        let level = if self.cfg.cs_active_low { !on } else { on };
        self.cs.push((self.t, level));
        self.t += self.half_ns;
    }

    fn bit_of(&self, word: u32, i: u8) -> bool {
        let n = self.cfg.word_bits;
        let shift = match self.cfg.bit_order {
            BitOrder::MsbFirst => n - 1 - i,
            BitOrder::LsbFirst => i,
        };
        (word >> shift) & 1 == 1
    }

    /// Clock out `bits` bits of one word on both data lines.
    pub fn word_bits(&mut self, mosi: u32, miso: u32, bits: u8) {
        let h = self.half_ns;
        let idle = self.cfg.cpol();
        for i in 0..bits {
            let (bo, bi) = (self.bit_of(mosi, i), self.bit_of(miso, i));
            if self.cfg.cpha() {
                // Shift on the leading edge, sample on the trailing edge.
                self.sclk.push((self.t, !idle));
                self.mosi.push((self.t + h / 4, bo));
                self.miso.push((self.t + h / 4, bi));
                self.t += h;
                self.sclk.push((self.t, idle));
                self.t += h;
            } else {
                // Data shifts just after the previous trailing edge and is
                // sampled on the leading edge.
                self.mosi.push((self.t - h + h / 4, bo));
                self.miso.push((self.t - h + h / 4, bi));
                self.sclk.push((self.t, !idle));
                self.t += h;
                self.sclk.push((self.t, idle));
                self.t += h;
            }
        }
    }

    pub fn word(&mut self, mosi: u32, miso: u32) {
        let n = self.cfg.word_bits;
        self.word_bits(mosi, miso, n);
    }

    pub fn signals(&self) -> [Signal; 4] {
        let mut mosi = self.mosi.clone();
        let mut miso = self.miso.clone();
        mosi.sort_by_key(|e| e.0);
        miso.sort_by_key(|e| e.0);
        [
            Signal::from_levels(self.cfg.cpol(), &self.sclk),
            Signal::from_levels(false, &mosi),
            Signal::from_levels(false, &miso),
            Signal::from_levels(self.cfg.cs_active_low, &self.cs),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(cfg: SpiConfig, words: &[(u32, u32)]) -> SpiDecode {
        let mut s = SpiSynth::new(cfg, 1_000);
        s.select(true);
        for (a, b) in words {
            s.word(*a, *b);
        }
        s.select(false);
        let [sclk, mosi, miso, cs] = s.signals();
        decode_spi(&sclk, Some(&mosi), Some(&miso), Some(&cs), &cfg).unwrap()
    }

    #[test]
    fn all_modes_and_orders() {
        for mode in 0..4 {
            for order in [BitOrder::MsbFirst, BitOrder::LsbFirst] {
                let cfg = SpiConfig {
                    mode,
                    bit_order: order,
                    ..Default::default()
                };
                let d = run(cfg, &[(0xA5, 0x3C), (0x01, 0x80)]);
                assert_eq!(d.error_count(), 0, "mode {mode} {order:?}: {:?}", d.events);
                assert_eq!(d.transactions.len(), 1);
                assert_eq!(
                    d.transactions[0].mosi,
                    vec![0xA5, 0x01],
                    "mode {mode} {order:?}"
                );
                assert_eq!(
                    d.transactions[0].miso,
                    vec![0x3C, 0x80],
                    "mode {mode} {order:?}"
                );
            }
        }
    }

    #[test]
    fn wrong_cpol_is_reported() {
        let cfg0 = SpiConfig::default();
        let mut s = SpiSynth::new(cfg0, 1_000);
        s.select(true);
        s.word(0xA5, 0);
        s.select(false);
        let [sclk, mosi, _, cs] = s.signals();
        let cfg2 = SpiConfig { mode: 2, ..cfg0 };
        let d = decode_spi(&sclk, Some(&mosi), None, Some(&cs), &cfg2).unwrap();
        assert!(d
            .events
            .iter()
            .any(|e| e.kind == SpiEventKind::Error(SpiError::ClockNotIdleAtSelect)));
    }

    #[test]
    fn frame_width_12_and_active_high_cs() {
        let cfg = SpiConfig {
            mode: 3,
            word_bits: 12,
            cs_active_low: false,
            ..Default::default()
        };
        let d = run(cfg, &[(0xABC, 0x123)]);
        assert_eq!(d.transactions[0].mosi, vec![0xABC]);
        assert_eq!(d.transactions[0].miso, vec![0x123]);
    }

    #[test]
    fn partial_word_on_deselect() {
        let cfg = SpiConfig::default();
        let mut s = SpiSynth::new(cfg, 1_000);
        s.select(true);
        s.word_bits(0xFF, 0, 5);
        s.select(false);
        let [sclk, mosi, _, cs] = s.signals();
        let d = decode_spi(&sclk, Some(&mosi), None, Some(&cs), &cfg).unwrap();
        assert!(d
            .events
            .iter()
            .any(|e| e.kind == SpiEventKind::Error(SpiError::PartialWord { bits: 5 })));
        assert_eq!(d.transactions[0].errors, 1);
    }

    #[test]
    fn partial_and_clock_while_deselected() {
        let cfg = SpiConfig::default();
        let sclk = Signal::from_levels(false, &[(10, true), (20, false), (50, true)]);
        let cs = Signal::from_levels(true, &[(40, false), (60, true)]);
        let mosi = Signal::from_levels(false, &[]);
        let d = decode_spi(&sclk, Some(&mosi), None, Some(&cs), &cfg).unwrap();
        let errs: Vec<_> = d
            .events
            .iter()
            .filter_map(|e| match &e.kind {
                SpiEventKind::Error(x) => Some(x.clone()),
                _ => None,
            })
            .collect();
        assert!(errs.contains(&SpiError::ClockWhileDeselected));
        assert!(errs.contains(&SpiError::PartialWord { bits: 1 }));
    }

    #[test]
    fn clock_not_idle_at_select() {
        let cfg = SpiConfig::default();
        let sclk = Signal::from_levels(true, &[]);
        let cs = Signal::from_levels(true, &[(40, false)]);
        let mosi = Signal::from_levels(false, &[]);
        let d = decode_spi(&sclk, Some(&mosi), None, Some(&cs), &cfg).unwrap();
        assert!(d
            .events
            .iter()
            .any(|e| e.kind == SpiEventKind::Error(SpiError::ClockNotIdleAtSelect)));
    }

    #[test]
    fn without_cs_and_one_direction() {
        let cfg = SpiConfig::default();
        let mut s = SpiSynth::new(cfg, 1_000);
        s.word(0x5A, 0);
        s.word(0xC3, 0);
        let [sclk, mosi, _, _] = s.signals();
        let d = decode_spi(&sclk, Some(&mosi), None, None, &cfg).unwrap();
        assert_eq!(d.transactions[0].mosi, vec![0x5A, 0xC3]);
        assert!(d.transactions[0].miso.is_empty());
    }

    #[test]
    fn invalid_config_rejected() {
        let s = Signal::from_levels(false, &[]);
        let bad = SpiConfig {
            word_bits: 33,
            ..Default::default()
        };
        assert!(decode_spi(&s, Some(&s), None, None, &bad).is_err());
        let bad = SpiConfig {
            mode: 4,
            ..Default::default()
        };
        assert!(decode_spi(&s, Some(&s), None, None, &bad).is_err());
    }
}
