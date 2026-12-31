// SPDX-License-Identifier: GPL-2.0-or-later

use crate::can_iface::require_socketcan_up;
use crate::status::{ControllerState, ControllerStatus};
use crate::OrchestratorError;
use qsi_client::{Address, Client};
use qsi_harness::{BusType, HarnessConfig, SimulationMode};
use qsi_protocol::Hello;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use tracing::{info, warn};

/// How long a simulator may take to listen.
const START: Duration = Duration::from_secs(15);
/// The watchdog on a simulator that has gone silent.
const REPLY: Duration = Duration::from_secs(30);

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
            root: std::env::temp_dir().join("qemu-harness").join(safe),
        }
    }

    pub fn controller_dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    /// Where the simulator of a controller is told to listen: a Unix
    /// socket, private to the user, where the host has them, and any free
    /// port of 127.0.0.1 elsewhere.
    pub fn listen(&self, id: &str) -> Address {
        if cfg!(unix) {
            Address::Unix(self.controller_dir(id).join("sil.sock"))
        } else {
            Address::Tcp("127.0.0.1:0".into())
        }
    }

    /// What the simulator of a controller prints.
    pub fn log(&self, id: &str) -> PathBuf {
        self.controller_dir(id).join("e200-sim.log")
    }
}

/// The simulator: `E200_SIM`, or `e200-sim` on the search path.
pub fn e200_sim_bin() -> PathBuf {
    std::env::var_os("E200_SIM")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("e200-sim"))
}

/// Name of the network of CAN controller `index`. The controller with the
/// board's transceiver is `CAN0`; the others have the names of their
/// modules.
fn can_network(index: u32) -> String {
    match index {
        0 => "dut.CAN0".into(),
        n => format!("dut.CAN_{n}"),
    }
}

/// Arguments of `e200-sim` for one controller this harness starts.
///
/// Reference: plans/20261231_135615_e200-rs-backend.md, T08
// Implements: SRS067
// Implements: SRS137
pub fn build_sim_argv(
    cfg: &HarnessConfig,
    controller_id: &str,
    listen: &Address,
) -> Result<Vec<String>, OrchestratorError> {
    let c = cfg.controllers.get(controller_id).ok_or_else(|| {
        OrchestratorError::Message(format!("unknown controller `{controller_id}`"))
    })?;
    let mut args = vec![
        "serve".into(),
        c.firmware.to_string_lossy().into_owned(),
        "--board".into(),
        c.machine.clone(),
    ];
    args.extend(match listen {
        Address::Tcp(addr) => ["--tcp".into(), addr.clone()],
        Address::Unix(path) => ["--unix".into(), path.to_string_lossy().into_owned()],
    });
    for bus in cfg.buses.values() {
        if bus.bus_type != BusType::Socketcan {
            continue;
        }
        for ep in &bus.endpoints {
            let parsed = qsi_harness::parse_endpoint(ep)?;
            if parsed.controller != controller_id {
                continue;
            }
            if let qsi_harness::EndpointKind::Can { index } = parsed.kind {
                args.push("--can".into());
                args.push(format!("{}={}", can_network(index), bus.interface));
            }
        }
    }
    Ok(args)
}

pub struct ControllerHandle {
    pub id: String,
    pub owned: bool,
    pub child: Option<Child>,
    pub client: Option<Client>,
    /// Unknown when the simulator never listened.
    pub sil: Option<Address>,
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
            sil: self.sil.clone(),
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
    // Implements: SRS137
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
                        let sil = self.cfg.controllers[&id].socket.clone();
                        self.controllers.insert(
                            id.clone(),
                            ControllerHandle {
                                id: id.clone(),
                                owned: sil.is_none(),
                                child: None,
                                client: None,
                                sil,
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

        let mut child = if c.socket.is_some() {
            None
        } else {
            let listen = self.paths.listen(id);
            if let Address::Unix(path) = &listen {
                let _ = std::fs::remove_file(path);
            }
            let argv = build_sim_argv(&self.cfg, id, &listen)?;
            let bin = e200_sim_bin();
            info!(controller = %id, ?bin, ?argv, "starting e200-sim");
            let log = std::fs::File::create(self.paths.log(id))?;
            let child = Command::new(&bin)
                .args(&argv)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(log)
                .spawn()
                .map_err(|e| {
                    OrchestratorError::Message(format!(
                        "failed to start {}: {e} (set E200_SIM to e200-sim)",
                        bin.display()
                    ))
                })?;
            Some(child)
        };

        let connected = self.greet(id, c.socket, &mut child).await;
        let (sil, client) = match connected {
            Ok(connected) => connected,
            Err(e) => {
                if let Some(mut child) = child {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                return Err(e);
            }
        };
        self.controllers.insert(
            id.to_string(),
            ControllerHandle {
                id: id.to_string(),
                owned: child.is_some(),
                child,
                client: Some(client),
                sil: Some(sil),
                state: ControllerState::Running,
                detail: None,
            },
        );
        Ok(())
    }

    /// Connect to a simulator and start the session.
    async fn greet(
        &self,
        id: &str,
        socket: Option<Address>,
        child: &mut Option<Child>,
    ) -> Result<(Address, Client), OrchestratorError> {
        let log = self.paths.log(id);
        let (sil, mut client) = wait_connect_sil(socket, child, &log).await?;
        client.set_map_hash(self.cfg.controllers[id].map_hash.clone());
        let base = match self.cfg.simulation.mode {
            SimulationMode::FixedStep => Hello::lockstep(self.cfg.simulation.quantum_ns),
            SimulationMode::Free => Hello::default(),
            SimulationMode::Event => {
                return Err(OrchestratorError::Message(
                    "unsupported simulation mode `event`".into(),
                ));
            }
        };
        client
            .hello(Hello {
                on_disconnect: Some(on_disconnect(&self.cfg).into()),
                ..base
            })
            .await?;
        Ok((sil, client))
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
                        h.mark_failed(format!("e200-sim exited with {status}"));
                    }
                    Ok(None) => {}
                    Err(e) => h.mark_failed(format!("wait error: {e}")),
                }
            }
        }
    }

    /// Reset one controller. Its virtual time goes on.
    // Implements: SRS077
    pub async fn reset_one(&mut self, id: &str) -> Result<(), OrchestratorError> {
        let h = self
            .controllers
            .get_mut(id)
            .ok_or_else(|| OrchestratorError::Message(format!("unknown controller `{id}`")))?;
        if let Some(client) = h.client.as_mut() {
            client.reset_plant().await?;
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
            h.client = None;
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

/// What the client does with its drives when the session ends. The
/// simulation stands still without a client in every case.
fn on_disconnect(cfg: &HarnessConfig) -> &'static str {
    match cfg.simulation.on_disconnect {
        qsi_harness::OnDisconnect::Halt | qsi_harness::OnDisconnect::Release => "release",
        qsi_harness::OnDisconnect::Ignore => "hold",
    }
}

/// Connect to `socket`, or to where the simulator just started says in its
/// log that it listens. It picks a free port itself, so no other program can
/// take the port in between.
async fn wait_connect_sil(
    socket: Option<Address>,
    child: &mut Option<Child>,
    log: &Path,
) -> Result<(Address, Client), OrchestratorError> {
    let start = std::time::Instant::now();
    let mut last = String::from("it has not said where it listens");
    loop {
        if let Some(sil) = socket.clone().or_else(|| announced(log)) {
            match Client::connect_timeout(&sil, Duration::ZERO, REPLY).await {
                Ok(client) => return Ok((sil, client)),
                Err(e) => last = format!("{sil}: {e}"),
            }
        }
        if let Some(status) = child.as_mut().and_then(|c| c.try_wait().ok().flatten()) {
            let said = std::fs::read_to_string(log).unwrap_or_default();
            return Err(OrchestratorError::Message(format!(
                "e200-sim ended with {status}: {}",
                said.trim()
            )));
        }
        if start.elapsed() >= START {
            return Err(OrchestratorError::Message(format!(
                "timed out waiting for e200-sim: {last}"
            )));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The address in a line `serve: tcp HOST:PORT` or `serve: unix PATH`.
fn announced(log: &Path) -> Option<Address> {
    let text = std::fs::read_to_string(log).ok()?;
    text.split_inclusive('\n')
        // The last line can still be in the making.
        .filter_map(|line| line.strip_suffix('\n'))
        .filter_map(|line| line.trim_end().strip_prefix("serve: "))
        .find_map(|at| at.replacen(' ', ":", 1).parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use qsi_harness::validate_harness;

    // Verifies: SRS067
    // Verifies: STD067
    // Verifies: SRS137
    // Verifies: STD137
    #[test]
    fn argv_names_the_firmware_the_board_and_each_can_network() {
        let yaml = r#"
version: 1
name: demo
controllers:
  ecu_a:
    machine: devkit-mpc5744p
    firmware: firmware/controller_a.elf
  ecu_b:
    machine: devkit-mpc5744p
    firmware: firmware/controller_b.elf
buses:
  body:
    type: socketcan
    interface: vcan0
    endpoints: [ecu_a:can0, ecu_b:can1]
"#;
        let cfg: HarnessConfig = serde_yaml::from_str(yaml).unwrap();
        validate_harness(&cfg).unwrap();
        let argv = |id| build_sim_argv(&cfg, id, &Address::Unix("/tmp/sil.sock".into())).unwrap();
        assert_eq!(
            argv("ecu_a"),
            [
                "serve",
                "firmware/controller_a.elf",
                "--board",
                "devkit-mpc5744p",
                "--unix",
                "/tmp/sil.sock",
                "--can",
                "dut.CAN0=vcan0",
            ]
        );
        assert_eq!(argv("ecu_b")[7], "dut.CAN_1=vcan0");
        let tcp = Address::Tcp("127.0.0.1:0".into());
        let argv = build_sim_argv(&cfg, "ecu_a", &tcp).unwrap();
        assert_eq!(argv[4..6], ["--tcp", "127.0.0.1:0"]);
        assert!(build_sim_argv(&cfg, "ecu_c", &tcp).is_err());
    }

    // Verifies: SRS135
    // Verifies: STD135
    #[test]
    fn the_simulator_says_where_it_listens() {
        let log = std::env::temp_dir().join(format!("qsi-announced-{}.log", std::process::id()));
        for (text, address) in [
            ("", None),
            ("serve: tcp 127.0.0.1:43", None),
            (
                "note\nserve: tcp 127.0.0.1:43501\n",
                Some("tcp:127.0.0.1:43501"),
            ),
            #[cfg(unix)]
            ("serve: unix /tmp/a b.sock\n", Some("unix:/tmp/a b.sock")),
        ] {
            std::fs::write(&log, text).unwrap();
            let found = announced(&log).map(|a| a.to_string());
            assert_eq!(found.as_deref(), address, "{text:?}");
        }
        std::fs::remove_file(&log).unwrap();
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
            sil: None,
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
                sil: None,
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
                sil: None,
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
