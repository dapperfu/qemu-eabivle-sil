// SPDX-License-Identifier: GPL-2.0-or-later
//! I2C and SPI transactions as scenario stimuli.
//!
//! e200 fork only. Not an upstream QEMU file.
//!
//! A bus stimulus compiles to timed digital drives from its `at` time, so
//! it plays in lockstep virtual time like any other stimulus. The
//! controller side is driven; what the target answers (ACK bits, read
//! data, MISO) is not checked here: record the lines and assert on them.
//!
//! I2C lines are driven open-drain (`open-drain-low` / `open-drain-release`)
//! and rely on the board's pull-ups; SPI lines are driven push-pull and
//! released when the transfer ends.

use crate::exec::Op;
use qsi_client::DigitalState;
use serde::Deserialize;

/// One I2C transaction: start, address, written bytes, read bytes, stop.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct I2cAction {
    /// SDA signal name.
    pub sda: String,
    /// SCL signal name.
    pub scl: String,
    /// Bus clock, `100kHz`.
    pub frequency: String,
    /// 7-bit target address.
    pub address: u8,
    /// Bytes written after the address (write direction).
    #[serde(default)]
    pub write: Vec<u8>,
    /// Bytes read after a (repeated) start in the read direction. The
    /// controller ACKs each byte but the last, which it NACKs.
    #[serde(default)]
    pub read: u32,
}

/// One SPI transfer under one chip select.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpiAction {
    /// Clock signal name.
    pub sck: String,
    /// Controller-out signal name.
    pub mosi: String,
    /// Chip-select signal name.
    pub cs: String,
    /// Bit clock, `1MHz`.
    pub frequency: String,
    /// Clock mode 0 to 3 (CPOL = bit 1, CPHA = bit 0). Default 0.
    #[serde(default)]
    pub mode: u8,
    /// Bits per word, 1 to 32, sent most significant first. Default 8.
    #[serde(default = "eight")]
    pub bits: u8,
    /// Chip select is active low. Default true.
    #[serde(default = "yes")]
    pub cs_active_low: bool,
    /// Words to send.
    pub data: Vec<u32>,
}

fn eight() -> u8 {
    8
}

fn yes() -> bool {
    true
}

fn drive(out: &mut Vec<(i64, Op)>, t: i64, pin: &str, state: DigitalState) {
    out.push((
        t,
        Op::Digital {
            pin: pin.to_string(),
            state,
        },
    ));
}

fn half_period(field: &str, frequency: &str) -> Result<i64, String> {
    let period =
        qsi_protocol::parse_period_ns(frequency).map_err(|e| format!("{field}.frequency: {e}"))?;
    let half = period / 2;
    if half < 2 {
        return Err(format!(
            "{field}.frequency: a half period under 2 ns cannot be played"
        ));
    }
    Ok(half)
}

/// Compile an I2C transaction to (offset, drive) pairs from offset 0.
///
/// Each bit occupies one period: SDA changes a quarter period after SCL
/// falls, SCL is released at the half period and pulled low again at the
/// end of the bit.
///
/// # Errors
///
/// A frequency that cannot be played, an address over 7 bits, nothing to
/// transfer, or SDA and SCL naming the same signal.
// Implements: SRS084
pub fn i2c_ops(field: &str, b: &I2cAction) -> Result<Vec<(i64, Op)>, String> {
    let f = format!("{field}.i2c");
    if b.address > 0x7f {
        return Err(format!("{f}.address 0x{:x} is over 7 bits", b.address));
    }
    if b.write.is_empty() && b.read == 0 {
        return Err(format!("{f}: give write bytes, read, or both"));
    }
    if b.sda == b.scl {
        return Err(format!("{f}: sda and scl are the same signal"));
    }
    let h = half_period(&f, &b.frequency)?;
    let q = h / 2;
    let low = DigitalState::OpenDrainLow;
    let rel = DigitalState::OpenDrainRelease;
    let mut out = Vec::new();
    let (sda, scl) = (b.sda.as_str(), b.scl.as_str());

    // Idle: both released.
    drive(&mut out, 0, sda, rel);
    drive(&mut out, 0, scl, rel);
    let mut t = h;

    // START (or repeated START): SDA falls while SCL is high, then SCL falls.
    let start = |out: &mut Vec<(i64, Op)>, t: &mut i64, repeated: bool| {
        if repeated {
            drive(out, *t + q, sda, rel);
            drive(out, *t + h, scl, rel);
            *t += 2 * h;
        }
        drive(out, *t, sda, low);
        drive(out, *t + h, scl, low);
        *t += 2 * h;
    };
    // One bit: SDA set a quarter period into SCL low, SCL high for a half.
    let bit = |out: &mut Vec<(i64, Op)>, t: &mut i64, one: bool| {
        drive(out, *t + q, sda, if one { rel } else { low });
        drive(out, *t + h, scl, rel);
        drive(out, *t + 2 * h, scl, low);
        *t += 2 * h;
    };
    let byte = |out: &mut Vec<(i64, Op)>, t: &mut i64, v: u8, ack_bit: bool| {
        for i in (0..8).rev() {
            bit(out, t, (v >> i) & 1 == 1);
        }
        // Ninth bit: released (the target ACKs) or driven by the controller.
        bit(out, t, ack_bit);
    };

    let mut first = true;
    if !b.write.is_empty() {
        start(&mut out, &mut t, false);
        first = false;
        byte(&mut out, &mut t, b.address << 1, true);
        for v in &b.write {
            byte(&mut out, &mut t, *v, true);
        }
    }
    if b.read > 0 {
        start(&mut out, &mut t, !first);
        byte(&mut out, &mut t, (b.address << 1) | 1, true);
        for n in 0..b.read {
            // Release SDA for the target's byte, then ACK (low) or NACK.
            byte(&mut out, &mut t, 0xff, n + 1 == b.read);
        }
    }
    // STOP: SDA low, SCL released, then SDA released while SCL is high.
    drive(&mut out, t + q, sda, low);
    drive(&mut out, t + h, scl, rel);
    drive(&mut out, t + h + q, sda, rel);
    let end = t + 2 * h;
    out.push((end, Op::Release { pin: sda.into() }));
    out.push((end, Op::Release { pin: scl.into() }));
    Ok(out)
}

/// Compile an SPI transfer to (offset, drive) pairs from offset 0.
///
/// # Errors
///
/// A frequency that cannot be played, a mode over 3, a word length
/// outside 1 to 32, a word wider than the word length, no data, or two
/// lines naming the same signal.
// Implements: SRS084
pub fn spi_ops(field: &str, b: &SpiAction) -> Result<Vec<(i64, Op)>, String> {
    let f = format!("{field}.spi");
    if b.mode > 3 {
        return Err(format!("{f}.mode {} is not 0-3", b.mode));
    }
    if b.bits == 0 || b.bits > 32 {
        return Err(format!("{f}.bits {} is not 1-32", b.bits));
    }
    if b.data.is_empty() {
        return Err(format!("{f}.data is empty"));
    }
    if b.bits < 32 {
        if let Some(w) = b.data.iter().find(|w| **w >> b.bits != 0) {
            return Err(format!("{f}.data 0x{w:x} is wider than {} bits", b.bits));
        }
    }
    if b.sck == b.mosi || b.sck == b.cs || b.mosi == b.cs {
        return Err(format!("{f}: sck, mosi and cs are distinct signals"));
    }
    let h = half_period(&f, &b.frequency)?;
    let q = h / 2;
    let cpol = b.mode & 2 != 0;
    let cpha = b.mode & 1 != 0;
    let lvl = |v: bool| {
        if v {
            DigitalState::High
        } else {
            DigitalState::Low
        }
    };
    let (sck, mosi, cs) = (b.sck.as_str(), b.mosi.as_str(), b.cs.as_str());
    let mut out = Vec::new();

    drive(&mut out, 0, sck, lvl(cpol));
    // Inactive chip select is high when it is active low.
    drive(&mut out, 0, cs, lvl(b.cs_active_low));
    drive(&mut out, 0, mosi, DigitalState::Low);
    let mut t = h;
    drive(&mut out, t, cs, lvl(!b.cs_active_low));
    t += h;
    for w in &b.data {
        for i in (0..b.bits).rev() {
            let one = (w >> i) & 1 == 1;
            if cpha {
                // Data changes after the leading edge; sampled on the trailing.
                drive(&mut out, t, sck, lvl(!cpol));
                drive(&mut out, t + q, mosi, lvl(one));
                drive(&mut out, t + h, sck, lvl(cpol));
            } else {
                // Data set before the leading edge; sampled on it.
                drive(&mut out, t, mosi, lvl(one));
                drive(&mut out, t + h, sck, lvl(!cpol));
                drive(&mut out, t + 2 * h - q, sck, lvl(cpol));
            }
            t += 2 * h;
        }
    }
    drive(&mut out, t, cs, lvl(b.cs_active_low));
    let end = t + h;
    for pin in [sck, mosi, cs] {
        out.push((end, Op::Release { pin: pin.into() }));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use qsi_capture::{
        decode_i2c, decode_spi, I2cConfig, I2cError, I2cEventKind, Signal, SpiConfig,
    };

    /// Level history of one pin: open-drain release and Release read high
    /// (pull-up); push-pull drives read as driven.
    fn signal(ops: &[(i64, Op)], pin: &str, idle: bool) -> Signal {
        let mut edges = Vec::new();
        for (t, op) in ops {
            let level = match op {
                Op::Digital { pin: p, state } if p == pin => {
                    !matches!(state, DigitalState::Low | DigitalState::OpenDrainLow)
                }
                Op::Release { pin: p } if p == pin => idle,
                _ => continue,
            };
            edges.push((*t + 1, level));
        }
        Signal::from_levels(idle, &edges)
    }

    fn i2c(write: Vec<u8>, read: u32) -> I2cAction {
        I2cAction {
            sda: "sda".into(),
            scl: "scl".into(),
            frequency: "100kHz".into(),
            address: 0x50,
            write,
            read,
        }
    }

    // Verifies: SRS084
    #[test]
    fn bus_i2c_write_decodes_as_written() {
        let ops = i2c_ops("s", &i2c(vec![0x00, 0x12, 0xa5], 0)).unwrap();
        let d = decode_i2c(
            &signal(&ops, "scl", true),
            &signal(&ops, "sda", true),
            &I2cConfig::default(),
        )
        .unwrap();
        // No target is attached, so every byte is NACKed; nothing else is wrong.
        for e in &d.events {
            if let I2cEventKind::Error(err) = &e.kind {
                assert!(
                    matches!(
                        err,
                        I2cError::AddressNack { .. } | I2cError::WriteNack { .. }
                    ),
                    "{err:?}"
                );
            }
        }
        assert_eq!(d.transactions.len(), 1);
        let tr = &d.transactions[0];
        assert!(tr.stopped);
        assert_eq!(tr.segments.len(), 1);
        assert_eq!(tr.segments[0].address, 0x50);
        assert!(!tr.segments[0].read);
        assert_eq!(tr.segments[0].data, vec![0x00, 0x12, 0xa5]);
    }

    // Verifies: SRS084
    #[test]
    fn bus_i2c_write_then_read_uses_repeated_start() {
        let ops = i2c_ops("s", &i2c(vec![0x10], 2)).unwrap();
        let d = decode_i2c(
            &signal(&ops, "scl", true),
            &signal(&ops, "sda", true),
            &I2cConfig::default(),
        )
        .unwrap();
        assert_eq!(d.transactions.len(), 1);
        let segs = &d.transactions[0].segments;
        assert_eq!(segs.len(), 2);
        assert!(segs[1].read);
        assert_eq!(segs[1].address, 0x50);
        // No target answers in this test, so the bus floats high.
        assert_eq!(segs[1].data, vec![0xff, 0xff]);
        assert_eq!(segs[1].acks, vec![true, false]);
    }

    // Verifies: SRS084
    #[test]
    fn bus_spi_all_modes_decode_as_written() {
        for mode in 0..4u8 {
            let a = SpiAction {
                sck: "sck".into(),
                mosi: "mosi".into(),
                cs: "cs".into(),
                frequency: "1MHz".into(),
                mode,
                bits: 8,
                cs_active_low: true,
                data: vec![0x9f, 0x00, 0x5a],
            };
            let ops = spi_ops("s", &a).unwrap();
            let cfg = SpiConfig {
                mode,
                ..SpiConfig::default()
            };
            let d = decode_spi(
                &signal(&ops, "sck", mode & 2 != 0),
                Some(&signal(&ops, "mosi", false)),
                None,
                Some(&signal(&ops, "cs", true)),
                &cfg,
            )
            .unwrap();
            assert_eq!(d.error_count(), 0, "mode {mode}: {:?}", d.events);
            assert_eq!(d.transactions.len(), 1, "mode {mode}");
            assert_eq!(
                d.transactions[0].mosi,
                vec![0x9f, 0x00, 0x5a],
                "mode {mode}"
            );
        }
    }

    // Verifies: SRS084
    #[test]
    fn bus_bad_parameters_are_refused() {
        let mut a = i2c(vec![1], 0);
        a.address = 0x80;
        assert!(i2c_ops("s", &a).unwrap_err().contains("7 bits"));
        assert!(i2c_ops("s", &i2c(vec![], 0))
            .unwrap_err()
            .contains("give write"));
        let mut a = i2c(vec![1], 0);
        a.frequency = "1GHz".into();
        assert!(i2c_ops("s", &a).is_err());
        let s = SpiAction {
            sck: "a".into(),
            mosi: "b".into(),
            cs: "c".into(),
            frequency: "1MHz".into(),
            mode: 4,
            bits: 8,
            cs_active_low: true,
            data: vec![1],
        };
        assert!(spi_ops("s", &s).unwrap_err().contains("mode"));
        let s = SpiAction {
            mode: 0,
            bits: 4,
            data: vec![0x10],
            ..s
        };
        assert!(spi_ops("s", &s).unwrap_err().contains("wider"));
    }
}
