// e200 fork only. Not an upstream QEMU file.

//! I2C decoder over SCL/SDA edge streams.
//!
//! Decodes START, repeated START, STOP, the address byte with its R/W bit,
//! data bytes with ACK/NACK, clock stretching and, when limits are given,
//! timing violations. Glitches shorter than a configured width are
//! removed first and reported. 10-bit addressing is reported as the raw
//! first header byte (`ten_bit_header`), not expanded.

use crate::signal::{merge_edges, Signal};
use crate::CaptureError;
use serde::Serialize;

/// Minimum timing to check, in nanoseconds. A zero field is not checked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct I2cTiming {
    /// tLOW: SCL low period.
    pub min_scl_low_ns: i64,
    /// tHIGH: SCL high period.
    pub min_scl_high_ns: i64,
    /// tSU;DAT: SDA stable before SCL rises.
    pub min_data_setup_ns: i64,
    /// tHD;STA: START to the first SCL fall.
    pub min_start_hold_ns: i64,
}

impl I2cTiming {
    /// Standard-mode (100 kHz) minimums from the NXP I2C-bus
    /// specification (UM10204), SDA/SCL characteristics table.
    pub const fn standard_mode() -> Self {
        Self {
            min_scl_low_ns: 4_700,
            min_scl_high_ns: 4_000,
            min_data_setup_ns: 250,
            min_start_hold_ns: 4_000,
        }
    }

    /// Fast-mode (400 kHz) minimums from the same table.
    pub const fn fast_mode() -> Self {
        Self {
            min_scl_low_ns: 1_300,
            min_scl_high_ns: 600,
            min_data_setup_ns: 100,
            min_start_hold_ns: 600,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct I2cConfig {
    /// Pulses shorter than this on either line are removed and reported.
    pub glitch_ns: i64,
    /// SCL low longer than this inside a transfer is clock stretching.
    /// `None` uses twice the median SCL low time of the capture.
    pub stretch_threshold_ns: Option<i64>,
    /// Timing limits to check; `None` checks none.
    pub timing: Option<I2cTiming>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum I2cLine {
    Scl,
    Sda,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum I2cError {
    /// START or STOP arrived after this many bits of a byte.
    IncompleteByte { bits: u8 },
    /// No target acknowledged the address.
    AddressNack { address: u8 },
    /// The target did not acknowledge a byte the controller wrote.
    WriteNack { byte: u8 },
    /// SCL and SDA changed at the same simulation time.
    SimultaneousEdges,
    /// A timing minimum was not met.
    Timing {
        what: &'static str,
        measured_ns: i64,
        min_ns: i64,
    },
    /// SCL clocked while no transfer was open.
    ClockWithoutStart,
    /// The capture ended inside a transfer.
    MissingStop,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum I2cEventKind {
    Start,
    RepeatedStart,
    Stop,
    Address {
        /// 7-bit address (for a 10-bit header: the raw byte >> 1).
        address: u8,
        read: bool,
        ack: bool,
        ten_bit_header: bool,
    },
    Data {
        byte: u8,
        ack: bool,
    },
    ClockStretch {
        duration_ns: i64,
    },
    Glitch {
        line: I2cLine,
    },
    Error(I2cError),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct I2cEvent {
    pub start_ns: i64,
    pub end_ns: i64,
    pub kind: I2cEventKind,
}

/// One addressed message: from a START or repeated START to the next.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct I2cSegment {
    pub start_ns: i64,
    pub end_ns: i64,
    pub address: u8,
    pub read: bool,
    pub address_ack: bool,
    pub data: Vec<u8>,
    pub acks: Vec<bool>,
}

/// START to STOP, possibly with repeated STARTs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct I2cTransaction {
    pub start_ns: i64,
    pub end_ns: i64,
    pub segments: Vec<I2cSegment>,
    pub errors: u64,
    /// Whether a STOP closed it (false when the capture ended first).
    pub stopped: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct I2cDecode {
    pub events: Vec<I2cEvent>,
    pub transactions: Vec<I2cTransaction>,
}

impl I2cDecode {
    /// Number of error events, glitches included.
    pub fn error_count(&self) -> u64 {
        self.events
            .iter()
            .filter(|e| matches!(e.kind, I2cEventKind::Error(_) | I2cEventKind::Glitch { .. }))
            .count() as u64
    }
}

fn median(mut v: Vec<i64>) -> Option<i64> {
    if v.is_empty() {
        return None;
    }
    v.sort_unstable();
    Some(v[v.len() / 2])
}

struct State {
    scl: bool,
    sda: bool,
    open: Option<I2cTransaction>,
    seg: Option<I2cSegment>,
    bits: u8,
    byte: u8,
    byte_start: i64,
    last_scl_fall: Option<i64>,
    last_scl_rise: Option<i64>,
    last_sda_change: Option<i64>,
    start_t: Option<i64>,
    idle_clock_reported: bool,
    addressed: bool,
    /// A data bit was sampled on the current SCL high phase. A START or
    /// STOP in the same phase means that rise was not a data clock.
    bit_in_high: bool,
}

/// Decode an I2C bus from its SCL and SDA edge streams.
///
/// Errors: `CaptureError::Format` when either line has no level at all.
pub fn decode_i2c(scl: &Signal, sda: &Signal, cfg: &I2cConfig) -> Result<I2cDecode, CaptureError> {
    let (Some(scl0), Some(sda0)) = (scl.initial, sda.initial) else {
        return Err(CaptureError::Format(
            "I2C decode needs a logic level on both SCL and SDA".into(),
        ));
    };
    let mut out = I2cDecode::default();
    let (scl, g_scl) = scl.deglitch(cfg.glitch_ns);
    let (sda, g_sda) = sda.deglitch(cfg.glitch_ns);
    for (line, gs) in [(I2cLine::Scl, g_scl), (I2cLine::Sda, g_sda)] {
        for g in gs {
            out.events.push(I2cEvent {
                start_ns: g.start_ns,
                end_ns: g.end_ns,
                kind: I2cEventKind::Glitch { line },
            });
        }
    }

    let stretch = cfg.stretch_threshold_ns.or_else(|| {
        let lows: Vec<i64> = scl
            .edges
            .windows(2)
            .filter(|w| !w[0].level && w[1].level)
            .map(|w| w[1].t - w[0].t)
            .collect();
        if lows.len() < 4 {
            None
        } else {
            median(lows).map(|m| m * 2)
        }
    });

    let edges = merge_edges(&[&scl, &sda]);
    let mut st = State {
        scl: scl0,
        sda: sda0,
        open: None,
        seg: None,
        bits: 0,
        byte: 0,
        byte_start: 0,
        last_scl_fall: None,
        last_scl_rise: None,
        last_sda_change: None,
        start_t: None,
        idle_clock_reported: false,
        addressed: false,
        bit_in_high: false,
    };

    for (i, e) in edges.iter().enumerate() {
        if e.channel == 1 && i > 0 && edges[i - 1].t == e.t && edges[i - 1].channel == 0 {
            push_err(&mut out, &mut st, e.t, e.t, I2cError::SimultaneousEdges);
        }
        if e.channel == 0 {
            on_scl(&mut out, &mut st, e.t, e.level, stretch, cfg.timing);
        } else {
            on_sda(&mut out, &mut st, e.t, e.level);
        }
    }

    if let Some(mut tr) = st.open.take() {
        let t_end = edges.last().map(|e| e.t).unwrap_or(tr.start_ns);
        if let Some(mut seg) = st.seg.take() {
            seg.end_ns = t_end;
            tr.segments.push(seg);
        }
        tr.end_ns = t_end;
        tr.errors += 1;
        out.events.push(I2cEvent {
            start_ns: t_end,
            end_ns: t_end,
            kind: I2cEventKind::Error(I2cError::MissingStop),
        });
        out.transactions.push(tr);
    }
    out.events.sort_by_key(|e| e.start_ns);
    Ok(out)
}

fn push_err(out: &mut I2cDecode, st: &mut State, start: i64, end: i64, err: I2cError) {
    if let Some(tr) = st.open.as_mut() {
        tr.errors += 1;
    }
    out.events.push(I2cEvent {
        start_ns: start,
        end_ns: end,
        kind: I2cEventKind::Error(err),
    });
}

fn check_min(
    out: &mut I2cDecode,
    st: &mut State,
    what: &'static str,
    from: i64,
    to: i64,
    min: i64,
) {
    if min > 0 && to - from < min {
        push_err(
            out,
            st,
            from,
            to,
            I2cError::Timing {
                what,
                measured_ns: to - from,
                min_ns: min,
            },
        );
    }
}

fn on_scl(
    out: &mut I2cDecode,
    st: &mut State,
    t: i64,
    level: bool,
    stretch: Option<i64>,
    timing: Option<I2cTiming>,
) {
    st.scl = level;
    if !level {
        if let (Some(r), Some(tm), true) = (st.last_scl_rise, timing, st.open.is_some()) {
            check_min(out, st, "tHIGH", r, t, tm.min_scl_high_ns);
        }
        if let (Some(s), Some(tm)) = (st.start_t.take(), timing) {
            check_min(out, st, "tHD;STA", s, t, tm.min_start_hold_ns);
        }
        st.last_scl_fall = Some(t);
        st.bit_in_high = false;
        return;
    }
    st.last_scl_rise = Some(t);
    if st.open.is_none() {
        if !st.idle_clock_reported {
            st.idle_clock_reported = true;
            push_err(out, st, t, t, I2cError::ClockWithoutStart);
        }
        return;
    }
    if let Some(f) = st.last_scl_fall {
        if let Some(tm) = timing {
            check_min(out, st, "tLOW", f, t, tm.min_scl_low_ns);
            if let Some(c) = st.last_sda_change.filter(|c| *c >= f) {
                check_min(out, st, "tSU;DAT", c, t, tm.min_data_setup_ns);
            }
        }
        if let Some(th) = stretch {
            if t - f > th {
                out.events.push(I2cEvent {
                    start_ns: f,
                    end_ns: t,
                    kind: I2cEventKind::ClockStretch { duration_ns: t - f },
                });
            }
        }
    }
    if st.bits == 0 {
        st.byte_start = st.last_scl_fall.unwrap_or(t);
        st.byte = 0;
    }
    st.bits += 1;
    if st.bits <= 8 {
        st.byte = (st.byte << 1) | u8::from(st.sda);
        st.bit_in_high = true;
        return;
    }
    // Ninth clock: acknowledge bit (low = ACK).
    let ack = !st.sda;
    st.bits = 0;
    let byte = st.byte;
    let span = (st.byte_start, t);
    let Some(seg) = st.seg.as_mut() else {
        return;
    };
    if !st.addressed {
        // First byte after (repeated) START: the address.
        st.addressed = true;
        seg.address = byte >> 1;
        seg.read = byte & 1 == 1;
        seg.address_ack = ack;
        seg.end_ns = t;
        let ten = byte & 0xF8 == 0xF0;
        out.events.push(I2cEvent {
            start_ns: span.0,
            end_ns: span.1,
            kind: I2cEventKind::Address {
                address: byte >> 1,
                read: byte & 1 == 1,
                ack,
                ten_bit_header: ten,
            },
        });
        if !ack {
            push_err(
                out,
                st,
                span.0,
                span.1,
                I2cError::AddressNack { address: byte >> 1 },
            );
        }
        return;
    }
    seg.data.push(byte);
    seg.acks.push(ack);
    seg.end_ns = t;
    let read = seg.read;
    out.events.push(I2cEvent {
        start_ns: span.0,
        end_ns: span.1,
        kind: I2cEventKind::Data { byte, ack },
    });
    // A controller NACKs the last byte it reads; that is not an error.
    if !ack && !read {
        push_err(out, st, span.0, span.1, I2cError::WriteNack { byte });
    }
}

fn on_sda(out: &mut I2cDecode, st: &mut State, t: i64, level: bool) {
    st.sda = level;
    st.last_sda_change = Some(t);
    if !st.scl {
        return;
    }
    if st.bit_in_high {
        st.bit_in_high = false;
        st.bits -= 1;
        st.byte >>= 1;
    }
    if st.bits != 0 {
        let bits = st.bits;
        st.bits = 0;
        push_err(out, st, st.byte_start, t, I2cError::IncompleteByte { bits });
    }
    if !level {
        // START or repeated START.
        let repeated = st.open.is_some();
        if let Some(mut seg) = st.seg.take() {
            seg.end_ns = seg.end_ns.max(seg.start_ns);
            if let Some(tr) = st.open.as_mut() {
                tr.segments.push(seg);
            }
        }
        if st.open.is_none() {
            st.open = Some(I2cTransaction {
                start_ns: t,
                ..Default::default()
            });
        }
        st.seg = Some(I2cSegment {
            start_ns: t,
            ..Default::default()
        });
        st.start_t = Some(t);
        st.idle_clock_reported = false;
        st.addressed = false;
        out.events.push(I2cEvent {
            start_ns: t,
            end_ns: t,
            kind: if repeated {
                I2cEventKind::RepeatedStart
            } else {
                I2cEventKind::Start
            },
        });
    } else {
        // STOP.
        out.events.push(I2cEvent {
            start_ns: t,
            end_ns: t,
            kind: I2cEventKind::Stop,
        });
        if let Some(mut tr) = st.open.take() {
            if let Some(mut seg) = st.seg.take() {
                seg.end_ns = t;
                tr.segments.push(seg);
            }
            tr.end_ns = t;
            tr.stopped = true;
            out.transactions.push(tr);
        }
        st.start_t = None;
    }
}

/// Synthetic I2C waveform builder for tests and examples.
///
/// Produces SCL/SDA edge lists for one transfer at a fixed half period.
#[derive(Clone, Debug)]
pub struct I2cSynth {
    pub half_ns: i64,
    pub t: i64,
    pub scl: Vec<(i64, bool)>,
    pub sda: Vec<(i64, bool)>,
}

impl I2cSynth {
    /// `self.t` is always the time of the last SCL fall (or idle).
    pub fn new(half_ns: i64) -> Self {
        Self {
            half_ns,
            t: half_ns,
            scl: Vec::new(),
            sda: Vec::new(),
        }
    }

    /// START (SDA falls while SCL high) then SCL low. Works as a repeated
    /// START too: it first releases SDA with SCL low, then raises SCL.
    pub fn start(&mut self) {
        let h = self.half_ns;
        self.sda.push((self.t + h / 2, true));
        self.scl.push((self.t + h, true));
        self.sda.push((self.t + h + h / 2, false));
        self.t += 2 * h;
        self.scl.push((self.t, false));
    }

    /// One bit: SDA set mid-way through SCL low, then a full SCL pulse.
    pub fn bit(&mut self, level: bool) {
        self.bit_low_for(level, self.half_ns);
    }

    /// One bit with a chosen SCL low time (stretching).
    pub fn bit_low_for(&mut self, level: bool, low_ns: i64) {
        let h = self.half_ns;
        self.sda.push((self.t + low_ns / 2, level));
        self.scl.push((self.t + low_ns, true));
        self.t += low_ns + h;
        self.scl.push((self.t, false));
    }

    pub fn byte(&mut self, b: u8, ack: bool) {
        for i in (0..8).rev() {
            self.bit(b >> i & 1 == 1);
        }
        self.bit(!ack);
    }

    pub fn stop(&mut self) {
        let h = self.half_ns;
        self.sda.push((self.t + h / 2, false));
        self.scl.push((self.t + h, true));
        self.sda.push((self.t + h + h / 2, true));
        self.t += 2 * h;
    }

    pub fn signals(&self) -> (Signal, Signal) {
        (
            Signal::from_levels(true, &self.scl),
            Signal::from_levels(true, &self.sda),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(d: &I2cDecode) -> Vec<I2cEventKind> {
        d.events.iter().map(|e| e.kind.clone()).collect()
    }

    #[test]
    fn write_then_repeated_start_read() {
        let mut s = I2cSynth::new(5_000);
        s.start();
        s.byte(0x50 << 1, true);
        s.byte(0x10, true);
        s.start();
        s.byte((0x50 << 1) | 1, true);
        s.byte(0xA5, true);
        s.byte(0x3C, false);
        s.stop();
        let (scl, sda) = s.signals();
        let d = decode_i2c(&scl, &sda, &I2cConfig::default()).unwrap();
        assert_eq!(d.error_count(), 0, "{:?}", d.events);
        let k = kinds(&d);
        assert_eq!(k[0], I2cEventKind::Start);
        assert!(k.contains(&I2cEventKind::RepeatedStart));
        assert_eq!(*k.last().unwrap(), I2cEventKind::Stop);
        assert_eq!(d.transactions.len(), 1);
        let tr = &d.transactions[0];
        assert!(tr.stopped);
        assert_eq!(tr.segments.len(), 2);
        assert_eq!(tr.segments[0].address, 0x50);
        assert!(!tr.segments[0].read);
        assert_eq!(tr.segments[0].data, vec![0x10]);
        assert!(tr.segments[1].read);
        assert_eq!(tr.segments[1].data, vec![0xA5, 0x3C]);
        assert_eq!(tr.segments[1].acks, vec![true, false]);
    }

    #[test]
    fn missing_ack_on_address() {
        let mut s = I2cSynth::new(5_000);
        s.start();
        s.byte(0x42 << 1, false);
        s.stop();
        let (scl, sda) = s.signals();
        let d = decode_i2c(&scl, &sda, &I2cConfig::default()).unwrap();
        assert!(
            kinds(&d).contains(&I2cEventKind::Error(I2cError::AddressNack {
                address: 0x42
            }))
        );
        assert_eq!(d.transactions[0].errors, 1);
    }

    #[test]
    fn write_nack_is_error() {
        let mut s = I2cSynth::new(5_000);
        s.start();
        s.byte(0x42 << 1, true);
        s.byte(0x99, false);
        s.stop();
        let (scl, sda) = s.signals();
        let d = decode_i2c(&scl, &sda, &I2cConfig::default()).unwrap();
        assert!(kinds(&d).contains(&I2cEventKind::Error(I2cError::WriteNack { byte: 0x99 })));
    }

    #[test]
    fn stop_inside_byte_is_incomplete() {
        let mut s = I2cSynth::new(5_000);
        s.start();
        for _ in 0..3 {
            s.bit(true);
        }
        s.stop();
        let (scl, sda) = s.signals();
        let d = decode_i2c(&scl, &sda, &I2cConfig::default()).unwrap();
        assert!(kinds(&d).contains(&I2cEventKind::Error(I2cError::IncompleteByte { bits: 3 })));
    }

    #[test]
    fn clock_stretch_detected() {
        let mut s = I2cSynth::new(5_000);
        s.start();
        for i in (0..8).rev() {
            let b = (0x20u8 << 1) >> i & 1 == 1;
            if i == 0 {
                s.bit_low_for(b, 50_000);
            } else {
                s.bit(b);
            }
        }
        s.bit(false);
        s.stop();
        let (scl, sda) = s.signals();
        let d = decode_i2c(&scl, &sda, &I2cConfig::default()).unwrap();
        let st: Vec<_> = d
            .events
            .iter()
            .filter_map(|e| match e.kind {
                I2cEventKind::ClockStretch { duration_ns } => Some(duration_ns),
                _ => None,
            })
            .collect();
        assert_eq!(st, vec![50_000]);
        assert_eq!(d.error_count(), 0);
    }

    #[test]
    fn glitch_on_scl_removed_and_reported() {
        let mut s = I2cSynth::new(5_000);
        s.start();
        s.byte(0x11 << 1, true);
        s.stop();
        // Insert a 20 ns spike on SCL while it is low in the middle of a bit.
        let fall = s.scl.iter().filter(|e| !e.1).nth(2).unwrap().0;
        let t = fall + 1_000;
        s.scl.push((t, true));
        s.scl.push((t + 20, false));
        s.scl.sort_by_key(|e| e.0);
        let (scl, sda) = s.signals();
        let d = decode_i2c(
            &scl,
            &sda,
            &I2cConfig {
                glitch_ns: 100,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(kinds(&d).contains(&I2cEventKind::Glitch { line: I2cLine::Scl }));
        assert_eq!(d.transactions[0].segments[0].address, 0x11);
        // Without the filter the spike is an extra clock.
        let d2 = decode_i2c(&scl, &sda, &I2cConfig::default()).unwrap();
        assert_ne!(d2.transactions[0].segments[0].address, 0x11);
    }

    #[test]
    fn timing_violation_reported() {
        let mut s = I2cSynth::new(1_000);
        s.start();
        s.byte(0x11 << 1, true);
        s.stop();
        let (scl, sda) = s.signals();
        let d = decode_i2c(
            &scl,
            &sda,
            &I2cConfig {
                timing: Some(I2cTiming::standard_mode()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(d.events.iter().any(|e| matches!(
            e.kind,
            I2cEventKind::Error(I2cError::Timing { what: "tLOW", .. })
        )));
        let ok = decode_i2c(
            &scl,
            &sda,
            &I2cConfig {
                timing: Some(I2cTiming {
                    min_scl_low_ns: 1_000,
                    min_scl_high_ns: 1_000,
                    min_data_setup_ns: 0,
                    min_start_hold_ns: 500,
                }),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(ok.error_count(), 0, "{:?}", ok.events);
    }

    #[test]
    fn missing_stop_at_end() {
        let mut s = I2cSynth::new(5_000);
        s.start();
        s.byte(0x11 << 1, true);
        let (scl, sda) = s.signals();
        let d = decode_i2c(&scl, &sda, &I2cConfig::default()).unwrap();
        assert!(!d.transactions[0].stopped);
        assert!(kinds(&d).contains(&I2cEventKind::Error(I2cError::MissingStop)));
    }

    #[test]
    fn no_level_is_error() {
        assert!(decode_i2c(
            &Signal::default(),
            &Signal::default(),
            &I2cConfig::default()
        )
        .is_err());
    }
}
