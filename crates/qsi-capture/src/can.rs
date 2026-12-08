// e200 fork only. Not an upstream QEMU file.

//! CAN frames from native event data, and the LIN position.
//!
//! FlexCAN and LINFlexD are not on the SIL harness: their pads show as
//! `periph` and carry no OBSERVE edges (e200-sil.rst, "UARTs and CAN").
//! CAN does have native event data: QEMU's `can-host-candump` object
//! writes every frame on a bus in the `candump -l` log format. This
//! module reads that log. Its timestamps are host wall-clock times taken
//! by QEMU, not simulation time, and are reported as such.
//!
//! LIN has no native event data: LINFlexD reaches the host through
//! `-serial` as a byte stream, without break, sync, PID or checksum
//! timing. [`lin_unsupported`] is the explicit refusal.

use crate::CaptureError;
use serde::Serialize;

/// SocketCAN identifier flags (linux/can.h), used in candump logs and in
/// LINKTYPE_CAN_SOCKETCAN headers.
pub const CAN_EFF_FLAG: u32 = 0x8000_0000;
pub const CAN_RTR_FLAG: u32 = 0x4000_0000;
pub const CAN_ERR_FLAG: u32 = 0x2000_0000;

/// One frame of a candump log.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CanFrame {
    /// Host wall-clock time from the log, nanoseconds since the UNIX epoch.
    pub wall_ns: i64,
    pub iface: String,
    /// Identifier without flags (11 or 29 bits; error class for errors).
    pub id: u32,
    pub extended: bool,
    pub rtr: bool,
    pub error: bool,
    /// CAN FD frame and its flags nibble (BRS 0x1, ESI 0x2).
    pub fd: bool,
    pub fd_flags: u8,
    /// Data length code requested by a remote frame.
    pub rtr_len: Option<u8>,
    pub data: Vec<u8>,
}

impl CanFrame {
    /// Identifier with SocketCAN flags, as in `struct can_frame`.
    pub fn can_id(&self) -> u32 {
        let mut id = self.id;
        if self.error {
            id |= CAN_ERR_FLAG;
        } else {
            if self.extended {
                id |= CAN_EFF_FLAG;
            }
            if self.rtr {
                id |= CAN_RTR_FLAG;
            }
        }
        id
    }
}

fn hex_bytes(s: &str) -> Result<Vec<u8>, String> {
    let s: String = s.chars().filter(|c| *c != '.').collect();
    if s.len() % 2 != 0 {
        return Err(format!("odd number of hex digits in {s}"));
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|e| e.to_string()))
        .collect()
}

/// Parse one `candump -l` line: `(SECONDS.MICROS) IFACE ID#DATA`, with
/// `ID#R[len]` for remote frames and `ID##F DATA` for CAN FD.
pub fn parse_candump_line(line: &str) -> Result<CanFrame, CaptureError> {
    let err = |m: &str| CaptureError::Format(format!("candump line {line:?}: {m}"));
    let mut parts = line.split_whitespace();
    let ts = parts.next().ok_or_else(|| err("empty"))?;
    let iface = parts.next().ok_or_else(|| err("no interface"))?;
    let body = parts.next().ok_or_else(|| err("no frame"))?;
    let ts = ts
        .strip_prefix('(')
        .and_then(|t| t.strip_suffix(')'))
        .ok_or_else(|| err("timestamp is not (SECONDS.MICROS)"))?;
    let (sec, frac) = ts.split_once('.').unwrap_or((ts, "0"));
    let sec: i64 = sec.parse().map_err(|_| err("bad seconds"))?;
    let digits = frac.len().min(9);
    let frac_ns: i64 = frac[..digits]
        .parse::<i64>()
        .map_err(|_| err("bad fraction"))?
        * 10i64.pow((9 - digits) as u32);
    let wall_ns = sec * 1_000_000_000 + frac_ns;

    if body.contains("###") {
        return Err(CaptureError::Unsupported(format!(
            "CAN XL frame in candump log: {line}"
        )));
    }
    let (id_text, rest) = body.split_once('#').ok_or_else(|| err("no '#'"))?;
    let raw_id = u32::from_str_radix(id_text, 16).map_err(|_| err("bad identifier"))?;
    let mut f = CanFrame {
        wall_ns,
        iface: iface.to_string(),
        ..Default::default()
    };
    if id_text.len() == 8 {
        if raw_id & CAN_ERR_FLAG != 0 {
            f.error = true;
            f.id = raw_id & 0x1FFF_FFFF;
        } else {
            f.extended = true;
            f.id = raw_id & 0x1FFF_FFFF;
        }
    } else if id_text.len() == 3 {
        f.id = raw_id;
    } else {
        return Err(err("identifier is neither 3 nor 8 hex digits"));
    }
    if let Some(fd) = rest.strip_prefix('#') {
        let mut chars = fd.chars();
        let flags = chars
            .next()
            .and_then(|c| c.to_digit(16))
            .ok_or_else(|| err("CAN FD flags nibble missing"))?;
        f.fd = true;
        f.fd_flags = flags as u8;
        f.data = hex_bytes(chars.as_str()).map_err(|m| err(&m))?;
        if f.data.len() > 64 {
            return Err(err("CAN FD payload over 64 bytes"));
        }
    } else if let Some(r) = rest.strip_prefix('R').or_else(|| rest.strip_prefix('r')) {
        f.rtr = true;
        if !r.is_empty() {
            let n = r
                .chars()
                .next()
                .and_then(|c| c.to_digit(16))
                .ok_or_else(|| err("bad remote length"))?;
            f.rtr_len = Some(n as u8);
        }
    } else {
        // A trailing _D is the len8_dlc of `candump -8`; it carries no data.
        let data = rest.split_once('_').map(|(d, _)| d).unwrap_or(rest);
        f.data = hex_bytes(data).map_err(|m| err(&m))?;
        if f.data.len() > 8 {
            return Err(err("classic CAN payload over 8 bytes"));
        }
    }
    Ok(f)
}

/// Parse a whole `candump -l` log; blank lines are skipped.
pub fn parse_candump(text: &str) -> Result<Vec<CanFrame>, CaptureError> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(parse_candump_line)
        .collect()
}

/// LIN decoding is refused: QEMU exposes no LIN event data.
pub fn lin_unsupported() -> CaptureError {
    CaptureError::Unsupported(
        "LIN: LINFlexD pads carry no OBSERVE edges and its host interface (-serial) \
         carries bytes only, without break, sync, PID or checksum framing"
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_extended_rtr_fd_and_error() {
        let log = "\
(1436509052.249713) vcan0 123#11223344
(1436509052.249800) vcan0 12345678#DEADBEEF
(1436509052.250000) vcan0 7FF#R
(1436509052.250001) vcan0 100#R4
(1436509052.300000) vcan0 321##1A1A2A3A4A5A6A7A8A9
(1436509052.400000) vcan0 20000080#0000000000000000
(1436509052.500000) vcan0 042#
";
        let f = parse_candump(log).unwrap();
        assert_eq!(f.len(), 7);
        assert_eq!(f[0].id, 0x123);
        assert_eq!(f[0].data, vec![0x11, 0x22, 0x33, 0x44]);
        assert_eq!(f[0].wall_ns, 1_436_509_052_249_713_000);
        assert!(f[1].extended);
        assert_eq!(f[1].can_id(), 0x1234_5678 | CAN_EFF_FLAG);
        assert!(f[2].rtr && f[2].rtr_len.is_none());
        assert_eq!(f[3].rtr_len, Some(4));
        assert!(f[4].fd);
        assert_eq!(f[4].fd_flags, 1);
        assert_eq!(f[4].data.len(), 9);
        assert!(f[5].error);
        assert_eq!(f[5].can_id(), 0x2000_0080);
        assert!(f[6].data.is_empty());
    }

    #[test]
    fn bad_lines_are_errors() {
        assert!(parse_candump_line("1.0 vcan0 123#11").is_err());
        assert!(parse_candump_line("(1.0) vcan0 12#11").is_err());
        assert!(parse_candump_line("(1.0) vcan0 123#112").is_err());
        assert!(parse_candump_line("(1.0) vcan0 123#112233445566778899").is_err());
        assert!(matches!(
            parse_candump_line("(1.0) vcan0 123###1122"),
            Err(CaptureError::Unsupported(_))
        ));
    }

    #[test]
    fn lin_is_explicitly_unsupported() {
        assert!(matches!(lin_unsupported(), CaptureError::Unsupported(m) if m.starts_with("LIN")));
    }
}
