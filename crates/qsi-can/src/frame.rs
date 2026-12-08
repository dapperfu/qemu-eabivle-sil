// e200 fork only. Not an upstream QEMU file.

//! A classic CAN 2.0 frame, independent of SocketCAN and of the wire.

use std::fmt;
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum FrameError {
    #[error("standard identifier {0:#x} is wider than 11 bits")]
    StandardId(u32),
    #[error("extended identifier {0:#x} is wider than 29 bits")]
    ExtendedId(u32),
    #[error("a classic CAN frame carries at most 8 data bytes, not {0}")]
    Length(usize),
    #[error("cannot read a CAN frame from {0:?}: {1}")]
    Parse(String, &'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CanId {
    /// 11-bit identifier.
    Standard(u16),
    /// 29-bit identifier.
    Extended(u32),
}

impl CanId {
    pub fn standard(id: u32) -> Result<Self, FrameError> {
        if id > 0x7FF {
            return Err(FrameError::StandardId(id));
        }
        Ok(Self::Standard(id as u16))
    }

    pub fn extended(id: u32) -> Result<Self, FrameError> {
        if id > 0x1FFF_FFFF {
            return Err(FrameError::ExtendedId(id));
        }
        Ok(Self::Extended(id))
    }

    pub fn raw(self) -> u32 {
        match self {
            Self::Standard(id) => u32::from(id),
            Self::Extended(id) => id,
        }
    }

    pub fn is_extended(self) -> bool {
        matches!(self, Self::Extended(_))
    }
}

/// A data or remote frame. `dlc` is the wire DLC (0 to 15); a data frame
/// carries `min(dlc, 8)` bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CanFrame {
    pub id: CanId,
    pub rtr: bool,
    pub dlc: u8,
    pub data: [u8; 8],
}

impl CanFrame {
    pub fn data(id: CanId, bytes: &[u8]) -> Result<Self, FrameError> {
        if bytes.len() > 8 {
            return Err(FrameError::Length(bytes.len()));
        }
        let mut data = [0u8; 8];
        data[..bytes.len()].copy_from_slice(bytes);
        Ok(Self {
            id,
            rtr: false,
            dlc: bytes.len() as u8,
            data,
        })
    }

    pub fn remote(id: CanId, dlc: u8) -> Result<Self, FrameError> {
        if dlc > 8 {
            return Err(FrameError::Length(usize::from(dlc)));
        }
        Ok(Self {
            id,
            rtr: true,
            dlc,
            data: [0u8; 8],
        })
    }

    /// Bytes on the wire: none for a remote frame.
    pub fn payload(&self) -> &[u8] {
        if self.rtr {
            &[]
        } else {
            &self.data[..usize::from(self.dlc.min(8))]
        }
    }

    /// candump spelling: `123#DEADBEEF`, `18FF0001#01`, `123#R2`. Three hex
    /// digits make a standard identifier, eight an extended one.
    pub fn parse(text: &str) -> Result<Self, FrameError> {
        let bad = |why| FrameError::Parse(text.to_string(), why);
        let (id_text, body) = text.trim().split_once('#').ok_or(bad("no '#'"))?;
        let raw = u32::from_str_radix(id_text, 16).map_err(|_| bad("identifier is not hex"))?;
        let id = match id_text.len() {
            3 => CanId::standard(raw)?,
            8 => CanId::extended(raw)?,
            _ => return Err(bad("identifier is 3 or 8 hex digits")),
        };
        if let Some(len) = body.strip_prefix(['R', 'r']) {
            let dlc = if len.is_empty() {
                0
            } else {
                len.parse::<u8>().map_err(|_| bad("remote length"))?
            };
            return Self::remote(id, dlc);
        }
        let hex: String = body.chars().filter(|c| *c != '.').collect();
        if hex.len() % 2 != 0 {
            return Err(bad("odd number of data digits"));
        }
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
            .collect::<Result<Vec<u8>, _>>()
            .map_err(|_| bad("data is not hex"))?;
        Self::data(id, &bytes)
    }
}

impl fmt::Display for CanFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.id {
            CanId::Standard(id) => write!(f, "{id:03X}#")?,
            CanId::Extended(id) => write!(f, "{id:08X}#")?,
        }
        if self.rtr {
            return write!(f, "R{}", self.dlc);
        }
        for byte in self.payload() {
            write!(f, "{byte:02X}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candump_spelling_round_trips() {
        for text in ["123#DEADBEEF", "18FF0001#01", "7FF#", "123#R2"] {
            assert_eq!(CanFrame::parse(text).unwrap().to_string(), text);
        }
    }

    #[test]
    fn rejects_wide_identifiers_and_long_data() {
        assert_eq!(CanId::standard(0x800), Err(FrameError::StandardId(0x800)));
        assert!(CanFrame::parse("123#00112233445566778899").is_err());
        assert!(CanFrame::parse("1234#00").is_err());
    }
}
