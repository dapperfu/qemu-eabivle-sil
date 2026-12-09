// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

use crate::digital::{resolve_digital, DigitalLevel, DriverContrib, ResolveOutcome};
use crate::endpoint::{parse_endpoint, EndpointKind, ParsedEndpoint};
use crate::schema::{HarnessConfig, NetType, OnContention};
use crate::HarnessError;
use qsi_client::Inventory;
use std::collections::BTreeMap;

/// An endpoint after READY name resolution.
#[derive(Clone, Debug)]
pub struct ResolvedEndpoint {
    pub controller: String,
    pub net_name: String,
    /// Canonical id accepted by DRIVE/SAMPLE (from READY).
    pub drive_id: String,
    pub drivable: bool,
}

/// One net after resolving every endpoint against inventories.
#[derive(Clone, Debug)]
pub struct ResolvedNet {
    pub id: String,
    pub net_type: NetType,
    pub endpoints: Vec<ResolvedEndpoint>,
}

/// Full resolved graph for a harness configuration.
#[derive(Clone, Debug, Default)]
pub struct ResolvedGraph {
    pub nets: BTreeMap<String, ResolvedNet>,
}

/// Snapshot of one net after a resolve cycle.
#[derive(Clone, Debug)]
pub struct NetSnapshot {
    pub id: String,
    pub digital: Option<ResolveOutcome>,
    pub analog_uv: Option<i64>,
}

/// Resolve every net endpoint against per-controller READY inventories.
// Implements: SRS071
// Implements: SRS068
pub fn resolve_nets(
    cfg: &HarnessConfig,
    inventories: &BTreeMap<String, Inventory>,
) -> Result<ResolvedGraph, HarnessError> {
    let mut nets = BTreeMap::new();
    for (net_id, net) in &cfg.nets {
        let mut endpoints = Vec::with_capacity(net.endpoints.len());
        for ep_text in &net.endpoints {
            let parsed = parse_endpoint(ep_text)?;
            let inv = inventories.get(&parsed.controller).ok_or_else(|| {
                HarnessError::Message(format!(
                    "net `{net_id}`: no READY inventory for controller `{}`",
                    parsed.controller
                ))
            })?;
            let name = match &parsed.kind {
                EndpointKind::Net { name } => name.clone(),
                EndpointKind::Can { .. } => {
                    return Err(HarnessError::Message(format!(
                        "net `{net_id}`: unexpected CAN endpoint `{ep_text}`"
                    )));
                }
            };
            let resolved = inv.resolve(&name).map_err(|e| {
                HarnessError::Message(format!(
                    "net `{net_id}`: controller `{}` has no READY name `{name}`: {e}",
                    parsed.controller
                ))
            })?;
            endpoints.push(ResolvedEndpoint {
                controller: parsed.controller,
                net_name: name,
                drive_id: resolved.id,
                drivable: resolved.drivable,
            });
        }
        nets.insert(
            net_id.clone(),
            ResolvedNet {
                id: net_id.clone(),
                net_type: net.net_type.clone(),
                endpoints,
            },
        );
    }
    Ok(ResolvedGraph { nets })
}

/// Apply digital drivers for one net and return the resolved level.
// Implements: SRS069
pub fn resolve_net_drivers(
    net: &ResolvedNet,
    drivers: &[DriverContrib],
    _policy: OnContention,
) -> ResolveOutcome {
    match net.net_type {
        NetType::Digital => resolve_digital(drivers),
        NetType::Analog => ResolveOutcome {
            level: DigitalLevel::Z,
            contention: false,
            diagnostic: Some("analog net uses scalar voltage, not digital resolve".into()),
        },
    }
}

/// Parse endpoint list without READY (structural only).
pub fn parse_net_endpoints(endpoints: &[String]) -> Result<Vec<ParsedEndpoint>, HarnessError> {
    endpoints.iter().map(|e| parse_endpoint(e)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::digital::DriverContrib;

    // Verifies: SRS069
    // Verifies: STD069
    #[test]
    fn fanout_uses_same_resolved_level() {
        let net = ResolvedNet {
            id: "enable".into(),
            net_type: NetType::Digital,
            endpoints: (0..4)
                .map(|i| ResolvedEndpoint {
                    controller: format!("ecu_{i}"),
                    net_name: "IN".into(),
                    drive_id: "IN".into(),
                    drivable: true,
                })
                .collect(),
        };
        let out = resolve_net_drivers(&net, &[DriverContrib::Strong(0)], OnContention::Error);
        assert_eq!(out.level, DigitalLevel::Low);
        assert_eq!(net.endpoints.len(), 4);
    }

    // Verifies: SRS071
    // Verifies: STD071
    #[test]
    fn unknown_controller_inventory_is_rejected() {
        let yaml = r#"
version: 1
name: demo
controllers:
  ecu_a:
    machine: devkit-mpc5744p
    firmware: a.elf
nets:
  enable:
    type: digital
    endpoints:
      - ecu_a:net:MISSING
"#;
        let cfg: crate::schema::HarnessConfig = serde_yaml::from_str(yaml).unwrap();
        let inventories = BTreeMap::new();
        let err = resolve_nets(&cfg, &inventories).unwrap_err().to_string();
        assert!(err.contains("ecu_a"), "{err}");
    }
}
