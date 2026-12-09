// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

use crate::HarnessError;

/// How an endpoint string is interpreted after parsing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EndpointKind {
    /// `controller:net:NAME` — board net or pad from READY.
    Net { name: String },
    /// `controller:canN` — SocketCAN attachment point on that controller.
    Can { index: u32 },
}

/// A harness endpoint naming a controller and a READY or CAN target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedEndpoint {
    pub controller: String,
    pub kind: EndpointKind,
}

/// Parse `ecu_a:net:ENABLE` or `ecu_a:can0`.
// Implements: SRS070
pub fn parse_endpoint(text: &str) -> Result<ParsedEndpoint, HarnessError> {
    let text = text.trim();
    let parts: Vec<&str> = text.split(':').collect();
    match parts.as_slice() {
        [controller, "net", name] if !controller.is_empty() && !name.is_empty() => {
            Ok(ParsedEndpoint {
                controller: (*controller).to_string(),
                kind: EndpointKind::Net {
                    name: (*name).to_string(),
                },
            })
        }
        [controller, can] if !controller.is_empty() && can.starts_with("can") => {
            let index_str = &can["can".len()..];
            let index: u32 = index_str.parse().map_err(|_| {
                HarnessError::Message(format!(
                    "endpoint `{text}`: expected canN with a decimal index"
                ))
            })?;
            Ok(ParsedEndpoint {
                controller: (*controller).to_string(),
                kind: EndpointKind::Can { index },
            })
        }
        _ => Err(HarnessError::Message(format!(
            "endpoint `{text}` must be controller:net:NAME or controller:canN"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Verifies: SRS070
    // Verifies: STD070
    #[test]
    fn parses_net_and_can_without_architecture() {
        let n = parse_endpoint("ecu_a:net:ENABLE_OUT").unwrap();
        assert_eq!(n.controller, "ecu_a");
        assert_eq!(
            n.kind,
            EndpointKind::Net {
                name: "ENABLE_OUT".into()
            }
        );
        let c = parse_endpoint("ecu_b:can1").unwrap();
        assert_eq!(c.controller, "ecu_b");
        assert_eq!(c.kind, EndpointKind::Can { index: 1 });
    }

    // Verifies: SRS082
    // Verifies: STD082
    #[test]
    fn rejects_malformed_endpoints() {
        assert!(parse_endpoint("ecu_a").is_err());
        assert!(parse_endpoint("ecu_a:ENABLE").is_err());
        assert!(parse_endpoint(":net:X").is_err());
        assert!(parse_endpoint("ecu_a:canX").is_err());
    }
}
