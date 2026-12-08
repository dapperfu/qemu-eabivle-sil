// e200 fork only. Not an upstream QEMU file.

//! PCAP export of decoded bus transactions.
//!
//! Only buses with a registered link-layer type are written:
//!
//! - I2C: `LINKTYPE_I2C_LINUX` (209). Per tcpdump.org's
//!   LINKTYPE_I2C_LINUX page, each packet is one octet of bus number (low
//!   7 bits) with the event flag in bit 7, four octets of big-endian
//!   flags (0x00000001 = read), one octet whose upper 7 bits hold the
//!   7-bit target address, then the message data. One packet is one
//!   addressed segment (START or repeated START up to the next), the
//!   Linux `i2c_msg` unit. ACK/NACK bits, clock stretching and timing
//!   have no field and are reported as lost; 10-bit addresses do not fit.
//! - CAN: `LINKTYPE_CAN_SOCKETCAN` (227). Per tcpdump.org's page: four
//!   octets of big-endian identifier with EFF/RTR/ERR flags, one octet of
//!   payload length, one octet of FD flags (FDF 0x04 marks CAN FD), one
//!   reserved octet, one len8_dlc octet, then the payload.
//!
//! SPI, UART and PWM have no suitable LINKTYPE; [`pcap_unsupported`] is
//! the explicit refusal. Classic pcap with nanosecond timestamps (magic
//! 0xa1b23c4d) is written rather than pcapng: one link type per file is
//! all these exports need, and every reader of pcapng reads it.
//!
//! I2C packet times are simulation time since the capture origin; CAN
//! packet times are the host wall-clock times of the candump log.

use crate::can::{CanFrame, CAN_ERR_FLAG};
use crate::i2c::I2cTransaction;
use crate::{CaptureError, ExportReport, LossKind};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

pub const LINKTYPE_I2C_LINUX: u32 = 209;
pub const LINKTYPE_CAN_SOCKETCAN: u32 = 227;
const PCAP_MAGIC_NS: u32 = 0xa1b2_3c4d;
const SNAPLEN: u32 = 65_535;

struct PcapWriter {
    out: BufWriter<File>,
    negative: u64,
}

impl PcapWriter {
    fn create(path: &Path, linktype: u32) -> Result<Self, CaptureError> {
        let mut out = BufWriter::new(File::create(path)?);
        out.write_all(&PCAP_MAGIC_NS.to_le_bytes())?;
        out.write_all(&2u16.to_le_bytes())?;
        out.write_all(&4u16.to_le_bytes())?;
        out.write_all(&0i32.to_le_bytes())?;
        out.write_all(&0u32.to_le_bytes())?;
        out.write_all(&SNAPLEN.to_le_bytes())?;
        out.write_all(&linktype.to_le_bytes())?;
        Ok(Self { out, negative: 0 })
    }

    fn packet(&mut self, t_ns: i64, data: &[u8]) -> Result<(), CaptureError> {
        if t_ns < 0 {
            self.negative += 1;
        }
        let t = t_ns.max(0) as u64;
        let sec = u32::try_from(t / 1_000_000_000)
            .map_err(|_| CaptureError::Format("pcap timestamp beyond 2106".into()))?;
        let nsec = (t % 1_000_000_000) as u32;
        let len = u32::try_from(data.len())
            .map_err(|_| CaptureError::Format("pcap packet too long".into()))?;
        self.out.write_all(&sec.to_le_bytes())?;
        self.out.write_all(&nsec.to_le_bytes())?;
        self.out.write_all(&len.to_le_bytes())?;
        self.out.write_all(&len.to_le_bytes())?;
        self.out.write_all(data)?;
        Ok(())
    }

    fn finish(mut self, report: &mut ExportReport) -> Result<(), CaptureError> {
        self.out.flush()?;
        report.add(
            LossKind::Resampled,
            None,
            self.negative,
            "negative times written as 0",
        );
        Ok(())
    }
}

/// Write decoded I2C transactions as LINKTYPE_I2C_LINUX packets on bus
/// `bus` (0-127), one per addressed segment.
pub fn write_pcap_i2c(
    path: impl AsRef<Path>,
    transactions: &[I2cTransaction],
    bus: u8,
) -> Result<ExportReport, CaptureError> {
    if bus > 0x7F {
        return Err(CaptureError::Format(format!(
            "I2C bus number {bus} does not fit in 7 bits"
        )));
    }
    let mut report = ExportReport::new("pcap-i2c");
    let mut w = PcapWriter::create(path.as_ref(), LINKTYPE_I2C_LINUX)?;
    let mut acks = 0u64;
    let mut nacked = 0u64;
    let mut ten_bit = 0u64;
    let mut errors = 0u64;
    for tr in transactions {
        errors += tr.errors;
        for seg in &tr.segments {
            let flags: u32 = u32::from(seg.read);
            let mut pkt = Vec::with_capacity(6 + seg.data.len());
            pkt.push(bus);
            pkt.extend_from_slice(&flags.to_be_bytes());
            pkt.push(seg.address << 1);
            pkt.extend_from_slice(&seg.data);
            w.packet(seg.start_ns, &pkt)?;
            report.records += 1;
            acks += 1 + seg.acks.len() as u64;
            nacked += u64::from(!seg.address_ack);
            ten_bit += u64::from(seg.address & 0x7C == 0x78);
        }
    }
    w.finish(&mut report)?;
    report.add(
        LossKind::ProtocolDetail,
        None,
        acks,
        "ACK/NACK bits have no field in LINKTYPE_I2C_LINUX",
    );
    report.add(
        LossKind::ProtocolDetail,
        None,
        nacked,
        "segments whose address was not acknowledged are written as ordinary messages",
    );
    report.add(
        LossKind::ProtocolDetail,
        None,
        ten_bit,
        "10-bit address headers written as their first byte only",
    );
    report.add(
        LossKind::ProtocolDetail,
        None,
        errors,
        "decoder errors (timing, incomplete bytes, missing STOP) are not carried",
    );
    Ok(report)
}

/// Write CAN frames as LINKTYPE_CAN_SOCKETCAN packets.
pub fn write_pcap_can(
    path: impl AsRef<Path>,
    frames: &[CanFrame],
) -> Result<ExportReport, CaptureError> {
    let mut report = ExportReport::new("pcap-can");
    let mut w = PcapWriter::create(path.as_ref(), LINKTYPE_CAN_SOCKETCAN)?;
    for f in frames {
        let mut pkt = Vec::with_capacity(16);
        pkt.extend_from_slice(&f.can_id().to_be_bytes());
        if f.fd {
            pkt.push(f.data.len() as u8);
            pkt.push((f.fd_flags & 0x03) | 0x04);
            pkt.push(0);
            pkt.push(0);
            pkt.extend_from_slice(&f.data);
        } else {
            let len = if f.rtr {
                f.rtr_len.unwrap_or(0)
            } else if f.can_id() & CAN_ERR_FLAG != 0 {
                8
            } else {
                f.data.len() as u8
            };
            pkt.push(len);
            pkt.push(0);
            pkt.push(0);
            pkt.push(0);
            let mut data = [0u8; 8];
            let n = f.data.len().min(8);
            data[..n].copy_from_slice(&f.data[..n]);
            pkt.extend_from_slice(&data);
        }
        w.packet(f.wall_ns, &pkt)?;
        report.records += 1;
    }
    w.finish(&mut report)?;
    Ok(report)
}

/// PCAP is refused for buses without a suitable link-layer type.
pub fn pcap_unsupported(protocol: &str) -> CaptureError {
    CaptureError::Unsupported(format!(
        "PCAP for {protocol}: no registered LINKTYPE carries it; use the decoder's JSON output"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i2c::{decode_i2c, I2cConfig, I2cSynth};

    fn tmp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("qsi-pcap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    /// Minimal pcap reader for the round trip: (linktype, [(t_ns, data)]).
    fn read_pcap(path: &Path) -> (u32, Vec<(u64, Vec<u8>)>) {
        let b = std::fs::read(path).unwrap();
        let u32le = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        assert_eq!(u32le(0), PCAP_MAGIC_NS);
        let linktype = u32le(20);
        let mut o = 24;
        let mut pkts = Vec::new();
        while o < b.len() {
            let t = u64::from(u32le(o)) * 1_000_000_000 + u64::from(u32le(o + 4));
            let len = u32le(o + 8) as usize;
            assert_eq!(len, u32le(o + 12) as usize);
            pkts.push((t, b[o + 16..o + 16 + len].to_vec()));
            o += 16 + len;
        }
        (linktype, pkts)
    }

    #[test]
    fn i2c_round_trip() {
        let mut s = I2cSynth::new(5_000);
        s.start();
        s.byte(0x50 << 1, true);
        s.byte(0x10, true);
        s.start();
        s.byte((0x50 << 1) | 1, true);
        s.byte(0xA5, false);
        s.stop();
        let (scl, sda) = s.signals();
        let d = decode_i2c(&scl, &sda, &I2cConfig::default()).unwrap();
        let p = tmp("i2c.pcap");
        let r = write_pcap_i2c(&p, &d.transactions, 3).unwrap();
        assert_eq!(r.records, 2);
        assert!(r.count(LossKind::ProtocolDetail) > 0);
        let (lt, pkts) = read_pcap(&p);
        assert_eq!(lt, LINKTYPE_I2C_LINUX);
        assert_eq!(pkts[0].1, vec![3, 0, 0, 0, 0, 0xA0, 0x10]);
        assert_eq!(pkts[1].1, vec![3, 0, 0, 0, 1, 0xA0, 0xA5]);
        assert_eq!(pkts[0].0, d.transactions[0].segments[0].start_ns as u64);
        assert!(write_pcap_i2c(&p, &d.transactions, 200).is_err());
    }

    #[test]
    fn can_round_trip() {
        let frames = crate::can::parse_candump(
            "(10.000001) vcan0 123#1122\n(10.5) vcan0 12345678#R2\n(11.0) vcan0 321##3AABB\n",
        )
        .unwrap();
        let p = tmp("can.pcap");
        let r = write_pcap_can(&p, &frames).unwrap();
        assert!(r.is_lossless());
        let (lt, pkts) = read_pcap(&p);
        assert_eq!(lt, LINKTYPE_CAN_SOCKETCAN);
        assert_eq!(pkts[0].0, 10_000_001_000);
        assert_eq!(
            pkts[0].1,
            vec![0, 0, 1, 0x23, 2, 0, 0, 0, 0x11, 0x22, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(&pkts[1].1[..5], &[0xD2, 0x34, 0x56, 0x78, 2]);
        assert_eq!(pkts[2].1, vec![0, 0, 3, 0x21, 2, 0x07, 0, 0, 0xAA, 0xBB]);
    }

    #[test]
    fn other_buses_refused() {
        assert!(matches!(
            pcap_unsupported("SPI"),
            CaptureError::Unsupported(_)
        ));
    }
}
