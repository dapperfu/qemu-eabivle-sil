// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

use crate::can_iface::require_socketcan_up;
use crate::status::{ControllerState, ControllerStatus};
use crate::OrchestratorError;
use qsi_client::{Address, Client, Qmp};
use qsi_harness::{BusType, HarnessConfig, SimulationMode};
use qsi_protocol::Hello;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tokio::time::sleep;
use tracing::{info, warn};

/// How long a QEMU may take to listen.
const START: Duration = Duration::from_secs(15);
/// The watchdog on a harness that has gone silent.
const REPLY: Duration = Duration::from_secs(30);
/// Another program can take a free port before QEMU does.
const PORT_ATTEMPTS: usize = 3;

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

    /// What QEMU prints: why it did not start, above all.
    pub fn qemu_log(&self, id: &str) -> PathBuf {
        self.controller_dir(id).join("qemu.log")
    }
}

/// QEMU executable: `QEMU_BIN` or `qemu-system-e200`, the one with the boards.
pub fn qemu_bin() -> PathBuf {
    std::env::var_os("QEMU_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("qemu-system-e200"))
}

/// QEMU can hold the machine until a harness names the right board, but
/// only in lockstep, and only for a harness that knows the netlist hash.
fn strict(cfg: &HarnessConfig, map_hash: Option<&String>) -> bool {
    cfg.simulation.mode == SimulationMode::FixedStep && map_hash.is_some()
}

/// Build argv for one owned QEMU controller.
// Implements: SRS067
// Implements: SRS111
pub fn build_qemu_argv(
    cfg: &HarnessConfig,
    controller_id: &str,
    sil: &Address,
    qmp: &Address,
) -> Result<Vec<String>, OrchestratorError> {
    let c = cfg.controllers.get(controller_id).ok_or_else(|| {
        OrchestratorError::Message(format!("unknown controller `{controller_id}`"))
    })?;
    let firmware = c.firmware.to_string_lossy().into_owned();
    let mut machine = format!("{},sil={}", c.machine, sil.qemu_value());
    if strict(cfg, c.map_hash.as_ref()) {
        machine.push_str(",sil-strict=on");
    }
    // QEMU joins the interface by its name: SocketCAN on Linux, vcan-rs on
    // Windows.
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
                machine.push_str(&format!(
                    ",canbus{index}={}",
                    bus.interface.replace(',', ",,")
                ));
            }
        }
    }
    Ok(vec![
        "-M".into(),
        machine,
        "-qmp".into(),
        format!("{},server=on,wait=off", qmp.qemu_value()),
        "-icount".into(),
        "shift=4,sleep=off".into(),
        "-display".into(),
        "none".into(),
        "-kernel".into(),
        firmware,
    ])
}

pub struct ControllerHandle {
    pub id: String,
    pub owned: bool,
    pub child: Option<Child>,
    pub client: Option<Client>,
    pub qmp: Option<Qmp>,
    /// Unknown when QEMU never listened.
    pub sil: Option<Address>,
    pub qmp_address: Option<Address>,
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
            qmp: self.qmp_address.clone(),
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
        let mut failed = Vec::new();
        for id in ids {
            match self.start_one(&id).await {
                Ok(()) => {}
                Err(e) => {
                    warn!(controller = %id, error = %e, "controller failed to start");
                    failed.push((id, e.to_string()));
                }
            }
        }
        for (id, detail) in failed {
            let c = &self.cfg.controllers[&id];
            self.controllers.insert(
                id.clone(),
                ControllerHandle {
                    id,
                    owned: c.socket.is_none(),
                    child: None,
                    client: None,
                    qmp: None,
                    sil: c.socket.clone(),
                    qmp_address: c.qmp.clone(),
                    state: ControllerState::Failed,
                    detail: Some(detail),
                },
            );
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
        if let Some(sil) = c.socket {
            let client = wait_connect_sil(&sil, None).await?;
            let handle = self.session(id, client, sil, c.qmp).await?;
            self.controllers.insert(id.to_string(), handle);
            return Ok(());
        }

        std::fs::create_dir_all(self.paths.controller_dir(id))?;
        let mut attempt = 1;
        loop {
            let [sil, qmp] = Address::free_tcp()?;
            let mut child = self.spawn(id, &sil, &qmp)?;
            let started = match wait_connect_sil(&sil, Some(&mut child)).await {
                Ok(client) => self.session(id, client, sil, Some(qmp)).await,
                Err(e) => Err(e),
            };
            match started {
                Ok(mut handle) => {
                    handle.owned = true;
                    handle.child = Some(child);
                    self.controllers.insert(id.to_string(), handle);
                    return Ok(());
                }
                Err(e) => {
                    // Nobody else would stop it.
                    let _ = child.kill();
                    let _ = child.wait();
                    let said = last_line(&self.paths.qemu_log(id));
                    if attempt < PORT_ATTEMPTS && port_taken(&said) {
                        warn!(controller = %id, said, "port taken; trying others");
                        attempt += 1;
                        continue;
                    }
                    return Err(if said.is_empty() {
                        e
                    } else {
                        OrchestratorError::Message(format!("{e}; QEMU: {said}"))
                    });
                }
            }
        }
    }

    fn spawn(&self, id: &str, sil: &Address, qmp: &Address) -> Result<Child, OrchestratorError> {
        let argv = build_qemu_argv(&self.cfg, id, sil, qmp)?;
        let bin = qemu_bin();
        info!(controller = %id, ?bin, ?argv, "spawning QEMU");
        let log = std::fs::File::create(self.paths.qemu_log(id))?;
        Command::new(&bin)
            .args(&argv)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .map_err(|e| {
                OrchestratorError::Message(format!(
                    "failed to spawn {}: {e} (set QEMU_BIN to the e200 fork's qemu-system-e200)",
                    bin.display()
                ))
            })
    }

    /// HELLO and QMP on a connection to a QEMU, whoever started it.
    async fn session(
        &self,
        id: &str,
        mut client: Client,
        sil: Address,
        qmp_address: Option<Address>,
    ) -> Result<ControllerHandle, OrchestratorError> {
        let on_disconnect = Some(on_disconnect_wire(&self.cfg));
        let hello = match self.cfg.simulation.mode {
            SimulationMode::FixedStep => Hello {
                mode: Some("lockstep".into()),
                quantum_ns: Some(self.cfg.simulation.quantum_ns),
                on_disconnect,
                ..Hello::default()
            },
            SimulationMode::Free => Hello {
                mode: Some("free".into()),
                on_disconnect,
                ..Hello::default()
            },
            SimulationMode::Event => {
                return Err(OrchestratorError::Message(
                    "unsupported simulation mode `event`".into(),
                ));
            }
        };
        client.set_map_hash(self.cfg.controllers[id].map_hash.clone());
        client.hello(hello).await?;
        let qmp = match &qmp_address {
            None => None,
            Some(address) => match Qmp::connect(address).await {
                Ok(q) => Some(q),
                Err(e) => {
                    warn!(controller = %id, error = %e, "QMP connect failed; lifecycle limited");
                    None
                }
            },
        };
        Ok(ControllerHandle {
            id: id.to_string(),
            owned: false,
            child: None,
            client: Some(client),
            qmp,
            sil: Some(sil),
            qmp_address,
            state: ControllerState::Running,
            detail: None,
        })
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

/// QEMU knows `release` and `hold`. A lockstep machine stops by itself when
/// the harness goes, which is what `halt` adds to `release`.
fn on_disconnect_wire(cfg: &HarnessConfig) -> String {
    match cfg.simulation.on_disconnect {
        qsi_harness::OnDisconnect::Halt | qsi_harness::OnDisconnect::Release => "release".into(),
        qsi_harness::OnDisconnect::Ignore => "hold".into(),
    }
}

/// Connect once QEMU listens. Gives up at once when @child has exited: then
/// whoever answers on the port is not our QEMU.
async fn wait_connect_sil(
    sil: &Address,
    mut child: Option<&mut Child>,
) -> Result<Client, OrchestratorError> {
    let start = Instant::now();
    loop {
        let connected = Client::connect_timeout(sil, Duration::ZERO, REPLY).await;
        if let Some(child) = child.as_mut() {
            if let Some(status) = child.try_wait()? {
                return Err(OrchestratorError::Message(format!(
                    "QEMU exited with {status} before it listened on {sil}"
                )));
            }
        }
        match connected {
            Ok(c) => return Ok(c),
            Err(e) if start.elapsed() >= START => {
                return Err(OrchestratorError::Message(format!(
                    "timed out waiting for the SIL at {sil}: {e}"
                )));
            }
            Err(_) => sleep(Duration::from_millis(50)).await,
        }
    }
}

/// The last thing QEMU printed, or nothing.
fn last_line(log: &Path) -> String {
    std::fs::read(log)
        .map(|text| {
            String::from_utf8_lossy(&text)
                .lines()
                .map(str::trim)
                .rfind(|line| !line.is_empty())
                .unwrap_or_default()
                .to_string()
        })
        .unwrap_or_default()
}

/// QEMU says `cannot listen on` for the SIL and `Failed to find an available
/// port` for QMP.
fn port_taken(said: &str) -> bool {
    said.contains("cannot listen on") || said.contains("available port")
}

#[cfg(test)]
mod tests {
    use super::*;
    use qsi_harness::validate_harness;

    fn addresses() -> [Address; 2] {
        ["tcp:127.0.0.1:5744", "tcp:127.0.0.1:5746"].map(|a| a.parse().unwrap())
    }

    /// The value of -M for `ecu_a` of a config with these parts.
    fn machine(simulation: &str, controller: &str, rest: &str) -> String {
        let yaml = format!(
            "version: 1\nname: demo\nsimulation:\n  {simulation}\ncontrollers:\n  ecu_a:\n    \
             machine: devkit-mpc5744p\n    firmware: a.elf\n{controller}{rest}"
        );
        let cfg: HarnessConfig = serde_yaml::from_str(&yaml).unwrap();
        validate_harness(&cfg).unwrap();
        let [sil, qmp] = addresses();
        let argv = build_qemu_argv(&cfg, "ecu_a", &sil, &qmp).unwrap();
        assert_eq!(argv[0], "-M");
        argv[1].clone()
    }

    #[test]
    fn strict_needs_lockstep_and_the_hash() {
        let hash = "    map_hash: 5ba9b98e6deaec93\n";
        assert_eq!(
            machine("mode: fixed_step", hash, ""),
            "devkit-mpc5744p,sil=tcp:127.0.0.1:5744,sil-strict=on"
        );
        // QEMU refuses these in strict mode.
        for (mode, hash) in [("fixed_step", ""), ("free", hash), ("free", "")] {
            assert_eq!(
                machine(&format!("mode: {mode}"), hash, ""),
                "devkit-mpc5744p,sil=tcp:127.0.0.1:5744"
            );
        }
    }

    // Verifies: SRS111
    // Verifies: STD111
    #[test]
    fn a_bus_joins_its_interface_by_name() {
        let buses = "buses:\n  b:\n    type: socketcan\n    interface: vcan0\n    \
                     endpoints: [\"ecu_a:can1\"]\n";
        assert_eq!(
            machine("mode: free", "", buses),
            "devkit-mpc5744p,sil=tcp:127.0.0.1:5744,canbus1=vcan0"
        );
    }

    #[test]
    fn on_disconnect_uses_the_words_qemu_knows() {
        for (ours, qemu) in [
            ("halt", "release"),
            ("release", "release"),
            ("ignore", "hold"),
        ] {
            let cfg: HarnessConfig = serde_yaml::from_str(&format!(
                "version: 1\nname: demo\nsimulation:\n  mode: free\n  on_disconnect: {ours}\ncontrollers: {{}}\n"
            ))
            .unwrap();
            assert_eq!(on_disconnect_wire(&cfg), qemu);
        }
    }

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
        let [sil, qmp] = addresses();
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
            sil: None,
            qmp_address: None,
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
                sil: None,
                qmp_address: None,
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
                sil: None,
                qmp_address: None,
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
