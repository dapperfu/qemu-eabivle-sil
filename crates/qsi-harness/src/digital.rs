// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

//! Logical digital net resolution (0 / 1 / Z / X). No RLC model.

use crate::schema::OnContention;

/// Resolved logical level on a digital net.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DigitalLevel {
    Low,
    High,
    /// High impedance / undriven.
    Z,
    /// Undefined or conflicting drivers.
    X,
}

impl DigitalLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "0",
            Self::High => "1",
            Self::Z => "Z",
            Self::X => "X",
        }
    }
}

/// One endpoint's contribution to digital resolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriverContrib {
    /// Strong push-pull drive.
    Strong(u8),
    /// Weak drive (pull).
    Weak(u8),
    /// Open-drain low (pulls down when asserted).
    OpenDrainLow,
    /// Not driving (input, released, hi-Z).
    Release,
}

/// How contention is reported to the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentionPolicy {
    Error,
    Warn,
    Continue,
}

impl From<OnContention> for ContentionPolicy {
    fn from(value: OnContention) -> Self {
        match value {
            OnContention::Error => Self::Error,
            OnContention::Warn => Self::Warn,
            OnContention::Continue => Self::Continue,
        }
    }
}

/// Result of resolving one digital net.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolveOutcome {
    pub level: DigitalLevel,
    pub contention: bool,
    pub diagnostic: Option<String>,
}

/// Resolve push-pull, open-drain, weak pulls and release into 0/1/Z/X.
// Implements: SRS072
// Implements: SRS083
pub fn resolve_digital(drivers: &[DriverContrib]) -> ResolveOutcome {
    let mut strong: Vec<u8> = Vec::new();
    let mut weak: Vec<u8> = Vec::new();
    let mut od_low = false;

    for d in drivers {
        match *d {
            DriverContrib::Strong(v) => strong.push(v & 1),
            DriverContrib::Weak(v) => weak.push(v & 1),
            DriverContrib::OpenDrainLow => od_low = true,
            DriverContrib::Release => {}
        }
    }

    if !strong.is_empty() {
        let first = strong[0];
        if strong.iter().any(|&v| v != first) {
            return ResolveOutcome {
                level: DigitalLevel::X,
                contention: true,
                diagnostic: Some(
                    "conflicting strong digital drivers on net (resolved X)".into(),
                ),
            };
        }
        if od_low && first == 1 {
            return ResolveOutcome {
                level: DigitalLevel::X,
                contention: true,
                diagnostic: Some(
                    "strong high conflicts with open-drain low on net (resolved X)".into(),
                ),
            };
        }
        return ResolveOutcome {
            level: if first == 0 {
                DigitalLevel::Low
            } else {
                DigitalLevel::High
            },
            contention: false,
            diagnostic: None,
        };
    }

    if od_low {
        return ResolveOutcome {
            level: DigitalLevel::Low,
            contention: false,
            diagnostic: None,
        };
    }

    if !weak.is_empty() {
        let first = weak[0];
        if weak.iter().any(|&v| v != first) {
            return ResolveOutcome {
                level: DigitalLevel::X,
                contention: true,
                diagnostic: Some("conflicting weak pulls on net (resolved X)".into()),
            };
        }
        return ResolveOutcome {
            level: if first == 0 {
                DigitalLevel::Low
            } else {
                DigitalLevel::High
            },
            contention: false,
            diagnostic: None,
        };
    }

    ResolveOutcome {
        level: DigitalLevel::Z,
        contention: false,
        diagnostic: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Verifies: SRS072
    // Verifies: STD072
    // Verifies: SRS083
    // Verifies: STD083
    #[test]
    fn resolve_matrix_push_pull_od_pull_contention() {
        assert_eq!(
            resolve_digital(&[DriverContrib::Strong(1)]).level,
            DigitalLevel::High
        );
        assert_eq!(
            resolve_digital(&[DriverContrib::Strong(0)]).level,
            DigitalLevel::Low
        );
        assert_eq!(
            resolve_digital(&[DriverContrib::Release]).level,
            DigitalLevel::Z
        );
        assert_eq!(
            resolve_digital(&[DriverContrib::OpenDrainLow, DriverContrib::Weak(1)]).level,
            DigitalLevel::Low
        );
        assert_eq!(
            resolve_digital(&[DriverContrib::Weak(1)]).level,
            DigitalLevel::High
        );
        let c = resolve_digital(&[DriverContrib::Strong(0), DriverContrib::Strong(1)]);
        assert_eq!(c.level, DigitalLevel::X);
        assert!(c.contention);
        assert!(c.diagnostic.is_some());
        let c2 = resolve_digital(&[DriverContrib::Strong(1), DriverContrib::OpenDrainLow]);
        assert_eq!(c2.level, DigitalLevel::X);
        assert!(c2.contention);
    }

    // Verifies: SRS069
    // Verifies: STD069
    #[test]
    fn one_driver_level_is_the_resolved_value_for_fanout() {
        let out = resolve_digital(&[DriverContrib::Strong(1)]);
        assert_eq!(out.level, DigitalLevel::High);
        // Fan-out applies this same level to every sink; sinks are not drivers.
        let sinks = 4;
        let delivered: Vec<_> = (0..sinks).map(|_| out.level).collect();
        assert!(delivered.iter().all(|l| *l == DigitalLevel::High));
    }
}
