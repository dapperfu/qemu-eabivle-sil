// e200 fork only. Not an upstream QEMU file.

//! Typed signal identifiers.
//!
//! A [`SignalName`] is what a user writes (`net:PA3`, `pad:PA3`,
//! `conn:J1:2`, `part:SW1`, `led:D7-red`, `pin:92`, `ball:G15` or a bare
//! name). It is only syntax: the backend resolves it against the target's
//! own inventory into a [`Signal`]. There is no pin table in the HAL.
//!
//! Several names can reach the same physical net (a pad, the net it is
//! bonded to, the connector pins on that net). [`Signal::physical`] is the
//! key that ownership and contention are decided on, so aliases conflict
//! with each other.
//!
//! ```
//! use qsi_hal::SignalName;
//!
//! assert_eq!(SignalName::parse("conn:J1:2").unwrap(), SignalName::Connector("J1-2".into()));
//! assert_eq!(SignalName::parse("net:PA3").unwrap().to_string(), "net:PA3");
//! assert!(SignalName::parse("bogus:x").is_err());
//! ```

use crate::error::HalError;
use std::fmt;

/// A signal name as written, before resolution.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SignalName {
    /// `net:NAME`, a board net by its schematic label.
    Net(String),
    /// `pad:NAME`, an MCU pad.
    Pad(String),
    /// `conn:J1:2` or `conn:J1-2`, a connector pin; stored as `J1-2`.
    Connector(String),
    /// `part:SW1` or `part:SW1:T`, a board component and optional terminal.
    Part {
        /// The component reference.
        part: String,
        /// The terminal, when given.
        terminal: Option<String>,
    },
    /// `led:NAME`, an LED.
    Led(String),
    /// `pin:N`, a package pin number.
    PackagePin(u16),
    /// `ball:ID`, a BGA ball.
    Ball(String),
    /// A name without a namespace; the backend decides, and refuses an
    /// ambiguous one.
    Bare(String),
}

impl SignalName {
    /// Parse a signal name.
    ///
    /// # Errors
    ///
    /// [`HalError::Resolve`] for an empty name, an empty part after the
    /// namespace, an unknown namespace or a package pin that is not a
    /// number.
    ///
    /// ```
    /// use qsi_hal::SignalName;
    /// assert_eq!(SignalName::parse("pin:92").unwrap(), SignalName::PackagePin(92));
    /// assert_eq!(
    ///     SignalName::parse("part:SW1").unwrap(),
    ///     SignalName::Part { part: "SW1".into(), terminal: None }
    /// );
    /// assert_eq!(SignalName::parse("PA3").unwrap(), SignalName::Bare("PA3".into()));
    /// ```
    pub fn parse(text: &str) -> Result<Self, HalError> {
        let text = text.trim();
        let bad = |reason: &str| HalError::Resolve {
            name: text.to_string(),
            reason: reason.to_string(),
        };
        if text.is_empty() {
            return Err(bad("empty signal name"));
        }
        let Some((ns, rest)) = text.split_once(':') else {
            return Ok(SignalName::Bare(text.to_string()));
        };
        let rest = rest.trim();
        if rest.is_empty() {
            return Err(bad("nothing after the namespace"));
        }
        Ok(match ns.trim() {
            "net" => SignalName::Net(rest.to_string()),
            "pad" => SignalName::Pad(rest.to_string()),
            "conn" => SignalName::Connector(match rest.split_once(':') {
                Some((c, p)) if !c.is_empty() && !p.is_empty() => format!("{c}-{p}"),
                Some(_) => return Err(bad("conn: takes <connector>:<pin>")),
                None => rest.to_string(),
            }),
            "part" => match rest.split_once(':') {
                Some((p, t)) if !p.is_empty() && !t.is_empty() => SignalName::Part {
                    part: p.to_string(),
                    terminal: Some(t.to_string()),
                },
                Some(_) => return Err(bad("part: takes <component>[:<terminal>]")),
                None => SignalName::Part {
                    part: rest.to_string(),
                    terminal: None,
                },
            },
            "led" => SignalName::Led(rest.to_string()),
            "pin" => SignalName::PackagePin(
                rest.parse()
                    .map_err(|_| bad("pin: takes a package pin number"))?,
            ),
            "ball" => SignalName::Ball(rest.to_string()),
            _ => return Err(bad("namespace is net, pad, conn, part, led, pin or ball")),
        })
    }

    /// The namespace, `""` for a bare name.
    ///
    /// ```
    /// assert_eq!(qsi_hal::SignalName::parse("led:D7").unwrap().namespace(), "led");
    /// ```
    pub fn namespace(&self) -> &'static str {
        match self {
            SignalName::Net(_) => "net",
            SignalName::Pad(_) => "pad",
            SignalName::Connector(_) => "conn",
            SignalName::Part { .. } => "part",
            SignalName::Led(_) => "led",
            SignalName::PackagePin(_) => "pin",
            SignalName::Ball(_) => "ball",
            SignalName::Bare(_) => "",
        }
    }
}

impl fmt::Display for SignalName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SignalName::Net(n) => write!(f, "net:{n}"),
            SignalName::Pad(n) => write!(f, "pad:{n}"),
            SignalName::Connector(n) => write!(f, "conn:{n}"),
            SignalName::Part {
                part,
                terminal: None,
            } => write!(f, "part:{part}"),
            SignalName::Part {
                part,
                terminal: Some(t),
            } => write!(f, "part:{part}:{t}"),
            SignalName::Led(n) => write!(f, "led:{n}"),
            SignalName::PackagePin(n) => write!(f, "pin:{n}"),
            SignalName::Ball(n) => write!(f, "ball:{n}"),
            SignalName::Bare(n) => f.write_str(n),
        }
    }
}

/// A board net name, as the target reported it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NetName(pub String);

impl NetName {
    /// The name.
    ///
    /// ```
    /// assert_eq!(qsi_hal::NetName("PA3".into()).as_str(), "PA3");
    /// ```
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for NetName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// An MCU pad name, as the target reported it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PadName(pub String);

impl PadName {
    /// The name.
    ///
    /// ```
    /// assert_eq!(qsi_hal::PadName("PA3".into()).as_str(), "PA3");
    /// ```
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PadName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What kind of endpoint a resolved signal is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum EndpointKind {
    /// A board net.
    Net,
    /// A connector pin, with the role the target reported (`signal`,
    /// `power`, `gnd`, `nc`).
    Connector {
        /// The pin's role.
        role: String,
    },
    /// An MCU pad (driven through its net).
    Pad,
    /// A push button (`value` 0 released, 1 pressed).
    Button,
    /// A potentiometer (its travel, not a voltage).
    Potentiometer,
    /// An LED: sample and observe only.
    Led,
    /// Another component kind the target reported.
    Part {
        /// The kind as reported.
        kind: String,
    },
}

/// Key of one physical net, on which ownership is decided.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PhysicalKey(pub String);

impl fmt::Display for PhysicalKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A signal resolved by a backend against the target's inventory.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Signal {
    /// The name as the user wrote it.
    pub name: SignalName,
    /// The backend address of the endpoint (for SIL, the protocol `id`).
    pub endpoint: String,
    /// What the endpoint is.
    pub kind: EndpointKind,
    /// The board net the endpoint is on, when the target says.
    pub net: Option<NetName>,
    /// The MCU pad on that net, when there is one.
    pub pad: Option<PadName>,
    /// The package pin of the pad, when bonded.
    pub lqfp: Option<u16>,
    /// The BGA ball of the pad, when bonded.
    pub ball: Option<String>,
    /// Signal connector pins on the same net (other names for it).
    pub connectors: Vec<String>,
    /// Whether the laboratory may drive this endpoint.
    pub drivable: bool,
}

impl Signal {
    /// The physical net key: the net when known, else the endpoint.
    ///
    /// ```
    /// use qsi_hal::{EndpointKind, NetName, Signal, SignalName};
    /// let pad = Signal {
    ///     name: SignalName::Pad("PA3".into()),
    ///     endpoint: "net:PA3".into(),
    ///     kind: EndpointKind::Pad,
    ///     net: Some(NetName("PA3".into())),
    ///     pad: None, lqfp: None, ball: None, connectors: vec![], drivable: true,
    /// };
    /// assert_eq!(pad.physical().0, "net:PA3");
    /// ```
    pub fn physical(&self) -> PhysicalKey {
        match &self.net {
            Some(net) => PhysicalKey(format!("net:{net}")),
            None => PhysicalKey(self.endpoint.clone()),
        }
    }

    /// True when both signals are on the same physical net.
    ///
    /// ```
    /// use qsi_hal::{EndpointKind, NetName, Signal, SignalName};
    /// let mk = |name: SignalName, endpoint: &str| Signal {
    ///     name, endpoint: endpoint.into(), kind: EndpointKind::Net,
    ///     net: Some(NetName("PA3".into())), pad: None, lqfp: None, ball: None,
    ///     connectors: vec![], drivable: true,
    /// };
    /// let a = mk(SignalName::Net("PA3".into()), "net:PA3");
    /// let b = mk(SignalName::Connector("J1-2".into()), "J1-2");
    /// assert!(a.same_net(&b));
    /// ```
    pub fn same_net(&self, other: &Signal) -> bool {
        self.physical() == other.physical()
    }
}

impl fmt::Display for Signal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.name, self.endpoint)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_namespace() {
        let cases = [
            ("net:PA3", SignalName::Net("PA3".into())),
            ("pad:PB3", SignalName::Pad("PB3".into())),
            ("conn:J1:2", SignalName::Connector("J1-2".into())),
            ("conn:J1-2", SignalName::Connector("J1-2".into())),
            (
                "part:SW1:2",
                SignalName::Part {
                    part: "SW1".into(),
                    terminal: Some("2".into()),
                },
            ),
            ("led:D7-red", SignalName::Led("D7-red".into())),
            ("pin:116", SignalName::PackagePin(116)),
            ("ball:B12", SignalName::Ball("B12".into())),
            ("  J3-7 ", SignalName::Bare("J3-7".into())),
        ];
        for (text, want) in cases {
            assert_eq!(SignalName::parse(text).unwrap(), want, "{text}");
        }
    }

    #[test]
    fn display_round_trips() {
        for text in [
            "net:PA3",
            "pad:PB3",
            "conn:J1-2",
            "part:SW1",
            "part:SW1:2",
            "led:D7",
            "pin:9",
            "ball:A1",
            "PA3",
        ] {
            let name = SignalName::parse(text).unwrap();
            assert_eq!(name.to_string(), text);
            assert_eq!(SignalName::parse(&name.to_string()).unwrap(), name);
        }
    }

    #[test]
    fn rejects_malformed_names() {
        for text in ["", "net:", "pin:x", "conn:J1:", "part::1", "gpio:3"] {
            assert!(
                matches!(SignalName::parse(text), Err(HalError::Resolve { .. })),
                "{text}"
            );
        }
    }
}
