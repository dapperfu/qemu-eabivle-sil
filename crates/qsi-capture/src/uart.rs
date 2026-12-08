// e200 fork only. Not an upstream QEMU file.

//! Asynchronous serial (UART) decoder over one edge stream.
//!
//! Each frame is located by its start-bit edge and sampled at bit
//! centres computed from the baud rate in simulation time. Reports
//! parity errors, framing errors (stop bit at the space level), breaks
//! and false starts (a start bit that is gone at its centre, typically a
//! glitch).
//!
//! The UARTs of the e200 boards are not on the SIL harness: their pads
//! show as `periph` and carry no edges. This decoder applies to pads a
//! firmware bit-bangs, to replayed captures and to HIL logic captures.

use crate::signal::Signal;
use crate::CaptureError;
use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Parity {
    #[default]
    None,
    Even,
    Odd,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StopBits {
    #[default]
    One,
    OneAndHalf,
    Two,
}

impl StopBits {
    fn halves(self) -> u32 {
        match self {
            StopBits::One => 2,
            StopBits::OneAndHalf => 3,
            StopBits::Two => 4,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UartConfig {
    pub baud: u32,
    /// 5 to 9.
    pub data_bits: u8,
    pub parity: Parity,
    pub stop_bits: StopBits,
    /// Idle (mark) level is high. False for an inverted line.
    pub idle_high: bool,
}

impl Default for UartConfig {
    fn default() -> Self {
        Self {
            baud: 115_200,
            data_bits: 8,
            parity: Parity::None,
            stop_bits: StopBits::One,
            idle_high: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UartEventKind {
    Frame {
        value: u16,
        parity_error: bool,
        framing_error: bool,
    },
    /// The line stayed at space for a whole frame including stop bits.
    Break,
    /// A start edge whose start bit was gone at its centre.
    FalseStart,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UartEvent {
    pub start_ns: i64,
    pub end_ns: i64,
    pub kind: UartEventKind,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UartDecode {
    pub events: Vec<UartEvent>,
}

impl UartDecode {
    pub fn bytes(&self) -> Vec<u16> {
        self.events
            .iter()
            .filter_map(|e| match e.kind {
                UartEventKind::Frame { value, .. } => Some(value),
                _ => None,
            })
            .collect()
    }

    pub fn error_count(&self) -> u64 {
        self.events
            .iter()
            .filter(|e| match e.kind {
                UartEventKind::Frame {
                    parity_error,
                    framing_error,
                    ..
                } => parity_error || framing_error,
                UartEventKind::Break | UartEventKind::FalseStart => true,
            })
            .count() as u64
    }
}

/// Decode one UART line.
///
/// Errors: `CaptureError::Format` for an invalid configuration or a line
/// with no logic level.
pub fn decode_uart(line: &Signal, cfg: &UartConfig) -> Result<UartDecode, CaptureError> {
    if cfg.baud == 0 {
        return Err(CaptureError::Format("UART baud must be positive".into()));
    }
    if !(5..=9).contains(&cfg.data_bits) {
        return Err(CaptureError::Format(format!(
            "UART data bits {} is not 5-9",
            cfg.data_bits
        )));
    }
    if line.initial.is_none() {
        return Err(CaptureError::Format("UART line has no logic level".into()));
    }
    let bit_ns = 1e9 / f64::from(cfg.baud);
    let at = |t0: i64, halves: u32| t0 + (bit_ns * f64::from(halves) / 2.0).round() as i64;
    let space = !cfg.idle_high;
    let level = |t: i64| line.level_at(t).unwrap_or(cfg.idle_high);
    let n = u32::from(cfg.data_bits);
    let parity_bits = u32::from(cfg.parity != Parity::None);
    let mut out = UartDecode::default();
    // Earliest time a start edge may begin.
    let mut resume = i64::MIN;

    let mut i = 0;
    while i < line.edges.len() {
        let e = line.edges[i];
        i += 1;
        if e.level != space || e.t < resume {
            continue;
        }
        let t0 = e.t;
        if level(at(t0, 1)) != space {
            out.events.push(UartEvent {
                start_ns: t0,
                end_ns: at(t0, 1),
                kind: UartEventKind::FalseStart,
            });
            continue;
        }
        let mut value: u16 = 0;
        let mut all_space = true;
        let mut ones = 0u32;
        for b in 0..n {
            let mark = level(at(t0, 3 + 2 * b)) != space;
            if mark {
                value |= 1 << b;
                ones += 1;
                all_space = false;
            }
        }
        let mut parity_error = false;
        if parity_bits == 1 {
            let p = level(at(t0, 3 + 2 * n)) != space;
            if p {
                ones += 1;
                all_space = false;
            }
            parity_error = match cfg.parity {
                Parity::Even => ones % 2 != 0,
                Parity::Odd => ones % 2 == 0,
                Parity::None => false,
            };
        }
        let first_stop = 1 + n + parity_bits;
        let mut framing_error = level(at(t0, 2 * first_stop + 1)) == space;
        if cfg.stop_bits == StopBits::Two && !framing_error {
            framing_error = level(at(t0, 2 * first_stop + 3)) == space;
        }
        let end = at(t0, 2 * first_stop + cfg.stop_bits.halves());
        if framing_error && all_space {
            // Break: resume only when the line returns to mark.
            let back = line
                .next_edge_after(t0)
                .filter(|x| x.level != space)
                .map(|x| x.t);
            out.events.push(UartEvent {
                start_ns: t0,
                end_ns: back.unwrap_or(end).max(end),
                kind: UartEventKind::Break,
            });
            resume = back.unwrap_or(i64::MAX);
        } else {
            out.events.push(UartEvent {
                start_ns: t0,
                end_ns: end,
                kind: UartEventKind::Frame {
                    value,
                    parity_error,
                    framing_error,
                },
            });
            // The next start edge cannot come before the first stop bit's
            // centre; after a framing error, wait for the line to idle.
            resume = at(t0, 2 * first_stop + 1);
            if framing_error {
                let mid = at(t0, 2 * first_stop + 1);
                resume = line
                    .next_edge_after(mid)
                    .filter(|x| x.level != space)
                    .map(|x| x.t)
                    .unwrap_or(i64::MAX);
            }
        }
    }
    Ok(out)
}

/// Build a synthetic UART line from frames for tests and examples.
///
/// `frames` holds (value, force_bad_parity, force_bad_stop) per frame,
/// sent back to back after one idle bit.
pub fn uart_synth(cfg: &UartConfig, frames: &[(u16, bool, bool)]) -> Signal {
    let bit_ns = 1e9 / f64::from(cfg.baud.max(1));
    let mark = cfg.idle_high;
    let mut s = Signal::from_levels(mark, &[]);
    let mut k: u32 = 1; // bit slot index; slot 0 is idle
    let t = |slot: u32| (bit_ns * f64::from(slot)).round() as i64;
    for &(value, bad_parity, bad_stop) in frames {
        s.push(t(k), !mark);
        k += 1;
        let mut ones = 0;
        for b in 0..cfg.data_bits {
            let bit = value >> b & 1 == 1;
            ones += u32::from(bit);
            s.push(t(k), if bit { mark } else { !mark });
            k += 1;
        }
        if cfg.parity != Parity::None {
            let even_bit = ones % 2 == 1;
            let mut p = match cfg.parity {
                Parity::Even => even_bit,
                _ => !even_bit,
            };
            if bad_parity {
                p = !p;
            }
            s.push(t(k), if p { mark } else { !mark });
            k += 1;
        }
        let stops = match cfg.stop_bits {
            StopBits::One | StopBits::OneAndHalf => 1,
            StopBits::Two => 2,
        };
        for _ in 0..stops {
            s.push(t(k), if bad_stop { !mark } else { mark });
            k += 1;
        }
        if bad_stop {
            // Return to idle so the next frame has a start edge.
            s.push(t(k), mark);
            k += 1;
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_8n1() {
        let cfg = UartConfig::default();
        let frames: Vec<_> = b"Hello\x00\xff"
            .iter()
            .map(|b| (*b as u16, false, false))
            .collect();
        let d = decode_uart(&uart_synth(&cfg, &frames), &cfg).unwrap();
        assert_eq!(d.bytes(), vec![72, 101, 108, 108, 111, 0, 255]);
        assert_eq!(d.error_count(), 0);
    }

    #[test]
    fn seven_even_two_stop_and_inverted() {
        for idle_high in [true, false] {
            let cfg = UartConfig {
                baud: 9_600,
                data_bits: 7,
                parity: Parity::Even,
                stop_bits: StopBits::Two,
                idle_high,
            };
            let frames = [
                (0x41, false, false),
                (0x7F, false, false),
                (0x00, false, false),
            ];
            let d = decode_uart(&uart_synth(&cfg, &frames), &cfg).unwrap();
            assert_eq!(d.bytes(), vec![0x41, 0x7F, 0x00]);
            assert_eq!(d.error_count(), 0);
        }
    }

    #[test]
    fn nine_bit_odd() {
        let cfg = UartConfig {
            data_bits: 9,
            parity: Parity::Odd,
            ..Default::default()
        };
        let frames = [(0x1A5, false, false), (0x0FF, false, false)];
        let d = decode_uart(&uart_synth(&cfg, &frames), &cfg).unwrap();
        assert_eq!(d.bytes(), vec![0x1A5, 0x0FF]);
        assert_eq!(d.error_count(), 0);
    }

    #[test]
    fn parity_error() {
        let cfg = UartConfig {
            parity: Parity::Even,
            ..Default::default()
        };
        let d = decode_uart(&uart_synth(&cfg, &[(0x55, true, false)]), &cfg).unwrap();
        assert_eq!(
            d.events[0].kind,
            UartEventKind::Frame {
                value: 0x55,
                parity_error: true,
                framing_error: false
            }
        );
    }

    #[test]
    fn framing_error_then_recovery() {
        let cfg = UartConfig::default();
        let d = decode_uart(
            &uart_synth(&cfg, &[(0x31, false, true), (0x32, false, false)]),
            &cfg,
        )
        .unwrap();
        assert_eq!(
            d.events[0].kind,
            UartEventKind::Frame {
                value: 0x31,
                parity_error: false,
                framing_error: true
            }
        );
        assert_eq!(d.bytes(), vec![0x31, 0x32]);
        assert_eq!(d.error_count(), 1);
    }

    #[test]
    fn break_detected() {
        let cfg = UartConfig::default();
        let bit = 1e9 / 115_200.0;
        let low_for = (bit * 20.0) as i64;
        let line = Signal::from_levels(true, &[(10_000, false), (10_000 + low_for, true)]);
        let d = decode_uart(&line, &cfg).unwrap();
        assert_eq!(d.events.len(), 1);
        assert_eq!(d.events[0].kind, UartEventKind::Break);
        assert_eq!(d.events[0].end_ns, 10_000 + low_for);
    }

    #[test]
    fn glitch_is_false_start() {
        let cfg = UartConfig::default();
        let line = Signal::from_levels(true, &[(10_000, false), (10_050, true)]);
        let d = decode_uart(&line, &cfg).unwrap();
        assert_eq!(d.events[0].kind, UartEventKind::FalseStart);
        assert!(d.bytes().is_empty());
    }

    #[test]
    fn baud_mismatch_misdecodes() {
        let tx = UartConfig::default();
        let rx = UartConfig {
            baud: 57_600,
            ..Default::default()
        };
        let d = decode_uart(&uart_synth(&tx, &[(0x55, false, false)]), &rx).unwrap();
        assert_ne!(d.bytes(), vec![0x55]);
    }

    #[test]
    fn invalid_config() {
        let s = Signal::from_levels(true, &[]);
        let cfg = UartConfig {
            data_bits: 4,
            ..Default::default()
        };
        assert!(decode_uart(&s, &cfg).is_err());
        let cfg = UartConfig {
            baud: 0,
            ..Default::default()
        };
        assert!(decode_uart(&s, &cfg).is_err());
    }
}
