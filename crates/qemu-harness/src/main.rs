// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

//! CLI for the multi-instance SIL wiring harness.

mod cli;

use anyhow::{bail, Context, Result};
use clap::Parser;
use cli::{Cli, Command, NetCmd};
use qsi_harness::{load_harness, validate_harness, HarnessConfig};
use qsi_orchestrator::Orchestrator;
use qsi_protocol::parse_duration_ns;
use qsi_scheduler::Scheduler;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive("info".parse()?))
        .init();
    let cli = Cli::parse();
    match cli.cmd {
        Command::Validate { config } => cmd_validate(&config),
        Command::Up { config } => cmd_up(&config).await,
        Command::Down { config } => cmd_down(&config).await,
        Command::Ps { config } => cmd_ps(&config).await,
        Command::Reset { config, all, id } => cmd_reset(&config, all, id).await,
        Command::Net { config, cmd } => cmd_net(&config, cmd).await,
        Command::Pause { config } => {
            let _ = config;
            bail!("pause requires a live harness session (control via the up process)");
        }
        Command::Resume { config } => {
            let _ = config;
            bail!("resume requires a live harness session (control via the up process)");
        }
        Command::Step { config, duration } => cmd_step(&config, &duration).await,
        Command::Capture { config, output } => cmd_capture(&config, output).await,
    }
}

fn cmd_validate(path: &PathBuf) -> Result<()> {
    // Implements: SRS079
    let cfg = load_config(path)?;
    validate_harness(&cfg)?;
    println!("ok: {}", cfg.name);
    Ok(())
}

async fn cmd_up(path: &PathBuf) -> Result<()> {
    // Implements: SRS066
    let cfg = load_config(path)?;
    let mut orch = Orchestrator::new(cfg);
    orch.up().await?;
    let mut sched = Scheduler::new();
    if let Err(e) = sched.bind_graph(&orch) {
        eprintln!("warning: net resolve deferred: {e}");
    }
    save_runtime(&orch)?;
    for s in orch.ps() {
        println!(
            "{}\t{:?}\tpid={}\towned={}\t{}",
            s.id,
            s.state,
            s.pid.map(|p| p.to_string()).unwrap_or_else(|| "-".into()),
            s.owned,
            s.detail.unwrap_or_default()
        );
    }
    println!("harness up; Ctrl-C to stop");
    let orch = Arc::new(Mutex::new(orch));
    let sched = Arc::new(Mutex::new(sched));
    let orch_bg = orch.clone();
    let sched_bg = sched.clone();
    let run = tokio::spawn(async move {
        loop {
            let free = {
                let mut o = orch_bg.lock().await;
                let mut s = sched_bg.lock().await;
                if s.paused {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    continue;
                }
                if let Err(e) = s.step_quantum(&mut o).await {
                    eprintln!("step: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
                o.cfg.simulation.mode == qsi_harness::SimulationMode::Free
            };
            if free {
                // The machines run by themselves; only their events wait.
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            } else {
                tokio::task::yield_now().await;
            }
        }
    });
    tokio::signal::ctrl_c().await?;
    run.abort();
    let mut o = orch.lock().await;
    let out = o
        .cfg
        .capture
        .as_ref()
        .and_then(|c| c.output.clone())
        .unwrap_or_else(|| PathBuf::from("system.vcd"));
    if let Err(e) = sched.lock().await.write_capture(&out) {
        eprintln!("capture {}: {e}", out.display());
    }
    o.down().await?;
    println!("harness down");
    Ok(())
}

async fn cmd_down(path: &PathBuf) -> Result<()> {
    let cfg = load_config(path)?;
    let mut orch = Orchestrator::new(cfg);
    orch.down().await?;
    println!("down");
    Ok(())
}

async fn cmd_ps(path: &PathBuf) -> Result<()> {
    let cfg = load_config(path)?;
    for (id, c) in &cfg.controllers {
        let mode = if c.socket.is_some() {
            "attach"
        } else {
            "owned"
        };
        println!("{id}\tconfigured\tmode={mode}\tmachine={}", c.machine);
    }
    Ok(())
}

async fn cmd_reset(path: &PathBuf, all: bool, id: Option<String>) -> Result<()> {
    // Implements: SRS077
    let _cfg = load_config(path)?;
    if all {
        bail!("reset --all requires a live harness session (run under `up`)");
    }
    let id = id.context("pass a controller id or --all")?;
    bail!("reset {id} requires a live harness session (run under `up`)");
}

async fn cmd_net(path: &PathBuf, cmd: NetCmd) -> Result<()> {
    let cfg = load_config(path)?;
    match cmd {
        NetCmd::List => {
            for (id, net) in &cfg.nets {
                println!(
                    "{id}\t{:?}\tendpoints={}",
                    net.net_type,
                    net.endpoints.len()
                );
            }
        }
        NetCmd::Inspect { name } => {
            let net = cfg
                .nets
                .get(&name)
                .with_context(|| format!("unknown net `{name}`"))?;
            println!("net: {name}");
            println!("type: {:?}", net.net_type);
            for ep in &net.endpoints {
                println!("  {ep}");
            }
        }
        NetCmd::Watch { name } => {
            let _ = cfg
                .nets
                .get(&name)
                .with_context(|| format!("unknown net `{name}`"))?;
            bail!("net watch requires a live harness session (run under `up`)");
        }
    }
    Ok(())
}

async fn cmd_step(path: &PathBuf, duration: &str) -> Result<()> {
    let _cfg = load_config(path)?;
    let _ns = parse_duration_ns(duration).map_err(|e| anyhow::anyhow!("{e}"))?;
    bail!("step requires a live harness session (the `up` process advances time)");
}

async fn cmd_capture(path: &PathBuf, output: Option<PathBuf>) -> Result<()> {
    let cfg = load_config(path)?;
    let out = output
        .or_else(|| cfg.capture.as_ref().and_then(|c| c.output.clone()))
        .unwrap_or_else(|| PathBuf::from("system.vcd"));
    bail!(
        "capture to {} requires a live harness session; capture is written on `up` shutdown",
        out.display()
    );
}

fn load_config(path: &PathBuf) -> Result<HarnessConfig> {
    load_harness(path).map_err(|e| anyhow::anyhow!("{e}"))
}

fn save_runtime(orch: &Orchestrator) -> Result<()> {
    std::fs::create_dir_all(&orch.paths.root)?;
    std::fs::write(orch.paths.root.join("running"), orch.cfg.name.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use qsi_harness::load_harness;
    use std::io::Write;

    // Verifies: SRS079
    // Verifies: STD079
    #[test]
    fn validate_rejects_event_without_qemu() {
        let dir = std::env::temp_dir().join(format!("qemu-harness-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("bad.yaml");
        let mut f = std::fs::File::create(&path).unwrap();
        write!(
            f,
            r#"
version: 1
name: demo
simulation:
  mode: event
controllers:
  ecu_a:
    machine: devkit-mpc5744p
    firmware: a.elf
"#
        )
        .unwrap();
        let err = load_harness(&path).unwrap_err().to_string();
        assert!(err.contains("event"), "{err}");
    }
}
