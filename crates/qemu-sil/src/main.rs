// SPDX-License-Identifier: GPL-2.0-or-later
//! qemu-sil: laboratory CLI for the e200 SIL harness.
//!
//! e200 fork only (github.com/dapperfu/qemu, branch e200-vle-mpc5744p).
//! Not an upstream QEMU file. Speaks protocol version 2 on the harness
//! chardev; QMP is only for machine lifecycle.

mod capture;
mod cli;
mod decode;
mod fault;
mod generate;
mod timing;

use anyhow::{bail, Context, Result};
use clap::Parser;
use cli::{Cli, Command};
use qsi_capture::CaptureEvent;
use qsi_client::{Client, DigitalState, Event, Hello, Microvolts, Qmp};
use qsi_test::{load_scenario, run_scenario, write_junit, Outcome};
use std::path::{Path, PathBuf};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    let code = match run().await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            1
        }
    };
    std::process::exit(code);
}

async fn run() -> Result<i32> {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();

    match cli.cmd {
        Command::Pin(cmd) => pin_cmd(&cli.socket, cmd).await?,
        Command::Analog(cmd) => analog_cmd(&cli.socket, cmd).await?,
        Command::Fault(cmd) => fault::run(&cli.socket, cmd).await?,
        Command::Capture(cmd) => capture::run(&cli.socket, cmd).await?,
        Command::Generate(cmd) => generate::run(&cli.socket, cmd).await?,
        Command::Convert(cmd) => convert_cmd(cmd)?,
        Command::Decode(cmd) => decode::decode_cmd(cmd)?,
        Command::Measure(cmd) => decode::measure_cmd(cmd)?,
        Command::Trigger(cmd) => decode::trigger_cmd(cmd)?,
        Command::Test(cmd) => return test_cmd(&cli.socket, cmd).await,
        Command::Qmp(cmd) => qmp_cmd(cli.qmp.as_deref(), cmd).await?,
        Command::Can(cmd) => can_cmd(&cli.socket, cmd).await?,
        Command::Info => {
            let c = connect_hello(&cli.socket, Hello::default()).await?;
            print_info(c.ready().unwrap());
        }
    }
    Ok(0)
}

async fn connect_hello(socket: &Path, hello: Hello) -> Result<Client> {
    let mut client = Client::connect(socket)
        .await
        .with_context(|| format!("connect {}", socket.display()))?;
    client.hello(hello).await?;
    Ok(client)
}

fn print_info(ready: &qsi_client::Ready) {
    println!(
        "{} Rev. {} ({}), {}, codec {}, map hash {}",
        ready.board, ready.rev, ready.source, ready.soc, ready.codec, ready.map_hash
    );
    println!(
        "session {}  mode {}  io {} mV  max_deferred {}",
        ready.session, ready.mode, ready.io_mv, ready.max_deferred
    );
    if let Some(d) = &ready.on_disconnect {
        println!("on_disconnect {d}");
    }
    for f in &ready.features {
        println!("feature {f}");
    }
}

async fn pin_cmd(socket: &Path, cmd: cli::PinCmd) -> Result<()> {
    let mut client = connect_hello(socket, Hello::default()).await?;
    match cmd {
        cli::PinCmd::List => {
            for line in client.inventory().unwrap().list_lines() {
                println!("{line}");
            }
        }
        cli::PinCmd::Get { pin } => {
            let obs = client.sample(&pin).await?;
            println!("{}", serde_json::to_string_pretty(&obs_json(&obs))?);
        }
        cli::PinCmd::Set { pin, state } => {
            let state = DigitalState::parse(&state).map_err(anyhow::Error::msg)?;
            let ack = client.set_digital(&pin, state, None).await?;
            if ack.bool("contention").unwrap_or(false) {
                eprintln!("warning: contention on {pin}");
            }
        }
        cli::PinCmd::Release { pin } => {
            client.release(&pin, None).await?;
        }
        cli::PinCmd::SetMany { assignments } => {
            let mut pairs = Vec::new();
            for a in assignments {
                let (name, val) = a
                    .split_once('=')
                    .ok_or_else(|| anyhow::anyhow!("expected PIN=state, got {a}"))?;
                pairs.push((
                    name.to_string(),
                    DigitalState::parse(val).map_err(anyhow::Error::msg)?,
                ));
            }
            client.set_many(&pairs, None).await?;
        }
        cli::PinCmd::Watch { pins, seconds } => {
            let filter: Vec<String> = pins;
            let end = tokio::time::Instant::now() + std::time::Duration::from_secs_f64(seconds);
            while tokio::time::Instant::now() < end {
                match tokio::time::timeout(
                    std::time::Duration::from_millis(200),
                    client.next_event(),
                )
                .await
                {
                    Ok(Ok(Event::Observe(o))) => {
                        if filter.is_empty()
                            || filter.iter().any(|p| {
                                o.pin_name() == p
                                    || o.id == *p
                                    || o.pad.as_deref() == Some(p)
                                    || o.net.as_deref() == Some(p)
                            })
                        {
                            println!("t={} seq={} {} {}", o.t, o.seq, o.pin_name(), o.value);
                        }
                    }
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => return Err(e.into()),
                    Err(_) => {}
                }
            }
        }
    }
    Ok(())
}

async fn analog_cmd(socket: &Path, cmd: cli::AnalogCmd) -> Result<()> {
    let mut client = connect_hello(socket, Hello::default()).await?;
    match cmd {
        cli::AnalogCmd::Set { pin, voltage } => {
            let uv = Microvolts::parse(&voltage).map_err(anyhow::Error::msg)?;
            client.set_voltage(&pin, uv, None).await?;
        }
        cli::AnalogCmd::Get { pin } => {
            let obs = client.sample(&pin).await?;
            println!("{}", serde_json::to_string_pretty(&obs_json(&obs))?);
        }
    }
    Ok(())
}

fn convert_cmd(cmd: cli::ConvertCmd) -> Result<()> {
    let text = std::fs::read_to_string(&cmd.input)?;
    let mut events = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if i == 0 && line.contains("\"qsi\"") {
            continue;
        }
        let v: serde_json::Value = serde_json::from_str(line)?;
        if let Some(obs) = qsi_protocol::Observe::from_value(
            &v,
            v.get("seq").and_then(|x| x.as_i64()).unwrap_or(0),
            v.get("t")
                .or_else(|| v.get("simulation_time_ns"))
                .and_then(|x| x.as_i64())
                .unwrap_or(0),
        ) {
            events.push(CaptureEvent::from_observe(obs));
        }
    }
    capture::write_capture(&cmd.output, &events, cmd.sample_rate.as_deref(), None)?;
    Ok(())
}

async fn test_cmd(socket: &Path, cmd: cli::TestCmd) -> Result<i32> {
    match cmd {
        cli::TestCmd::Run {
            path,
            junit,
            out_dir,
        } => {
            let paths = collect_scenarios(&path)?;
            let mut reports = Vec::new();
            let mut status = 0;
            for p in paths {
                let sc = load_scenario(&p)?;
                let mut client = Client::connect(socket).await?;
                let report = run_scenario(&mut client, &sc, out_dir.as_deref()).await?;
                match report.outcome {
                    Outcome::Pass => println!("PASS {}", report.name),
                    Outcome::Fail => {
                        println!("FAIL {}", report.name);
                        for a in &report.assertions {
                            if a.outcome != Outcome::Pass {
                                println!("  {} {}: {}", a.kind, a.pin, a.detail);
                            }
                        }
                        status = 1;
                    }
                    Outcome::Inconclusive => {
                        println!("INCONCLUSIVE {}", report.name);
                        status = 1;
                    }
                }
                reports.push(report);
            }
            if let Some(j) = junit {
                write_junit(j, &reports)?;
            }
            Ok(status)
        }
    }
}

fn collect_scenarios(path: &Path) -> Result<Vec<PathBuf>> {
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }
    let mut out = Vec::new();
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) == Some("yaml")
            || p.extension().and_then(|e| e.to_str()) == Some("yml")
        {
            out.push(p);
        }
    }
    out.sort();
    if out.is_empty() {
        bail!("no YAML scenarios in {}", path.display());
    }
    Ok(out)
}

async fn qmp_cmd(qmp: Option<&Path>, cmd: cli::QmpCmd) -> Result<()> {
    let path = qmp.ok_or_else(|| anyhow::anyhow!("--qmp PATH is required for qmp commands"))?;
    let mut q = Qmp::connect(path).await?;
    match cmd {
        cli::QmpCmd::Status => println!("{}", q.query_status().await?),
        cli::QmpCmd::Reset => q.system_reset().await?,
        cli::QmpCmd::Cont => q.cont().await?,
        cli::QmpCmd::Quit => q.quit().await?,
    }
    Ok(())
}

fn obs_json(o: &qsi_protocol::Observe) -> serde_json::Value {
    serde_json::json!({
        "t": o.t,
        "seq": o.seq,
        "id": o.id,
        "value": o.value,
        "net": o.net,
        "pad": o.pad,
        "uv": o.uv.map(|v| v.get()),
        "direction": o.direction,
        "function": o.function,
        "cause": o.cause,
        "contention": o.contention,
        "fault": o.fault,
        "adc": o.adc.iter().map(|a| serde_json::json!({
            "input": a.input,
            "code": a.code,
            "bits": a.bits,
            "vref_uv": a.vref_uv,
            "undefined": a.undefined,
        })).collect::<Vec<_>>(),
    })
}

/// 500k, 125000, 1M: bits per second.
fn parse_bitrate(text: &str) -> Result<u32> {
    let text = text.trim();
    let (digits, scale) = match text.chars().last() {
        Some('k' | 'K') => (&text[..text.len() - 1], 1e3),
        Some('M') => (&text[..text.len() - 1], 1e6),
        _ => (text, 1.0),
    };
    let rate = digits
        .parse::<f64>()
        .with_context(|| format!("bit rate {text:?}"))?
        * scale;
    if !(1.0..=1e6).contains(&rate) || rate.fract() != 0.0 {
        bail!("bit rate is a whole number of bit/s up to 1M, not {text}");
    }
    Ok(rate as u32)
}

async fn can_cmd(socket: &Path, cmd: cli::CanCmd) -> Result<()> {
    match cmd {
        cli::CanCmd::Encode { frame, bitrate } => {
            let frame = qsi_can::CanFrame::parse(&frame)?;
            let timing =
                qsi_can::Timing::new(parse_bitrate(&bitrate)?, 750).map_err(anyhow::Error::msg)?;
            let wire = qsi_can::bits::wire_bits(&frame);
            let stuffed = qsi_can::bits::stuffed_bits(&frame).len();
            let plain = qsi_can::bits::unstuffed_bits(&frame).len();
            let levels: String = wire.iter().map(|b| if *b { '1' } else { '0' }).collect();
            println!("frame       {frame}");
            println!(
                "bits        {} ({} stuff, {} after the CRC)",
                wire.len(),
                stuffed - plain,
                wire.len() - stuffed
            );
            println!("bit time    {} ns", timing.bit_ns);
            println!("duration    {} ns", wire.len() as i64 * timing.bit_ns);
            println!("levels      {levels}");
        }
        cli::CanCmd::Bridge(cmd) => can_bridge_cmd(socket, cmd).await?,
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
async fn can_bridge_cmd(_socket: &Path, _cmd: cli::CanBridgeCmd) -> Result<()> {
    bail!("can bridge binds SocketCAN, which only Linux has")
}

#[cfg(target_os = "linux")]
async fn can_bridge_cmd(socket: &Path, cmd: cli::CanBridgeCmd) -> Result<()> {
    let timing = qsi_can::Timing::new(
        parse_bitrate(&cmd.bitrate)?,
        (cmd.sample_point * 10.0).round() as u32,
    )
    .map_err(anyhow::Error::msg)?;
    let duration = |text: &Option<String>| {
        text.as_deref()
            .map(qsi_protocol::parse_duration_ns)
            .transpose()
            .map_err(anyhow::Error::msg)
    };
    let quantum = duration(&cmd.quantum)?.unwrap_or(timing.bit_ns / 8);
    if quantum < 1 {
        bail!("the lockstep quantum is at least 1 ns");
    }
    let loop_delay_ns = duration(&cmd.loop_delay)?.unwrap_or(2 * quantum);
    let mut node = qsi_can::NodeConfig::new(timing);
    node.listen_only = cmd.listen_only;
    node.ack = !cmd.no_ack && !cmd.listen_only;
    node.require_ack = !cmd.no_ack_required;
    node.error_flags = !cmd.no_error_flags;
    let cfg = qsi_can::BridgeConfig {
        tx_pin: cmd.tx,
        rx_pin: cmd.rx,
        node,
        echo: !cmd.no_echo,
        loop_delay_ns,
        duration_ns: duration(&cmd.duration)?,
    };

    let mut port = qsi_can::SocketCanPort::open(&cmd.interface)
        .with_context(|| format!("bind SocketCAN interface {}", cmd.interface))?;
    let mut client = connect_hello(socket, Hello::lockstep(quantum)).await?;
    let stats = qsi_can::run_bridge(&mut client, &mut port, &cfg).await?;
    println!("interface         {}", cmd.interface);
    println!("virtual time      {} ns", stats.virtual_ns);
    println!("to controller     {} frames", stats.to_target);
    println!("to host           {} frames", stats.to_host);
    println!("bus errors        {}", stats.bus_errors);
    println!("arbitration lost  {}", stats.arbitration_lost);
    println!("dropped           {}", stats.dropped);
    println!("host send errors  {}", stats.host_send_errors);
    println!("late edges        {}", stats.late_edges);
    println!("unreadable TX     {}", stats.unreadable_tx);
    Ok(())
}
