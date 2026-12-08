// e200 fork only. Not an upstream QEMU file.

//! Pad and net state, edges and other observations (plan Phase 3).
//!
//! Every field that the target does not report is `None`, never a guess.
//! For SIL, `READY` and `OBSERVE` give the resolved value, the node
//! voltage, the pad's direction and active function, contention, the
//! fault and the cause; they do not give pulls, open-drain configuration
//! or the list of alternate functions, so those are `None`.
//!
//! ```
//! use qsi_hal::{Direction, LogicValue};
//!
//! assert_eq!(LogicValue::parse("high"), LogicValue::High);
//! assert_eq!(LogicValue::parse("periph").as_bool(), None);
//! assert_eq!(Direction::parse("periph"), Direction::Periph);
//! ```

use crate::ids::{NetName, PadName};
use crate::units::{Microvolts, SimTime};

/// The value of a net, a pad or an LED as the target resolved it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LogicValue {
    /// Logic low.
    Low,
    /// Logic high.
    High,
    /// Nothing drives the node.
    Float,
    /// Drivers of the deciding class disagree.
    Conflict,
    /// A peripheral module owns the pad; its data is not shown as edges.
    Periph,
    /// An analog voltage between the digital thresholds.
    Between,
    /// An LED is lit.
    On,
    /// An LED is dark.
    Off,
    /// A value this HAL does not know, kept verbatim.
    Other(String),
}

impl LogicValue {
    /// Parse a target value word.
    ///
    /// ```
    /// assert_eq!(qsi_hal::LogicValue::parse("weird"), qsi_hal::LogicValue::Other("weird".into()));
    /// ```
    pub fn parse(text: &str) -> Self {
        match text {
            "low" | "0" => LogicValue::Low,
            "high" | "1" => LogicValue::High,
            "float" => LogicValue::Float,
            "conflict" => LogicValue::Conflict,
            "periph" => LogicValue::Periph,
            "between" => LogicValue::Between,
            "on" => LogicValue::On,
            "off" => LogicValue::Off,
            other => LogicValue::Other(other.to_string()),
        }
    }

    /// `Some(level)` for a defined logic level (low/off false, high/on
    /// true); `None` for anything a digital input cannot rely on.
    ///
    /// ```
    /// assert_eq!(qsi_hal::LogicValue::Low.as_bool(), Some(false));
    /// assert_eq!(qsi_hal::LogicValue::Float.as_bool(), None);
    /// ```
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            LogicValue::Low | LogicValue::Off => Some(false),
            LogicValue::High | LogicValue::On => Some(true),
            _ => None,
        }
    }

    /// The word the target uses.
    ///
    /// ```
    /// assert_eq!(qsi_hal::LogicValue::Between.as_str(), "between");
    /// ```
    pub fn as_str(&self) -> &str {
        match self {
            LogicValue::Low => "low",
            LogicValue::High => "high",
            LogicValue::Float => "float",
            LogicValue::Conflict => "conflict",
            LogicValue::Periph => "periph",
            LogicValue::Between => "between",
            LogicValue::On => "on",
            LogicValue::Off => "off",
            LogicValue::Other(s) => s,
        }
    }
}

/// The direction of a pad as its configuration selects it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    /// GPIO output buffer enabled.
    Out,
    /// Input buffer only.
    In,
    /// A peripheral module owns the pad.
    Periph,
    /// Neither buffer enabled.
    Off,
    /// A reserved selection (SIL: `null`).
    Reserved,
    /// A direction word this HAL does not know, kept verbatim.
    Other(String),
}

impl Direction {
    /// Parse a target direction word.
    ///
    /// ```
    /// assert_eq!(qsi_hal::Direction::parse("null"), qsi_hal::Direction::Reserved);
    /// ```
    pub fn parse(text: &str) -> Self {
        match text {
            "out" => Direction::Out,
            "in" => Direction::In,
            "periph" => Direction::Periph,
            "off" => Direction::Off,
            "null" => Direction::Reserved,
            other => Direction::Other(other.to_string()),
        }
    }
}

/// Pull configuration of a pad.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pull {
    /// Pull-up enabled.
    Up,
    /// Pull-down enabled.
    Down,
    /// No pull.
    Disabled,
}

/// One converter input on a node and the code it would give now.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AdcSample {
    /// The converter input, as the target names it.
    pub input: String,
    /// The code.
    pub code: u64,
    /// The converter's resolution.
    pub bits: u32,
    /// The reference voltage.
    pub vref: Microvolts,
    /// The node has no voltage; the code is not meaningful.
    pub undefined: bool,
}

/// What the target reports about one net and its pad at one instant.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PadState {
    /// Target time of the report.
    pub t: SimTime,
    /// The endpoint the report is for.
    pub endpoint: String,
    /// The board net.
    pub net: Option<NetName>,
    /// The MCU pad on the net.
    pub pad: Option<PadName>,
    /// Package pin of the pad (from the inventory).
    pub lqfp: Option<u16>,
    /// BGA ball of the pad (from the inventory).
    pub ball: Option<String>,
    /// Signal connector pins on the net (from the inventory).
    pub connectors: Vec<String>,
    /// Resolved value.
    pub value: LogicValue,
    /// Node voltage; `None` when the node has none (floating).
    pub voltage: Option<Microvolts>,
    /// Pad direction, when the net has a pad.
    pub direction: Option<Direction>,
    /// Active pad function as the pin table names it.
    pub function: Option<String>,
    /// Drivers of the two strongest classes disagree.
    pub contention: bool,
    /// The fault on the net, if any.
    pub fault: Option<String>,
    /// What last changed the net.
    pub cause: Option<String>,
    /// LED state, for an LED.
    pub led: Option<bool>,
    /// Pull configuration; `None` when the target does not report it.
    pub pull: Option<Pull>,
    /// Open-drain output; `None` when the target does not report it.
    pub open_drain: Option<bool>,
    /// Alternate functions of the pad; `None` when not reported.
    pub alternate_functions: Option<Vec<String>>,
    /// The laboratory owner holding the net, if any.
    pub owner: Option<String>,
    /// Converter inputs on the node.
    pub adc: Vec<AdcSample>,
}

/// One change of a net, in target time.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Edge {
    /// Target time of the change.
    pub t: SimTime,
    /// The target's sequence number, which orders same-time changes.
    pub seq: i64,
    /// The endpoint that changed.
    pub endpoint: String,
    /// Its net.
    pub net: Option<NetName>,
    /// The new value.
    pub value: LogicValue,
    /// The new node voltage, when reported.
    pub voltage: Option<Microvolts>,
    /// What caused the change, when reported.
    pub cause: Option<String>,
}

impl Edge {
    /// True when this edge is about `net` (by net name or by `net:` id).
    ///
    /// ```
    /// use qsi_hal::{Edge, LogicValue, NetName, SimTime};
    /// let e = Edge { t: SimTime::ZERO, seq: 0, endpoint: "net:SDA".into(), net: None,
    ///     value: LogicValue::Low, voltage: None, cause: None };
    /// assert!(e.is_on(&NetName("SDA".into())));
    /// ```
    pub fn is_on(&self, net: &NetName) -> bool {
        self.net.as_ref() == Some(net) || self.endpoint == format!("net:{net}")
    }
}

/// Anything the target reported between requests.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Observation {
    /// A net or LED changed.
    Edge(Edge),
    /// A diagnostic (an undefined read, contention from a timed drive).
    Diag {
        /// Target time.
        t: SimTime,
        /// The diagnostic code.
        code: String,
        /// Its message.
        message: String,
    },
    /// The target reset.
    Reset {
        /// Target time.
        t: SimTime,
        /// Why (`harness`, `machine`).
        cause: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_round_trip() {
        for word in [
            "low", "high", "float", "conflict", "periph", "between", "on", "off", "x",
        ] {
            assert_eq!(LogicValue::parse(word).as_str(), word);
        }
    }

    #[test]
    fn only_levels_are_bools() {
        for v in [
            LogicValue::Float,
            LogicValue::Conflict,
            LogicValue::Periph,
            LogicValue::Between,
            LogicValue::Other("?".into()),
        ] {
            assert_eq!(v.as_bool(), None);
        }
    }
}
