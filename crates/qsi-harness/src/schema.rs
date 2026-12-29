// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

use crate::endpoint::parse_endpoint;
use crate::HarnessError;
use qsi_client::Address;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SimulationMode {
    Free,
    #[serde(alias = "lockstep")]
    FixedStep,
    /// Explicitly unsupported (HRN-017 / SRS082).
    Event,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OnContention {
    Error,
    Warn,
    Continue,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OnDisconnect {
    /// Let go of the pins. A lockstep machine also stops, by itself.
    Halt,
    /// Let go of the pins.
    Release,
    /// Leave the pins driven as they are.
    Ignore,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NetType {
    Digital,
    Analog,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BusType {
    Socketcan,
    /// Explicitly unsupported.
    Lin,
    Uart,
    Spi,
    I2c,
    Ethernet,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SimulationConfig {
    pub mode: SimulationMode,
    #[serde(default = "default_quantum_ns")]
    pub quantum_ns: i64,
    #[serde(default)]
    pub duration: Option<String>,
    #[serde(default = "default_on_contention")]
    pub on_contention: OnContention,
    #[serde(default = "default_on_disconnect")]
    pub on_disconnect: OnDisconnect,
}

fn default_quantum_ns() -> i64 {
    1000
}

fn default_on_contention() -> OnContention {
    OnContention::Error
}

fn default_on_disconnect() -> OnDisconnect {
    OnDisconnect::Halt
}

impl Default for SimulationConfig {
    fn default() -> Self {
        Self {
            mode: SimulationMode::Free,
            quantum_ns: default_quantum_ns(),
            duration: None,
            on_contention: default_on_contention(),
            on_disconnect: default_on_disconnect(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct ControllerConfig {
    pub machine: String,
    pub firmware: PathBuf,
    /// Attach to a QEMU that already listens here (`tcp:HOST:PORT` or a
    /// Unix socket) instead of starting one.
    #[serde(default)]
    pub socket: Option<Address>,
    /// QMP of the attached QEMU. Without it there is no reset or quit.
    #[serde(default)]
    pub qmp: Option<Address>,
    /// The board's netlist hash, READY's `map_hash`. QEMU refuses the
    /// session when the board has another one. With `mode: fixed_step` it
    /// also starts QEMU in strict mode.
    #[serde(default)]
    pub map_hash: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct NetConfig {
    #[serde(rename = "type")]
    pub net_type: NetType,
    pub endpoints: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct BusConfig {
    #[serde(rename = "type")]
    pub bus_type: BusType,
    pub interface: String,
    pub endpoints: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct CaptureConfig {
    #[serde(default = "default_capture_format")]
    pub format: String,
    #[serde(default)]
    pub output: Option<PathBuf>,
    #[serde(default)]
    pub nets: Option<String>,
}

fn default_capture_format() -> String {
    "vcd".into()
}

#[derive(Clone, Debug, Deserialize)]
pub struct HarnessConfig {
    pub version: u32,
    pub name: String,
    #[serde(default)]
    pub simulation: SimulationConfig,
    pub controllers: BTreeMap<String, ControllerConfig>,
    #[serde(default)]
    pub nets: BTreeMap<String, NetConfig>,
    #[serde(default)]
    pub buses: BTreeMap<String, BusConfig>,
    #[serde(default)]
    pub capture: Option<CaptureConfig>,
}

/// Load harness YAML from a file.
pub fn load_harness(path: impl AsRef<Path>) -> Result<HarnessConfig, HarnessError> {
    let text = std::fs::read_to_string(path)?;
    let cfg: HarnessConfig = serde_yaml::from_str(&text)?;
    validate_harness(&cfg)?;
    Ok(cfg)
}

/// Structural validation without starting QEMU or consulting READY.
// Implements: SRS079
// Implements: SRS082
pub fn validate_harness(cfg: &HarnessConfig) -> Result<(), HarnessError> {
    if cfg.version != 1 {
        return Err(HarnessError::Message(format!(
            "unsupported harness version {}; only version 1 is accepted",
            cfg.version
        )));
    }
    if cfg.name.trim().is_empty() {
        return Err(HarnessError::Message(
            "harness name must not be empty".into(),
        ));
    }
    if cfg.controllers.is_empty() {
        return Err(HarnessError::Message(
            "harness must declare at least one controller".into(),
        ));
    }
    match cfg.simulation.mode {
        SimulationMode::Event => {
            return Err(HarnessError::Message(
                "unsupported simulation mode `event` (event-synchronized execution is not implemented)".into(),
            ));
        }
        SimulationMode::Free | SimulationMode::FixedStep => {}
    }
    if cfg.simulation.quantum_ns <= 0 {
        return Err(HarnessError::Message(
            "simulation.quantum_ns must be positive".into(),
        ));
    }

    for (id, c) in &cfg.controllers {
        if c.machine.trim().is_empty() {
            return Err(HarnessError::Message(format!(
                "controller `{id}`: machine must not be empty"
            )));
        }
        let attach = c.socket.is_some();
        if !attach && c.firmware.as_os_str().is_empty() {
            return Err(HarnessError::Message(format!(
                "controller `{id}`: firmware path is required unless socket is set for attach"
            )));
        }
    }

    for (net_id, net) in &cfg.nets {
        if net.endpoints.is_empty() {
            return Err(HarnessError::Message(format!(
                "net `{net_id}`: at least one endpoint is required"
            )));
        }
        for ep in &net.endpoints {
            let parsed = parse_endpoint(ep)?;
            if !cfg.controllers.contains_key(&parsed.controller) {
                return Err(HarnessError::Message(format!(
                    "net `{net_id}`: endpoint `{ep}` names unknown controller `{}`",
                    parsed.controller
                )));
            }
            match parsed.kind {
                crate::endpoint::EndpointKind::Net { .. } => {}
                crate::endpoint::EndpointKind::Can { .. } => {
                    return Err(HarnessError::Message(format!(
                        "net `{net_id}`: CAN endpoints belong under buses, not nets (`{ep}`)"
                    )));
                }
            }
        }
    }

    for (bus_id, bus) in &cfg.buses {
        match bus.bus_type {
            BusType::Socketcan => {}
            BusType::Lin => {
                return Err(HarnessError::Message(format!(
                    "bus `{bus_id}`: unsupported bus type `lin`"
                )));
            }
            BusType::Uart | BusType::Spi | BusType::I2c | BusType::Ethernet => {
                return Err(HarnessError::Message(format!(
                    "bus `{bus_id}`: unsupported bus type (only socketcan is implemented)"
                )));
            }
        }
        if bus.interface.trim().is_empty() {
            return Err(HarnessError::Message(format!(
                "bus `{bus_id}`: interface must not be empty"
            )));
        }
        if bus.endpoints.is_empty() {
            return Err(HarnessError::Message(format!(
                "bus `{bus_id}`: at least one endpoint is required"
            )));
        }
        for ep in &bus.endpoints {
            let parsed = parse_endpoint(ep)?;
            if !cfg.controllers.contains_key(&parsed.controller) {
                return Err(HarnessError::Message(format!(
                    "bus `{bus_id}`: endpoint `{ep}` names unknown controller `{}`",
                    parsed.controller
                )));
            }
            match parsed.kind {
                crate::endpoint::EndpointKind::Can { .. } => {}
                crate::endpoint::EndpointKind::Net { .. } => {
                    return Err(HarnessError::Message(format!(
                        "bus `{bus_id}`: endpoints must be controller:canN (`{ep}`)"
                    )));
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_yaml() -> &'static str {
        r#"
version: 1
name: demo
simulation:
  mode: free
  quantum_ns: 1000
controllers:
  ecu_a:
    machine: devkit-mpc5744p
    firmware: a.elf
  ecu_b:
    machine: devkit-mpc5744p
    firmware: b.elf
nets:
  enable:
    type: digital
    endpoints:
      - ecu_a:net:ENABLE_OUT
      - ecu_b:net:ENABLE_IN
"#
    }

    // Verifies: SRS079
    // Verifies: STD079
    #[test]
    fn validate_accepts_minimal_and_rejects_event_mode() {
        let cfg: HarnessConfig = serde_yaml::from_str(minimal_yaml()).unwrap();
        validate_harness(&cfg).unwrap();

        let bad = minimal_yaml().replace("mode: free", "mode: event");
        let cfg: HarnessConfig = serde_yaml::from_str(&bad).unwrap();
        let err = validate_harness(&cfg).unwrap_err().to_string();
        assert!(err.contains("event"), "{err}");
    }

    // Verifies: SRS082
    // Verifies: STD082
    #[test]
    fn validate_rejects_lin_bus() {
        let yaml = r#"
version: 1
name: demo
controllers:
  ecu_a:
    machine: devkit-mpc5744p
    firmware: a.elf
buses:
  lin0:
    type: lin
    interface: vlin0
    endpoints:
      - ecu_a:can0
"#;
        let cfg: HarnessConfig = serde_yaml::from_str(yaml).unwrap();
        let err = validate_harness(&cfg).unwrap_err().to_string();
        assert!(err.contains("lin"), "{err}");
    }

    // Verifies: SRS070
    // Verifies: STD070
    #[test]
    fn validate_without_architecture_field() {
        let cfg: HarnessConfig = serde_yaml::from_str(minimal_yaml()).unwrap();
        validate_harness(&cfg).unwrap();
    }
}
