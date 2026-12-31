// SPDX-License-Identifier: GPL-2.0-or-later

//! What a session asks of the board, and its form in the SIL protocol.
//! A request without a time takes effect at the current virtual time.

use crate::frame::ProtocolError;
use crate::units::Microvolts;
use serde_json::{json, Value};

/// How a session starts.
#[derive(Clone, Debug)]
pub struct Hello {
    pub mode: Option<String>,
    pub quantum_ns: Option<i64>,
    /// Configuration hash the session must have.
    pub map_hash: Option<String>,
    pub board: Option<String>,
    pub rev: Option<String>,
    pub soc: Option<String>,
    /// `release` (also when absent) or `hold`: what the client does with
    /// its drives and faults when the session ends.
    pub on_disconnect: Option<String>,
    /// Signals whose edges are recorded. `None` records every pad.
    pub watch: Option<Vec<String>>,
}

impl Default for Hello {
    fn default() -> Self {
        Self {
            mode: Some("free".into()),
            quantum_ns: None,
            map_hash: None,
            board: None,
            rev: None,
            soc: None,
            on_disconnect: None,
            watch: None,
        }
    }
}

impl Hello {
    pub fn lockstep(quantum_ns: i64) -> Self {
        Self {
            mode: Some("lockstep".into()),
            quantum_ns: Some(quantum_ns),
            ..Self::default()
        }
    }
}

/// What a digital or analog `DRIVE` asks the board to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Drive {
    /// Strong high or low. `open-drain-low` is this with value 0: the
    /// board model has no separate open-drain strength.
    Strong(u8),
    Weak(u8),
    /// External driver disconnected. `z` and `open-drain-release`.
    Release,
    Analog(Microvolts),
    /// A button (0 or 1) or a potentiometer (0 to 4095).
    Raw(i64),
}

impl Drive {
    /// The `drive` object, or `None` for a release, which is an operation
    /// of its own.
    ///
    /// `Weak` is a resistor outside the chip: it wins over a pull inside
    /// a pad and loses to an output.
    ///
    /// # Errors
    ///
    /// A [`Drive::Raw`] value, which only means something for a part.
    pub fn to_wire(&self) -> Result<Option<Value>, ProtocolError> {
        let level = |v: u8| if v == 0 { "low" } else { "high" };
        Ok(match self {
            Drive::Strong(v) => Some(json!({"state": level(*v)})),
            Drive::Weak(v) => Some(json!({"state": level(*v), "strength": "resistor"})),
            Drive::Release => None,
            Drive::Analog(uv) => {
                Some(json!({"state": "analog", "microvolts": uv.get().to_string()}))
            }
            Drive::Raw(v) => {
                return Err(ProtocolError::Invalid(format!(
                    "the value {v} needs a button or a potentiometer"
                )))
            }
        })
    }
}

/// Faults of a signal, with the hyphenated CLI spellings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultKind {
    None,
    StuckLow,
    StuckHigh,
    ShortGnd,
    ShortSupply,
    Open,
    Contention,
    AnalogOutOfRange,
}

impl FaultKind {
    pub fn parse(text: &str) -> Result<Self, String> {
        Ok(
            match text.trim().to_ascii_lowercase().replace('-', "_").as_str() {
                "none" => Self::None,
                "stuck_low" | "stuck_at_low" => Self::StuckLow,
                "stuck_high" | "stuck_at_high" => Self::StuckHigh,
                "short_gnd" | "short_to_ground" | "short_ground" => Self::ShortGnd,
                "short_supply" | "short_to_supply" => Self::ShortSupply,
                "open" | "open_circuit" => Self::Open,
                "contention" => Self::Contention,
                "analog_out_of_range" => Self::AnalogOutOfRange,
                other => return Err(format!("unknown fault {other}")),
            },
        )
    }

    pub fn wire(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::StuckLow => "stuck_low",
            Self::StuckHigh => "stuck_high",
            Self::ShortGnd => "short_gnd",
            Self::ShortSupply => "short_supply",
            Self::Open => "open",
            Self::Contention => "contention",
            Self::AnalogOutOfRange => "analog_out_of_range",
        }
    }

    /// The kinds the simulator can apply to a signal.
    pub const SUPPORTED: [Self; 5] = [
        Self::StuckLow,
        Self::StuckHigh,
        Self::ShortGnd,
        Self::ShortSupply,
        Self::Open,
    ];

    /// The `fault` object for the pin `endpoint`.
    ///
    /// A short to a supply holds the pin at that level, as a stuck pin
    /// does: the simulator has ideal digital levels and no currents.
    ///
    /// # Errors
    ///
    /// A kind the simulator has no counterpart for.
    // Implements: SRS118
    pub fn to_wire(self, endpoint: &str) -> Result<Value, ProtocolError> {
        let kind = match self {
            Self::None => return Ok(json!({"kind": "clear"})),
            Self::StuckLow | Self::ShortGnd => "stuck_low",
            Self::StuckHigh | Self::ShortSupply => "stuck_high",
            Self::Open => "disconnect",
            Self::Contention | Self::AnalogOutOfRange => {
                return Err(ProtocolError::Invalid(format!(
                    "e200-sim has no {} fault; it has {}",
                    self.wire(),
                    Self::SUPPORTED.map(Self::wire).join(", ")
                )))
            }
        };
        Ok(json!({"kind": kind, "endpoint": endpoint}))
    }
}

/// A waveform. The client computes its points and sends them as `WAVE`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wave {
    pub shape: WaveShape,
    pub release: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaveShape {
    Square {
        period_ns: i64,
        high_ns: i64,
        count: u64,
    },
    Sine {
        period_ns: i64,
        step_ns: i64,
        offset_uv: i64,
        amplitude_uv: i64,
        count: u64,
    },
    Triangle {
        period_ns: i64,
        step_ns: i64,
        offset_uv: i64,
        amplitude_uv: i64,
        count: u64,
    },
    Sawtooth {
        period_ns: i64,
        step_ns: i64,
        offset_uv: i64,
        amplitude_uv: i64,
        count: u64,
    },
    Ramp {
        from_uv: i64,
        to_uv: i64,
        duration_ns: i64,
        step_ns: i64,
    },
}

impl Wave {
    /// Refuse impossible parameters before any point is computed.
    ///
    /// Square needs `period_ns > 0`, `0 <= high_ns <= period_ns` and
    /// `count > 0`; the periodic analog shapes need `period_ns > 0`,
    /// `0 < step_ns <= period_ns` and `count > 0`; ramp needs
    /// `duration_ns > 0` and `step_ns > 0`. A wave whose end does not
    /// fit in an `i64` of nanoseconds is refused as well.
    ///
    /// ```
    /// use qsi_protocol::{Wave, WaveShape};
    /// let w = Wave { shape: WaveShape::Square { period_ns: 10, high_ns: 11, count: 1 },
    ///                release: false };
    /// assert!(w.validate().is_err());
    /// ```
    pub fn validate(&self) -> Result<(), ProtocolError> {
        let bad = |what: &str| Err(ProtocolError::Invalid(format!("WAVE {what}")));
        match &self.shape {
            WaveShape::Square {
                period_ns,
                high_ns,
                count,
            } => {
                if *period_ns <= 0 || *high_ns < 0 || high_ns > period_ns || *count == 0 {
                    return bad(
                        "square needs period_ns > 0, 0 <= high_ns <= period_ns and count > 0",
                    );
                }
            }
            WaveShape::Sine {
                period_ns,
                step_ns,
                count,
                ..
            }
            | WaveShape::Triangle {
                period_ns,
                step_ns,
                count,
                ..
            }
            | WaveShape::Sawtooth {
                period_ns,
                step_ns,
                count,
                ..
            } => {
                if *period_ns <= 0 || *step_ns <= 0 || step_ns > period_ns || *count == 0 {
                    return bad("needs period_ns > 0, 0 < step_ns <= period_ns and count > 0");
                }
            }
            WaveShape::Ramp {
                duration_ns,
                step_ns,
                ..
            } => {
                if *duration_ns <= 0 || *step_ns <= 0 {
                    return bad("ramp needs duration_ns > 0 and step_ns > 0");
                }
            }
        }
        if self.end_ns().is_none() {
            return bad("ends beyond the range of virtual time");
        }
        Ok(())
    }

    /// Nanoseconds from the start of the wave to its end, where the net is
    /// released when `release` is set.
    ///
    /// A square ends at the start of
    /// period `count`; a sine, triangle or sawtooth plays
    /// `period_ns / step_ns` samples per period and ends one step after
    /// its last sample, at `(period_ns / step_ns) * count * step_ns`; a
    /// ramp plays `duration_ns / step_ns + 1` samples and ends one step
    /// after the last. `None` when that does not fit in an `i64` or the
    /// parameters are not positive.
    ///
    /// ```
    /// use qsi_protocol::{Wave, WaveShape};
    /// let ramp = Wave { shape: WaveShape::Ramp { from_uv: 0, to_uv: 1,
    ///                   duration_ns: 1000, step_ns: 300 }, release: true };
    /// assert_eq!(ramp.end_ns(), Some(1200));
    /// ```
    pub fn end_ns(&self) -> Option<i64> {
        match &self.shape {
            WaveShape::Square {
                period_ns, count, ..
            } => {
                if *period_ns <= 0 {
                    return None;
                }
                i64::try_from(*count).ok()?.checked_mul(*period_ns)
            }
            WaveShape::Sine {
                period_ns,
                step_ns,
                count,
                ..
            }
            | WaveShape::Triangle {
                period_ns,
                step_ns,
                count,
                ..
            }
            | WaveShape::Sawtooth {
                period_ns,
                step_ns,
                count,
                ..
            } => {
                if *period_ns <= 0 || *step_ns <= 0 {
                    return None;
                }
                (period_ns / step_ns)
                    .checked_mul(i64::try_from(*count).ok()?)?
                    .checked_mul(*step_ns)
            }
            WaveShape::Ramp {
                duration_ns,
                step_ns,
                ..
            } => {
                if *duration_ns <= 0 || *step_ns <= 0 {
                    return None;
                }
                (duration_ns / step_ns)
                    .checked_add(1)?
                    .checked_mul(*step_ns)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Verifies: SRS118
    // Verifies: STD118
    #[test]
    fn drives_and_faults_have_their_wire_form() {
        assert_eq!(
            Drive::Strong(1).to_wire().unwrap(),
            Some(json!({"state": "high"}))
        );
        assert_eq!(
            Drive::Weak(0).to_wire().unwrap(),
            Some(json!({"state": "low", "strength": "resistor"}))
        );
        assert_eq!(
            Drive::Analog(Microvolts(5)).to_wire().unwrap(),
            Some(json!({"state": "analog", "microvolts": "5"}))
        );
        assert_eq!(Drive::Release.to_wire().unwrap(), None);
        assert!(Drive::Raw(1).to_wire().is_err());

        let short = FaultKind::parse("short-to-ground").unwrap();
        assert_eq!(short.wire(), "short_gnd");
        assert_eq!(
            short.to_wire("dut.PA3").unwrap(),
            json!({"kind": "stuck_low", "endpoint": "dut.PA3"})
        );
        assert_eq!(
            FaultKind::None.to_wire("dut.PA3").unwrap(),
            json!({"kind": "clear"})
        );
        for kind in FaultKind::SUPPORTED {
            assert!(kind.to_wire("dut.PA3").is_ok(), "{kind:?}");
        }
        for kind in [FaultKind::Contention, FaultKind::AnalogOutOfRange] {
            let err = kind.to_wire("dut.PA3").unwrap_err().to_string();
            assert!(err.contains(kind.wire()), "{err}");
        }
    }

    #[test]
    fn wave_checks_and_ends() {
        let square = |period_ns, high_ns, count| Wave {
            shape: WaveShape::Square {
                period_ns,
                high_ns,
                count,
            },
            release: false,
        };
        assert!(square(10, 0, 1).validate().is_ok());
        assert!(square(10, 10, 1).validate().is_ok());
        assert!(square(0, 0, 1).validate().is_err());
        assert!(square(10, -1, 1).validate().is_err());
        assert!(square(10, 3, 0).validate().is_err());
        assert!(square(i64::MAX, 1, 2).validate().is_err());
        assert_eq!(square(1_000, 250, 3).end_ns(), Some(3_000));

        let sine = |period_ns, step_ns| Wave {
            shape: WaveShape::Sine {
                period_ns,
                step_ns,
                offset_uv: 0,
                amplitude_uv: 1,
                count: 2,
            },
            release: true,
        };
        assert!(sine(100, 0).validate().is_err());
        assert!(sine(100, 101).validate().is_err());
        // 3 samples a period (100 / 30), 2 periods, ends one step after.
        assert_eq!(sine(100, 30).end_ns(), Some(180));
    }
}
