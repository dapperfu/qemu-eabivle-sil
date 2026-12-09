// e200 fork only. Not an upstream QEMU file.

//! Classic CAN bit coding (ISO 11898-1): field layout, CRC-15 and bit
//! stuffing. A level is `true` when recessive (logic 1, pad high) and
//! `false` when dominant (logic 0, pad low).

use crate::frame::{CanFrame, CanId};

pub const RECESSIVE: bool = true;
pub const DOMINANT: bool = false;

/// Unstuffed bits before the data field: SOF to the last DLC bit.
const HEADER_STANDARD: usize = 19;
const HEADER_EXTENDED: usize = 39;
const CRC_BITS: usize = 15;
/// CRC delimiter, ACK slot, ACK delimiter and seven EOF bits, as a
/// transmitter sends them.
pub const TAIL_BITS: usize = 10;

/// CRC-15-CAN (polynomial 0x4599) over `bits`, most significant first.
pub fn crc15(bits: &[bool]) -> u16 {
    let mut crc: u16 = 0;
    for &bit in bits {
        let feedback = bit ^ ((crc & 0x4000) != 0);
        crc = (crc << 1) & 0x7FFF;
        if feedback {
            crc ^= 0x4599;
        }
    }
    crc
}

fn push_bits(out: &mut Vec<bool>, value: u32, count: usize) {
    for shift in (0..count).rev() {
        out.push((value >> shift) & 1 != 0);
    }
}

/// SOF to the last CRC bit, before stuffing.
// Implements: SRS060
pub fn unstuffed_bits(frame: &CanFrame) -> Vec<bool> {
    let mut bits = Vec::with_capacity(HEADER_EXTENDED + 64 + CRC_BITS);
    bits.push(DOMINANT); /* SOF */
    match frame.id {
        CanId::Standard(id) => {
            push_bits(&mut bits, u32::from(id), 11);
            bits.push(frame.rtr);
            bits.push(DOMINANT); /* IDE */
            bits.push(DOMINANT); /* r0 */
        }
        CanId::Extended(id) => {
            push_bits(&mut bits, id >> 18, 11);
            bits.push(RECESSIVE); /* SRR */
            bits.push(RECESSIVE); /* IDE */
            push_bits(&mut bits, id & 0x3_FFFF, 18);
            bits.push(frame.rtr);
            bits.push(DOMINANT); /* r1 */
            bits.push(DOMINANT); /* r0 */
        }
    }
    push_bits(&mut bits, u32::from(frame.dlc), 4);
    for &byte in frame.payload() {
        push_bits(&mut bits, u32::from(byte), 8);
    }
    let crc = crc15(&bits);
    push_bits(&mut bits, u32::from(crc), CRC_BITS);
    bits
}

/// Insert a complementary bit after every five equal bits.
// Implements: SRS060
pub fn stuff(bits: &[bool]) -> Vec<bool> {
    let mut out = Vec::with_capacity(bits.len() + bits.len() / 4);
    let mut last = RECESSIVE;
    let mut run = 0u8;
    for &bit in bits {
        if run > 0 && bit == last {
            run += 1;
        } else {
            last = bit;
            run = 1;
        }
        out.push(bit);
        if run == 5 {
            last = !bit;
            run = 1;
            out.push(last);
        }
    }
    out
}

/// SOF to the last CRC bit with stuff bits: the part of a frame a
/// transmitter sends under the stuffing rule.
pub fn stuffed_bits(frame: &CanFrame) -> Vec<bool> {
    stuff(&unstuffed_bits(frame))
}

/// Every level a transmitter puts on its TX pad for one frame: the stuffed
/// part, then the recessive CRC delimiter, ACK slot, ACK delimiter and EOF.
pub fn wire_bits(frame: &CanFrame) -> Vec<bool> {
    let mut bits = stuffed_bits(frame);
    bits.extend(std::iter::repeat_n(RECESSIVE, TAIL_BITS));
    bits
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destuffed {
    Bit(bool),
    /// A stuff bit, dropped.
    Stuff,
    /// A sixth equal bit.
    Violation,
}

/// Removes stuff bits from sampled levels, starting at SOF.
#[derive(Clone, Debug, Default)]
pub struct Destuffer {
    last: bool,
    run: u8,
}

impl Destuffer {
    // Implements: SRS060
    pub fn push(&mut self, level: bool) -> Destuffed {
        if self.run == 5 {
            if level == self.last {
                return Destuffed::Violation;
            }
            self.last = level;
            self.run = 1;
            return Destuffed::Stuff;
        }
        if self.run > 0 && level == self.last {
            self.run += 1;
        } else {
            self.last = level;
            self.run = 1;
        }
        Destuffed::Bit(level)
    }

    /// The next level on the wire is a stuff bit.
    pub fn stuff_pending(&self) -> bool {
        self.run == 5
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Parsed {
    More,
    /// The last CRC bit arrived. `crc_ok` is false when the received CRC
    /// does not match the bits before it.
    Done {
        frame: CanFrame,
        crc_ok: bool,
    },
}

/// Collects unstuffed bits from SOF and reports the frame once its length,
/// known from IDE, RTR and DLC, has been reached.
#[derive(Clone, Debug, Default)]
pub struct FrameParser {
    bits: Vec<bool>,
}

impl FrameParser {
    /// Unstuffed bits taken so far; also the index of the next one.
    pub fn len(&self) -> usize {
        self.bits.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bits.is_empty()
    }

    fn field(&self, from: usize, count: usize) -> u32 {
        self.bits[from..from + count]
            .iter()
            .fold(0, |acc, &bit| (acc << 1) | u32::from(bit))
    }

    fn extended(&self) -> Option<bool> {
        self.bits.get(13).copied()
    }

    fn header(&self) -> Option<usize> {
        self.extended().map(|ext| {
            if ext {
                HEADER_EXTENDED
            } else {
                HEADER_STANDARD
            }
        })
    }

    // Implements: SRS060
    pub fn push(&mut self, bit: bool) -> Parsed {
        self.bits.push(bit);
        let Some(header) = self.header() else {
            return Parsed::More;
        };
        if self.bits.len() < header {
            return Parsed::More;
        }
        let ext = header == HEADER_EXTENDED;
        let rtr = self.bits[if ext { 32 } else { 12 }];
        let dlc = self.field(header - 4, 4) as u8;
        let data_len = if rtr { 0 } else { usize::from(dlc.min(8)) };
        let crc_at = header + 8 * data_len;
        if self.bits.len() < crc_at + CRC_BITS {
            return Parsed::More;
        }
        let id = if ext {
            CanId::Extended((self.field(1, 11) << 18) | self.field(14, 18))
        } else {
            CanId::Standard(self.field(1, 11) as u16)
        };
        let mut data = [0u8; 8];
        for (i, byte) in data.iter_mut().enumerate().take(data_len) {
            *byte = self.field(header + 8 * i, 8) as u8;
        }
        let crc_ok = u32::from(crc15(&self.bits[..crc_at])) == self.field(crc_at, CRC_BITS);
        Parsed::Done {
            frame: CanFrame { id, rtr, dlc, data },
            crc_ok,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(wire: &[bool]) -> Option<(CanFrame, bool, usize)> {
        let mut destuffer = Destuffer::default();
        let mut parser = FrameParser::default();
        for (i, &level) in wire.iter().enumerate() {
            match destuffer.push(level) {
                Destuffed::Bit(bit) => {
                    if let Parsed::Done { frame, crc_ok } = parser.push(bit) {
                        let used = i + 1 + usize::from(destuffer.stuff_pending());
                        return Some((frame, crc_ok, used));
                    }
                }
                Destuffed::Stuff => {}
                Destuffed::Violation => return None,
            }
        }
        None
    }

    fn samples() -> Vec<CanFrame> {
        [
            "000#",
            "7FF#FFFFFFFFFFFFFFFF",
            "123#DEADBEEF",
            "555#AA55AA55",
            "000#0000000000000000",
            "1FFFFFFF#FF",
            "00000000#00",
            "18FF0001#0102030405060708",
            "123#R2",
            "12345678#R0",
        ]
        .iter()
        .map(|text| CanFrame::parse(text).unwrap())
        .collect()
    }

    // Verifies: SRS060
    // Verifies: STD060
    #[test]
    fn frames_round_trip_through_the_wire_bits() {
        for frame in samples() {
            let wire = wire_bits(&frame);
            let (got, crc_ok, used) = decode(&wire).expect("decodes");
            assert_eq!(got, frame);
            assert!(crc_ok, "{frame}");
            assert_eq!(used + TAIL_BITS, wire.len(), "{frame}");
        }
    }

    // Verifies: SRS060
    // Verifies: STD060
    #[test]
    fn stuffed_part_never_holds_six_equal_bits() {
        for frame in samples() {
            let bits = stuffed_bits(&frame);
            assert!(!bits[0], "SOF is dominant");
            for window in bits.windows(6) {
                assert!(window.iter().any(|b| *b != window[0]), "{frame}");
            }
        }
    }

    #[test]
    fn field_layout_matches_the_standard() {
        let frame = CanFrame::parse("555#").unwrap();
        let bits = unstuffed_bits(&frame);
        assert_eq!(bits.len(), 19 + 15);
        let id: Vec<bool> = (0..11).map(|i| i % 2 == 0).collect();
        assert_eq!(&bits[1..12], id.as_slice());
        assert_eq!(&bits[12..19], &[false; 7]);

        let ext = CanFrame::parse("12345678#0102").unwrap();
        assert_eq!(unstuffed_bits(&ext).len(), 39 + 16 + 15);
    }

    // Verifies: SRS060
    // Verifies: STD060
    #[test]
    fn crc_of_a_codeword_is_zero_and_a_flipped_bit_is_caught() {
        for frame in samples() {
            let bits = unstuffed_bits(&frame);
            assert_eq!(crc15(&bits), 0, "{frame}");
            let mut wire = wire_bits(&frame);
            /* Flip the last CRC-sequence level that is not a stuff bit. */
            let at = stuffed_bits(&frame).len() - 2;
            wire[at] = !wire[at];
            if let Some((_, crc_ok, _)) = decode(&wire) {
                assert!(!crc_ok, "{frame}");
            }
        }
    }
}
