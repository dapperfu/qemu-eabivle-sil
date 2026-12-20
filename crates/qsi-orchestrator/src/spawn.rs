// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

use crate::can_iface::require_socketcan_up;
use crate::status::{ControllerState, ControllerStatus};
use crate::OrchestratorError;
use qsi_client::{Client, Qmp};
use qsi_harness::{BusType, HarnessConfig, SimulationMode};
use qsi_protocol::Hello;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use tokio::time::sleep;
use tracing::{info, warn};

/// Runtime directory layout for one harness instance.
#[derive(Clone, Debug)]
pub struct RuntimePaths {
    pub root: PathBuf,
}

impl RuntimePaths {
    pub fn for_name(name: &str) -> Self {
        let safe: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        Self {
            root: PathBuf::from(format!("/tmp/qemu-harness/{safe}")),
        }
    }

    pub fn controller_dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    pub fn sil_socket(&self, id: &str) -> PathBuf {
        self.controller_dir(id).join("sil.sock")
    }

    pub fn qmp_socket(&self, id: &str) -> PathBuf {
        self.controller_dir(id).join("qmp.sock")
    }
}

/// QEMU executable: `QEMU_BIN` or `qemu-system-ppc`.
pub fn qemu_bin() -> PathBuf {
    std::env::var_os("QEMU_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("qemu-system-ppc"))
}

/// Build argv for one owned QEMU controller.
// Implements: SRS067
pub fn build_qemu_argv(
    cfg: &HarnessConfig,
    controller_id: &str,
    sil: &Path,
    qmp: &Path,
) -> Result<Vec<String>, OrchestratorError> {
    let c = cfg.controllers.get(controller_id).ok_or_else(|| {
        OrchestratorError::Message(format!("unknown controller `{controller_id}`"))
    })?;
    let firmware = c.firmware.to_string_lossy().into_owned();
    let machine = &c.machine;
    let sil_id = "sil";
    let mut args = vec![
        "-M".into(),
        format!("{machine},sil={sil_id},sil-strict=on"),
        "-chardev".into(),
        format!(
            "socket,id={sil_id},path={},server=on,wait=off",
            sil.display()
        ),
        "-qmp".into(),
        format!("unix:{},server=on,wait=off", qmp.display()),
        "-icount".into(),
        "shift=4,sleep=off".into(),
        "-display".into(),
        "none".into(),
        "-kernel".into(),
        firmware,
    ];

    // Attach SocketCAN objects for buses that list this controller.
    for (bus_id, bus) in &cfg.buses {
        if bus.bus_type != BusType::Socketcan {
            continue;
        }
        let mut attached = false;
        for ep in &bus.endpoints {
            let parsed = qsi_harness::parse_endpoint(ep)?;
            if parsed.controller == controller_id {
                if let qsi_harness::EndpointKind::Can { index } = parsed.kind {
                    let canbus = format!("canbus_{bus_id}");
                    let host = format!("hostcan_{bus_id}_{controller_id}");
                    args.push("-object".into());
                    args.push(format!("can-bus,id={canbus}"));
                    args.push("-object".into());
                    args.push(format!(
                        "can-host-socketcan,id={host},if={},canbus={canbus}",
                        bus.interface
                    ));
                    // Machine-specific FlexCAN attach: common e200 fork pattern.
                    args.push("-global".into());
                    args.push(format!("mpc57xx-flexcan.canbus{index}={canbus}"));
                    attached = true;
                    break;
                }
            }
        }
        if !attached {
            continue;
        }
    }

    Ok(args)
}

pub struct ControllerHandle {
    pub id: String,
    pub owned: bool,
    pub child: Option<Child>,
    pub client: Option<Client>,
    pub qmp: Option<Qmp>,
    pub sil_socket: PathBuf,
    pub qmp_socket: PathBuf,
    pub state: ControllerState,
    pub detail: Option<String>,
}

impl ControllerHandle {
    pub fn status(&self) -> ControllerStatus {
        let pid = self.child.as_ref().map(|c| c.id());
        ControllerStatus {
            id: self.id.clone(),
            state: self.state,
            pid,
            sil_socket: self.sil_socket.clone(),
            qmp_socket: self.qmp_socket.clone(),
            owned: self.owned,
            detail: self.detail.clone(),
        }
    }

    /// Mark failed without panicking the harness.
    // Implements: SRS076
    pub fn mark_failed(&mut self, detail: impl Into<String>) {
        self.state = ControllerState::Failed;
        self.detail = Some(detail.into());
        self.client = None;
        self.qmp = None;
    }
}

pub struct Orchestrator {
    pub cfg: HarnessConfig,
    pub paths: RuntimePaths,
    pub controllers: BTreeMap<String, ControllerHandle>,
}

impl Orchestrator {
    pub fn new(cfg: HarnessConfig) -> Self {
        let paths = RuntimePaths::for_name(&cfg.name);
        Self {
            cfg,
            paths,
            controllers: BTreeMap::new(),
        }
    }

    /// Validate SocketCAN buses then start or attach every controller.
    // Implements: SRS066
    // Implements: SRS073
    pub async fn up(&mut self) -> Result<(), OrchestratorError> {
        for (bus_id, bus) in &self.cfg.buses {
            if bus.bus_type == BusType::Socketcan {
                require_socketcan_up(&bus.interface)
                    .map_err(|e| OrchestratorError::Message(format!("bus `{bus_id}`: {e}")))?;
            }
        }

        std::fs::create_dir_all(&self.paths.root)?;

        let ids: Vec<String> = self.cfg.controllers.keys().cloned().collect();
        for id in ids {
            match self.start_one(&id).await {
                Ok(()) => {}
                Err(e) => {
                    warn!(controller = %id, error = %e, "controller failed to start");
                    if let Some(h) = self.controllers.get_mut(&id) {
                        h.mark_failed(e.to_string());
                    } else {
                        let sil = self.paths.sil_socket(&id);
                        let qmp = self.paths.qmp_socket(&id);
                        self.controllers.insert(
                            id.clone(),
                            ControllerHandle {
                                id: id.clone(),
                                owned: true,
                                child: None,
                                client: None,
                                qmp: None,
                                sil_socket: sil,
                                qmp_socket: qmp,
                                state: ControllerState::Failed,
                                detail: Some(e.to_string()),
                            },
                        );
                    }
                }
            }
        }
        Ok(())
    }

    async fn start_one(&mut self, id: &str) -> Result<(), OrchestratorError> {
        let c = self
            .cfg
            .controllers
            .get(id)
            .cloned()
            .ok_or_else(|| OrchestratorError::Message(format!("unknown controller `{id}`")))?;
        let dir = self.paths.controller_dir(id);
        std::fs::create_dir_all(&dir)?;

        let (sil, qmp, owned, child) = if let Some(sock) = &c.socket {
            let qmp_path = c.qmp.clone().unwrap_or_else(|| self.paths.qmp_socket(id));
            (sock.clone(), qmp_path, false, None)
        } else {
            let sil = self.paths.sil_socket(id);
            let qmp = self.paths.qmp_socket(id);
            let _ = std::fs::remove_file(&sil);
            let _ = std::fs::remove_file(&qmp);
            let argv = build_qemu_argv(&self.cfg, id, &sil, &qmp)?;
            let bin = qemu_bin();
            info!(controller = %id, ?bin, ?argv, "spawning QEMU");
            let mut cmd = Command::new(&bin);
            cmd.args(&argv)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let child = cmd.spawn().map_err(|e| {
                OrchestratorError::Message(format!(
                    "failed to spawn {}: {e} (set QEMU_BIN to the e200 qemu-system-ppc)",
                    bin.display()
                ))
            })?;
            (sil, qmp, true, Some(child))
        };

        let mut handle = ControllerHandle {
            id: id.to_string(),
            owned,
            child,
            client: None,
            qmp: None,
            sil_socket: sil.clone(),
            qmp_socket: qmp.clone(),
            state: ControllerState::Starting,
            detail: None,
        };

        // Wait for the SIL socket to appear, then HELLO.
        let client = wait_connect_sil(&sil, Duration::from_secs(15)).await?;
        let mut client = client;
        let hello = match self.cfg.simulation.mode {
            SimulationMode::FixedStep => Hello {
                mode: Some("lockstep".into()),
                quantum_ns: Some(self.cfg.simulation.quantum_ns),
                on_disconnect: Some(on_disconnect_wire(&self.cfg)),
                ..Hello::default()
            },
            SimulationMode::Free => Hello {
                mode: Some("free".into()),
                on_disconnect: Some(on_disconnect_wire(&self.cfg)),
                ..Hello::default()
            },
            SimulationMode::Event => {
                return Err(OrchestratorError::Message(
                    "unsupported simulation mode `event`".into(),
                ));
            }
        };
        client.hello(hello).await?;
        let qmp_client = match Qmp::connect(&qmp).await {
            Ok(q) => Some(q),
            Err(e) => {
                warn!(controller = %id, error = %e, "QMP connect failed; lifecycle limited");
                None
            }
        };

        handle.client = Some(client);
        handle.qmp = qmp_client;
        handle.state = ControllerState::Running;
        self.controllers.insert(id.to_string(), handle);
        Ok(())
    }

    pub fn ps(&self) -> Vec<ControllerStatus> {
        self.controllers.values().map(|h| h.status()).collect()
    }

    /// Refresh child liveness; mark exited children failed without aborting.
    // Implements: SRS076
    pub fn poll_children(&mut self) {
        let ids: Vec<String> = self.controllers.keys().cloned().collect();
        for id in ids {
            let Some(h) = self.controllers.get_mut(&id) else {
                continue;
            };
            if h.state != ControllerState::Running {
                continue;
            }
            if let Some(child) = h.child.as_mut() {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        h.mark_failed(format!("QEMU exited with {status}"));
                    }
                    Ok(None) => {}
                    Err(e) => h.mark_failed(format!("wait error: {e}")),
                }
            }
        }
    }

    /// Reset one controller via QMP + SIL RESET when available.
    // Implements: SRS077
    pub async fn reset_one(&mut self, id: &str) -> Result<(), OrchestratorError> {
        let h = self
            .controllers
            .get_mut(id)
            .ok_or_else(|| OrchestratorError::Message(format!("unknown controller `{id}`")))?;
        if let Some(qmp) = h.qmp.as_mut() {
            qmp.system_reset().await?;
        }
        if let Some(client) = h.client.as_mut() {
            let _ = client.reset_plant().await;
        }
        Ok(())
    }

    pub async fn reset_all(&mut self) -> Result<(), OrchestratorError> {
        let ids: Vec<String> = self.controllers.keys().cloned().collect();
        for id in ids {
            self.reset_one(&id).await?;
        }
        Ok(())
    }

    /// Stop owned children; detach leaves foreign processes alone.
    pub async fn down(&mut self) -> Result<(), OrchestratorError> {
        let ids: Vec<String> = self.controllers.keys().cloned().collect();
        for id in ids {
            let Some(mut h) = self.controllers.remove(&id) else {
                continue;
            };
            if let Some(qmp) = h.qmp.as_mut() {
                let _ = qmp.quit().await;
            }
            h.client = None;
            h.qmp = None;
            if h.owned {
                if let Some(mut child) = h.child.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
            h.state = ControllerState::Stopped;
        }
        Ok(())
    }

    pub fn inventories(&self) -> BTreeMap<String, qsi_client::Inventory> {
        let mut out = BTreeMap::new();
        for (id, h) in &self.controllers {
            if let Some(client) = &h.client {
                if let Some(inv) = client.inventory() {
                    out.insert(id.clone(), inv.clone());
                }
            }
        }
        out
    }
}

fn on_disconnect_wire(cfg: &HarnessConfig) -> String {
    match cfg.simulation.on_disconnect {
        qsi_harness::OnDisconnect::Halt => "halt".into(),
        qsi_harness::OnDisconnect::Release => "release".into(),
        qsi_harness::OnDisconnect::Ignore => "ignore".into(),
    }
}

async fn wait_connect_sil(path: &Path, budget: Duration) -> Result<Client, OrchestratorError> {
    let start = std::time::Instant::now();
    loop {
        match Client::connect(path).await {
            Ok(c) => return Ok(c),
            Err(e) => {
                if start.elapsed() >= budget {
                    return Err(OrchestratorError::Message(format!(
                        "timed out waiting for SIL socket {}: {e}",
                        path.display()
                    )));
                }
                sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qsi_harness::validate_harness;

    // Verifies: SRS067
    // Verifies: STD067
    #[test]
    fn argv_includes_kernel_path_unchanged() {
        let yaml = r#"
version: 1
name: demo
controllers:
  ecu_a:
    machine: devkit-mpc5744p
    firmware: firmware/controller_a.elf
"#;
        let cfg: HarnessConfig = serde_yaml::from_str(yaml).unwrap();
        validate_harness(&cfg).unwrap();
        let sil = PathBuf::from("/tmp/sil.sock");
        let qmp = PathBuf::from("/tmp/qmp.sock");
        let argv = build_qemu_argv(&cfg, "ecu_a", &sil, &qmp).unwrap();
        let kernel = argv.iter().position(|a| a == "-kernel").unwrap();
        assert_eq!(argv[kernel + 1], "firmware/controller_a.elf");
    }

    // Verifies: SRS066
    // Verifies: STD066
    #[test]
    fn failure_isolation_marks_one_failed() {
        let mut h = ControllerHandle {
            id: "ecu_a".into(),
            owned: true,
            child: None,
            client: None,
            qmp: None,
            sil_socket: PathBuf::from("/tmp/a"),
            qmp_socket: PathBuf::from("/tmp/aq"),
            state: ControllerState::Running,
            detail: None,
        };
        h.mark_failed("exit 1");
        assert_eq!(h.state, ControllerState::Failed);
        assert!(h.detail.as_deref().unwrap().contains("exit 1"));
    }

    // Verifies: SRS076
    // Verifies: STD076
    #[test]
    fn mark_failed_does_not_panic_orchestrator_maps() {
        let yaml = r#"
version: 1
name: demo
controllers:
  ecu_a:
    machine: devkit-mpc5744p
    firmware: a.elf
  ecu_b:
    machine: devkit-mpc5744p
    firmware: b.elf
"#;
        let cfg: HarnessConfig = serde_yaml::from_str(yaml).unwrap();
        let mut orch = Orchestrator::new(cfg);
        orch.controllers.insert(
            "ecu_a".into(),
            ControllerHandle {
                id: "ecu_a".into(),
                owned: true,
                child: None,
                client: None,
                qmp: None,
                sil_socket: PathBuf::from("/tmp/a"),
                qmp_socket: PathBuf::from("/tmp/aq"),
                state: ControllerState::Running,
                detail: None,
            },
        );
        orch.controllers.insert(
            "ecu_b".into(),
            ControllerHandle {
                id: "ecu_b".into(),
                owned: true,
                child: None,
                client: None,
                qmp: None,
                sil_socket: PathBuf::from("/tmp/b"),
                qmp_socket: PathBuf::from("/tmp/bq"),
                state: ControllerState::Running,
                detail: None,
            },
        );
        orch.controllers
            .get_mut("ecu_a")
            .unwrap()
            .mark_failed("boom");
        let ps = orch.ps();
        assert!(ps
            .iter()
            .any(|s| s.id == "ecu_a" && s.state == ControllerState::Failed));
        assert!(ps
            .iter()
            .any(|s| s.id == "ecu_b" && s.state == ControllerState::Running));
    }
}
