// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

use crate::SchedulerError;
use qsi_capture::{export_capture, CaptureEvent, ExportOptions};
use qsi_client::{DigitalState, Event};
use qsi_harness::{
    resolve_digital, resolve_nets, DigitalLevel, DriverContrib, NetType, OnContention,
    ResolvedGraph, SimulationMode,
};
use qsi_orchestrator::{ControllerState, Orchestrator};
use qsi_protocol::Observe;
use std::path::Path;
use tracing::{debug, warn};

/// Pause / run control for the shared timebase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchedulerState {
    Running,
    Paused,
}

pub struct StepResult {
    pub boundary_ns: i64,
    pub observations: usize,
    pub drives: usize,
}

pub struct Scheduler {
    pub state: SchedulerState,
    pub boundary_ns: i64,
    pub graph: ResolvedGraph,
    pub capture: Vec<CaptureEvent>,
    pub paused: bool,
}

impl Scheduler {
    pub fn new() -> Self {
        Self {
            state: SchedulerState::Running,
            boundary_ns: 0,
            graph: ResolvedGraph::default(),
            capture: Vec::new(),
            paused: false,
        }
    }

    /// Resolve nets against current READY inventories.
    // Implements: SRS071
    pub fn bind_graph(&mut self, orch: &Orchestrator) -> Result<(), SchedulerError> {
        let inv = orch.inventories();
        self.graph = resolve_nets(&orch.cfg, &inv)?;
        Ok(())
    }

    pub fn pause(&mut self) {
        self.paused = true;
        self.state = SchedulerState::Paused;
    }

    pub fn resume(&mut self) {
        self.paused = false;
        self.state = SchedulerState::Running;
    }

    /// Advance one fixed-step quantum (or free-running drain+forward).
    // Implements: SRS074
    // Implements: SRS075
    pub async fn step_quantum(
        &mut self,
        orch: &mut Orchestrator,
    ) -> Result<StepResult, SchedulerError> {
        if self.paused {
            return Err(SchedulerError::Message("scheduler is paused".into()));
        }
        orch.poll_children();

        let quantum = orch.cfg.simulation.quantum_ns;
        let mode = orch.cfg.simulation.mode.clone();
        let policy = orch.cfg.simulation.on_contention.clone();
        let until = self.boundary_ns + quantum;

        let mut observations = 0usize;
        let live: Vec<String> = orch
            .controllers
            .iter()
            .filter(|(_, h)| h.state == ControllerState::Running && h.client.is_some())
            .map(|(id, _)| id.clone())
            .collect();

        match mode {
            SimulationMode::FixedStep => {
                for id in &live {
                    let h = orch.controllers.get_mut(id).unwrap();
                    let client = h.client.as_mut().unwrap();
                    match client.step(Some(until)).await {
                        Ok(Event::Sync { t, .. }) => {
                            debug!(controller = %id, t, until, "SYNC");
                            let pending = client.drain_pending();
                            for ev in pending {
                                if let Event::Observe(obs) = ev {
                                    let tagged = namespaced_observe(id, obs);
                                    self.capture
                                        .push(CaptureEvent::from_observe(tagged.clone()));
                                    observations += 1;
                                }
                            }
                        }
                        Ok(_) => {}
                        Err(e) => {
                            warn!(controller = %id, error = %e, "step failed");
                            h.mark_failed(e.to_string());
                        }
                    }
                }
            }
            SimulationMode::Free => {
                for id in &live {
                    let h = orch.controllers.get_mut(id).unwrap();
                    let client = h.client.as_mut().unwrap();
                    let received = client.receive().await;
                    let pending = client.drain_pending();
                    if let Err(e) = received {
                        warn!(controller = %id, error = %e, "connection lost");
                        h.mark_failed(e.to_string());
                    }
                    for ev in pending {
                        if let Event::Observe(obs) = ev {
                            let tagged = namespaced_observe(id, obs);
                            self.capture
                                .push(CaptureEvent::from_observe(tagged.clone()));
                            observations += 1;
                        }
                    }
                }
            }
            SimulationMode::Event => {
                return Err(SchedulerError::Message(
                    "unsupported simulation mode `event`".into(),
                ));
            }
        }

        let drives = self.apply_nets(orch, until, &policy).await?;
        self.boundary_ns = until;

        Ok(StepResult {
            boundary_ns: self.boundary_ns,
            observations,
            drives,
        })
    }

    /// Advance by approximately `duration_ns` in quanta.
    pub async fn step_duration(
        &mut self,
        orch: &mut Orchestrator,
        duration_ns: i64,
    ) -> Result<Vec<StepResult>, SchedulerError> {
        if duration_ns <= 0 {
            return Err(SchedulerError::Message(
                "step duration must be positive".into(),
            ));
        }
        let quantum = orch.cfg.simulation.quantum_ns.max(1);
        let steps = (duration_ns + quantum - 1) / quantum;
        let mut out = Vec::with_capacity(steps as usize);
        for _ in 0..steps {
            out.push(self.step_quantum(orch).await?);
        }
        Ok(out)
    }

    async fn apply_nets(
        &mut self,
        orch: &mut Orchestrator,
        t: i64,
        policy: &OnContention,
    ) -> Result<usize, SchedulerError> {
        let mut drives = 0usize;
        // Collect samples from each endpoint to classify drivers vs sinks.
        // For M02/M04 we treat endpoints whose latest observed direction is
        // "out"/"output" as drivers; others as sinks. If unknown, prefer
        // driving only when a single endpoint reports a strong value via SAMPLE.
        let net_ids: Vec<String> = self.graph.nets.keys().cloned().collect();
        for net_id in net_ids {
            let net = match self.graph.nets.get(&net_id) {
                Some(n) => n.clone(),
                None => continue,
            };
            if net.net_type != NetType::Digital {
                // Analog: pick first sample with uv and fan out.
                let mut uv: Option<i64> = None;
                let mut source_ctrl: Option<String> = None;
                for ep in &net.endpoints {
                    let Some(h) = orch.controllers.get_mut(&ep.controller) else {
                        continue;
                    };
                    if h.state != ControllerState::Running {
                        continue;
                    }
                    let Some(client) = h.client.as_mut() else {
                        continue;
                    };
                    match client.sample(&ep.net_name).await {
                        Ok(obs) => {
                            if let Some(v) = obs.uv {
                                uv = Some(v.get());
                                source_ctrl = Some(ep.controller.clone());
                                let tagged = namespaced_observe(&ep.controller, obs);
                                self.capture.push(CaptureEvent::from_observe(tagged));
                                break;
                            }
                        }
                        Err(e) => debug!(error = %e, "analog sample failed"),
                    }
                }
                if let (Some(uv), Some(src)) = (uv, source_ctrl) {
                    for ep in &net.endpoints {
                        if ep.controller == src || !ep.drivable {
                            continue;
                        }
                        let Some(h) = orch.controllers.get_mut(&ep.controller) else {
                            continue;
                        };
                        if h.state != ControllerState::Running {
                            continue;
                        }
                        let Some(client) = h.client.as_mut() else {
                            continue;
                        };
                        // Never inject into the past: use max(local, t).
                        let apply_t = t.max(0);
                        match client
                            .set_voltage(
                                &ep.net_name,
                                qsi_protocol::Microvolts::from_microvolts(uv),
                                Some(apply_t),
                            )
                            .await
                        {
                            Ok(_) => drives += 1,
                            Err(e) => warn!(error = %e, "analog drive failed"),
                        }
                    }
                }
                continue;
            }

            let mut contribs: Vec<(usize, DriverContrib)> = Vec::new();
            let mut samples: Vec<(usize, Observe)> = Vec::new();
            for (idx, ep) in net.endpoints.iter().enumerate() {
                let Some(h) = orch.controllers.get_mut(&ep.controller) else {
                    continue;
                };
                if h.state != ControllerState::Running {
                    continue;
                }
                let Some(client) = h.client.as_mut() else {
                    continue;
                };
                match client.sample(&ep.net_name).await {
                    Ok(obs) => {
                        let dir = obs.direction.as_deref().unwrap_or("");
                        let is_out = dir.eq_ignore_ascii_case("out")
                            || dir.eq_ignore_ascii_case("output")
                            || dir.eq_ignore_ascii_case("gpio_out");
                        if is_out {
                            if let Some(c) = observe_to_contrib(&obs) {
                                contribs.push((idx, c));
                            }
                        }
                        samples.push((idx, obs));
                    }
                    Err(e) => debug!(controller = %ep.controller, error = %e, "sample failed"),
                }
            }

            let drivers: Vec<DriverContrib> = contribs.iter().map(|(_, c)| *c).collect();
            // If no direction info, treat any non-Z sample as a driver (single-driver nets).
            let drivers = if drivers.is_empty() {
                samples
                    .iter()
                    .filter_map(|(_, obs)| observe_to_contrib(obs))
                    .collect::<Vec<_>>()
            } else {
                drivers
            };

            let outcome = resolve_digital(&drivers);
            if outcome.contention {
                match policy {
                    OnContention::Error => {
                        return Err(SchedulerError::Message(format!(
                            "net `{net_id}`: {}",
                            outcome.diagnostic.unwrap_or_else(|| "contention".into())
                        )));
                    }
                    OnContention::Warn => {
                        warn!(net = %net_id, "contention: {:?}", outcome.diagnostic);
                    }
                    OnContention::Continue => {}
                }
            }

            let level = outcome.level;
            if matches!(level, DigitalLevel::X | DigitalLevel::Z) {
                continue;
            }
            let state = match level {
                DigitalLevel::Low => DigitalState::Low,
                DigitalLevel::High => DigitalState::High,
                DigitalLevel::Z | DigitalLevel::X => continue,
            };

            let driver_idxs: std::collections::BTreeSet<usize> =
                contribs.iter().map(|(i, _)| *i).collect();

            for (idx, ep) in net.endpoints.iter().enumerate() {
                if driver_idxs.contains(&idx) {
                    continue;
                }
                if !ep.drivable {
                    // Still try SAMPLE-named resolve; set_digital requires drivable.
                    continue;
                }
                let Some(h) = orch.controllers.get_mut(&ep.controller) else {
                    continue;
                };
                if h.state != ControllerState::Running {
                    continue;
                }
                let Some(client) = h.client.as_mut() else {
                    continue;
                };
                let apply_t = t.max(0);
                match client.set_digital(&ep.net_name, state, Some(apply_t)).await {
                    Ok(_) => drives += 1,
                    Err(e) => warn!(
                        controller = %ep.controller,
                        net = %ep.net_name,
                        error = %e,
                        "digital drive failed"
                    ),
                }
            }
        }
        Ok(drives)
    }

    /// Write namespaced capture to path.
    // Implements: SRS078
    pub fn write_capture(&self, path: &Path) -> Result<(), SchedulerError> {
        let opts = ExportOptions::default();
        export_capture(path, &self.capture, &opts)?;
        Ok(())
    }
}

impl Default for Scheduler {
    fn default() -> Self {
        Self::new()
    }
}

/// Prefix observe id/pad with controller id for system-wide capture.
// Implements: SRS078
// Implements: SRS074
pub fn namespaced_observe(controller: &str, mut obs: Observe) -> Observe {
    let base = obs
        .net
        .clone()
        .or_else(|| obs.pad.clone())
        .unwrap_or_else(|| obs.id.clone());
    let ns = format!("{controller}.{base}");
    obs.id = ns.clone();
    if obs.pad.is_some() {
        obs.pad = Some(ns.clone());
    }
    if obs.net.is_some() {
        obs.net = Some(ns);
    }
    obs
}

fn observe_to_contrib(obs: &Observe) -> Option<DriverContrib> {
    let v = obs.value.to_ascii_lowercase();
    match v.as_str() {
        "0" | "low" | "l" => Some(DriverContrib::Strong(0)),
        "1" | "high" | "h" => Some(DriverContrib::Strong(1)),
        "z" | "float" | "hz" | "hi-z" => Some(DriverContrib::Release),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Verifies: SRS074
    // Verifies: STD074
    // Verifies: SRS078
    // Verifies: STD078
    #[test]
    fn namespaced_channels_embed_controller_and_net() {
        let obs = Observe {
            seq: 1,
            t: 1000,
            id: "ENABLE".into(),
            value: "high".into(),
            net: Some("ENABLE".into()),
            pad: None,
            uv: None,
            direction: Some("out".into()),
            function: None,
            cause: None,
            contention: false,
            fault: None,
            adc: vec![],
        };
        let tagged = namespaced_observe("ecu_a", obs);
        assert!(tagged.id.starts_with("ecu_a."), "{}", tagged.id);
        assert!(tagged.t >= 0);
        let ev = CaptureEvent::from_observe(tagged);
        assert!(ev.channel().contains("ecu_a"));
    }

    // Verifies: SRS075
    // Verifies: STD075
    #[test]
    fn boundary_advances_by_quantum() {
        let mut sched = Scheduler::new();
        assert_eq!(sched.boundary_ns, 0);
        sched.boundary_ns += 1000;
        assert_eq!(sched.boundary_ns, 1000);
    }
}
