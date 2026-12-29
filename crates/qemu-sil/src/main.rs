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
mod i2c;
mod replay;
mod serve;
mod spi;
mod test_cmd;
mod timing;
mod uart;

use anyhow::{bail, Context, Result};
use clap::Parser;
use cli::{Cli, Command, WireCmd};
use qsi_backend_sil::{SilBackend, SilConfig};
use qsi_client::{Address, Client, DigitalState, Event, Hello, Microvolts, Qmp};
use qsi_hal::{AnalogIo, DigitalDrive, DigitalIo, DigitalLevel, LabBackend, SignalName, When};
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

/// The `--map-hash` value, set once in `run` before any connection.
static MAP_HASH: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
static JSON_OUT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

pub(crate) fn json_out() -> bool {
    JSON_OUT.get().copied().unwrap_or(false)
}

/// Netlist hash every HELLO of this process carries, if the user gave one.
pub(crate) fn map_hash() -> Option<String> {
    MAP_HASH.get().cloned().flatten()
}

/// Connect to the harness socket with the expected netlist hash set.
// Implements: SRS027
pub(crate) async fn connect_client(socket: &Address) -> Result<Client> {
    let mut client = Client::connect(socket)
        .await
        .with_context(|| format!("connect {}", socket))?;
    client.set_map_hash(map_hash());
    Ok(client)
}

/// A backend configuration whose HELLO carries the expected netlist hash.
pub(crate) fn sil_config(mut config: SilConfig) -> SilConfig {
    if config.hello.map_hash.is_none() {
        config.hello.map_hash = map_hash();
    }
    config
}

async fn run() -> Result<i32> {
    let cli = Cli::parse();
    let _ = MAP_HASH.set(cli.map_hash.clone());
    let _ = JSON_OUT.set(cli.json);
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();

    match cli.cmd {
        Command::Pin(cmd) => pin_cmd(&cli.socket, cli.via.as_ref(), cmd).await?,
        Command::Analog(cmd) => analog_cmd(&cli.socket, cli.via.as_ref(), cmd).await?,
        Command::Fault(cmd) => fault::run(&cli.socket, cmd).await?,
        Command::Capture(cmd) => capture::run(&cli.socket, cmd).await?,
        Command::Generate(cmd) => generate::run(&cli.socket, cmd).await?,
        Command::Convert(cmd) => convert_cmd(cmd)?,
        Command::Decode(cmd) => decode::decode_cmd(cmd)?,
        Command::Measure(cmd) => decode::measure_cmd(cmd)?,
        Command::Trigger(cmd) => decode::trigger_cmd(cmd)?,
        Command::Test(cmd) => return test_cmd::test_cmd(&cli.socket, cmd).await,
        Command::Replay(cmd) => replay::replay_cmd(&cli.socket, cmd).await?,
        Command::Qmp(cmd) => qmp_cmd(cli.qmp.as_ref(), cmd).await?,
        Command::Can(cmd) => can_cmd(&cli.socket, cmd).await?,
        Command::I2c(cmd) => i2c::run(&cli.socket, cmd).await?,
        Command::Spi(cmd) => spi::run(&cli.socket, cmd).await?,
        Command::Serve(cmd) => serve::run(&cli.socket, cmd).await?,
        Command::Wire(cmd) => wire_cmd(&cli.socket, cmd).await?,
        Command::Uart(cmd) => uart::run(&cli.socket, cmd).await?,
        Command::Time => time_cmd(&cli.socket).await?,
        Command::Run {
            duration,
            lockstep,
            quantum,
        } => run_cmd(&cli.socket, &duration, lockstep, quantum.as_deref()).await?,
        Command::Speed { spec } => speed_cmd(cli.qmp.as_ref(), &spec).await?,
        Command::Info => {
            let c = connect_hello(&cli.socket, Hello::default()).await?;
            print_info(c.ready().unwrap());
        }
    }
    Ok(0)
}

/// Install, list or remove a pad jumper on the bridge.
// Implements: SRS097
async fn wire_cmd(socket: &Address, cmd: WireCmd) -> Result<()> {
    let hello = Hello {
        on_disconnect: Some("hold".into()),
        ..Hello::default()
    };
    let mut client = connect_hello(socket, hello).await?;
    match cmd {
        WireCmd::Add { from, to, delay } => {
            let delay_ns = match delay {
                Some(text) => {
                    Some(qsi_protocol::parse_duration_ns(&text).map_err(|e| anyhow::anyhow!(e))?)
                }
                None => None,
            };
            client.wire_add(&from, &to, delay_ns).await?;
            println!("wire {from} -> {to}");
        }
        WireCmd::List => {
            let ack = client.wire_list().await?;
            if let Some(wires) = ack.raw.get("wires") {
                println!("{wires}");
            } else {
                println!("[]");
            }
        }
        WireCmd::Rm { from, to } => {
            client.wire_rm(&from, &to).await?;
            println!("removed wire {from} -> {to}");
        }
    }
    Ok(())
}

/// Print `simulation_time_ns` from a SAMPLE of the first READY net.
// Implements: SRS101
async fn time_cmd(socket: &Address) -> Result<()> {
    let mut client = connect_hello(socket, Hello::default()).await?;
    let probe = client
        .ready()
        .and_then(|r| r.nets.first().cloned())
        .map(|n| format!("net:{n}"))
        .unwrap_or_else(|| "net:PA3".into());
    let t = client.virtual_now(&probe).await?;
    if json_out() {
        println!("{}", serde_json::json!({ "simulation_time_ns": t }));
    } else {
        println!("simulation_time_ns {t}");
    }
    Ok(())
}

/// Advance virtual time by `duration`.
// Implements: SRS101
async fn run_cmd(
    socket: &Address,
    duration: &str,
    lockstep: bool,
    quantum: Option<&str>,
) -> Result<()> {
    let wall0 = std::time::Instant::now();
    let timing = cli::TimingArgs {
        lockstep,
        quantum: quantum.map(str::to_string),
        hold: false,
    };
    let mut client = timing::connect(socket, timing::hello(&timing, false)?).await?;
    let probe = client
        .ready()
        .and_then(|r| r.nets.first().cloned())
        .map(|n| format!("net:{n}"))
        .unwrap_or_else(|| "net:PA3".into());
    let start = client.virtual_now(&probe).await?;
    let dur = qsi_protocol::parse_duration_ns(duration).map_err(anyhow::Error::msg)?;
    client.wait_until(start + dur, &probe).await?;
    let end = client.virtual_now(&probe).await?;
    let wall = wall0.elapsed();
    println!(
        "wall_ns {} virtual_ns {}",
        wall.as_nanos(),
        end.saturating_sub(start)
    );
    Ok(())
}

/// Set machine pacing through QMP `qom-set` of the SIL bridge `speed`.
// Implements: SRS103
async fn speed_cmd(qmp: Option<&Address>, spec: &str) -> Result<()> {
    let path = qmp.ok_or_else(|| anyhow::anyhow!("speed needs --qmp"))?;
    let mut qmp = Qmp::connect(path).await?;
    qmp.execute(
        "qom-set",
        Some(serde_json::json!({
            "path": "/machine/sil-bridge",
            "property": "speed",
            "value": spec,
        })),
    )
    .await?;
    println!("speed {spec}");
    Ok(())
}

async fn connect_hello(socket: &Address, hello: Hello) -> Result<Client> {
    let mut client = connect_client(socket).await?;
    client.hello(hello).await?;
    Ok(client)
}

fn print_info(ready: &qsi_client::Ready) {
    if json_out() {
        println!(
            "{}",
            serde_json::json!({
                "board": ready.board,
                "rev": ready.rev,
                "source": ready.source,
                "soc": ready.soc,
                "codec": ready.codec,
                "map_hash": ready.map_hash,
                "session": ready.session,
                "mode": ready.mode,
                "io_mv": ready.io_mv,
                "max_deferred": ready.max_deferred,
                "on_disconnect": ready.on_disconnect,
                "features": ready.features,
            })
        );
        return;
    }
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

fn digital_drive(state: DigitalState) -> DigitalDrive {
    match state {
        DigitalState::Low => DigitalDrive::PushPull(DigitalLevel::Low),
        DigitalState::High => DigitalDrive::PushPull(DigitalLevel::High),
        DigitalState::Z => DigitalDrive::Release,
        DigitalState::OpenDrainLow => DigitalDrive::OpenDrainLow,
        DigitalState::OpenDrainRelease => DigitalDrive::Release,
    }
}

/// Pin list/get/set/release/set-many through the laboratory HAL.
// Implements: SRS002
// Implements: SRS003
// Implements: SRS006
async fn pin_cmd(socket: &Address, via: Option<&Address>, cmd: cli::PinCmd) -> Result<()> {
    if let Some(via) = via {
        return pin_via(via, cmd).await;
    }
    match cmd {
        cli::PinCmd::Watch { pins, seconds } => {
            // Host wall-clock UI watchdog only; not a timed stimulus (SRS032).
            let mut client = connect_hello(socket, Hello::default()).await?;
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
            return Ok(());
        }
        other => {
            let hold = matches!(
                &other,
                cli::PinCmd::Set { hold: true, .. } | cli::PinCmd::SetMany { hold: true, .. }
            );
            let mut config = sil_config(SilConfig::free(socket));
            if hold {
                config.hello.on_disconnect = Some("hold".into());
            }
            let mut lab = SilBackend::connect(config)
                .await
                .map_err(anyhow::Error::msg)?;
            match other {
                cli::PinCmd::List => {
                    if json_out() {
                        let mut lines = Vec::new();
                        for pad in lab.pads() {
                            lines.push(pad.to_string());
                        }
                        for line in lab.client().inventory().unwrap().list_lines() {
                            if !line.starts_with("pad:") {
                                lines.push(line);
                            }
                        }
                        println!("{}", serde_json::json!({ "pins": lines }));
                    } else {
                        for pad in lab.pads() {
                            println!("{pad}");
                        }
                        for line in lab.client().inventory().unwrap().list_lines() {
                            if !line.starts_with("pad:") {
                                println!("{line}");
                            }
                        }
                    }
                }
                cli::PinCmd::Get { pin } => {
                    let sig = lab
                        .resolve(&SignalName::parse(&pin).map_err(anyhow::Error::msg)?)
                        .map_err(anyhow::Error::msg)?;
                    let state = DigitalIo::sample(&mut lab, &sig)
                        .await
                        .map_err(anyhow::Error::msg)?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "t": state.t.as_ns(),
                            "id": state.endpoint,
                            "value": state.value.as_str(),
                            "net": state.net.as_ref().map(|n| n.as_str()),
                            "pad": state.pad.as_ref().map(|p| p.as_str()),
                            "uv": state.voltage.as_ref().map(|v| v.get()),
                            "direction": state.direction.as_ref().map(|d| format!("{d:?}")),
                            "function": state.function,
                            "cause": state.cause,
                            "contention": state.contention,
                            "fault": state.fault,
                        }))?
                    );
                }
                cli::PinCmd::Set { pin, state, .. } => {
                    let state = DigitalState::parse(&state).map_err(anyhow::Error::msg)?;
                    let sig = lab
                        .resolve(&SignalName::parse(&pin).map_err(anyhow::Error::msg)?)
                        .map_err(anyhow::Error::msg)?;
                    let owner = lab.owner("qemu-sil");
                    let claimed = lab.claim(&owner, &sig).map_err(anyhow::Error::msg)?;
                    lab.drive(&claimed, digital_drive(state), When::Now)
                        .await
                        .map_err(anyhow::Error::msg)?;
                }
                cli::PinCmd::Release { pin, all } => {
                    let names = if all {
                        lab.client()
                            .ready()
                            .map(|r| r.nets.iter().map(|n| format!("net:{n}")).collect())
                            .unwrap_or_else(Vec::new)
                    } else if let Some(pin) = pin {
                        vec![pin]
                    } else {
                        bail!("pin release needs a pin or --all");
                    };
                    let owner = lab.owner("qemu-sil");
                    for name in names {
                        let sig = lab
                            .resolve(&SignalName::parse(&name).map_err(anyhow::Error::msg)?)
                            .map_err(anyhow::Error::msg)?;
                        let claimed = lab.claim(&owner, &sig).map_err(anyhow::Error::msg)?;
                        lab.release(&claimed, When::Now)
                            .await
                            .map_err(anyhow::Error::msg)?;
                    }
                }
                cli::PinCmd::SetMany { assignments, .. } => {
                    let owner = lab.owner("qemu-sil");
                    for a in assignments {
                        let (name, val) = a
                            .split_once('=')
                            .ok_or_else(|| anyhow::anyhow!("expected PIN=state, got {a}"))?;
                        let state = DigitalState::parse(val).map_err(anyhow::Error::msg)?;
                        let sig = lab
                            .resolve(&SignalName::parse(name).map_err(anyhow::Error::msg)?)
                            .map_err(anyhow::Error::msg)?;
                        let claimed = lab.claim(&owner, &sig).map_err(anyhow::Error::msg)?;
                        lab.drive(&claimed, digital_drive(state), When::Now)
                            .await
                            .map_err(anyhow::Error::msg)?;
                    }
                }
                cli::PinCmd::Watch { .. } => unreachable!(),
            }
        }
    }
    Ok(())
}

async fn pin_via(via: &Address, cmd: cli::PinCmd) -> Result<()> {
    match cmd {
        cli::PinCmd::Get { pin } => {
            let reply = serve::call(via, serde_json::json!({"op": "get", "pin": pin})).await?;
            println!("{}", serde_json::to_string_pretty(&reply)?);
        }
        cli::PinCmd::Set { pin, state, .. } => {
            serve::call(
                via,
                serde_json::json!({"op": "drive", "pin": pin, "value": state}),
            )
            .await?;
        }
        cli::PinCmd::Release { pin, all } => {
            if all {
                serve::call(via, serde_json::json!({"op": "release", "all": true})).await?;
            } else if let Some(pin) = pin {
                serve::call(via, serde_json::json!({"op": "release", "pin": pin})).await?;
            } else {
                bail!("pin release needs a pin or --all");
            }
        }
        cli::PinCmd::SetMany { assignments, .. } => {
            for a in assignments {
                let (name, val) = a
                    .split_once('=')
                    .ok_or_else(|| anyhow::anyhow!("expected PIN=state, got {a}"))?;
                serve::call(
                    via,
                    serde_json::json!({"op": "drive", "pin": name, "value": val}),
                )
                .await?;
            }
        }
        other => bail!("--via supports pin get, set, set-many and release, not {other:?}"),
    }
    Ok(())
}

/// Analog set/get through the laboratory HAL.
// Implements: SRS038
async fn analog_cmd(socket: &Address, via: Option<&Address>, cmd: cli::AnalogCmd) -> Result<()> {
    if let Some(via) = via {
        match cmd {
            cli::AnalogCmd::Get { pin } => {
                let reply = serve::call(via, serde_json::json!({"op": "get", "pin": pin})).await?;
                println!("{}", serde_json::to_string_pretty(&reply)?);
            }
            cli::AnalogCmd::Set { pin, voltage, .. } => {
                let uv = Microvolts::parse(&voltage).map_err(anyhow::Error::msg)?;
                serve::call(
                    via,
                    serde_json::json!({"op": "drive", "pin": pin, "uv": uv.get()}),
                )
                .await?;
            }
        }
        return Ok(());
    }
    let hold = matches!(&cmd, cli::AnalogCmd::Set { hold: true, .. });
    let mut config = sil_config(SilConfig::free(socket));
    if hold {
        config.hello.on_disconnect = Some("hold".into());
    }
    let mut lab = SilBackend::connect(config)
        .await
        .map_err(anyhow::Error::msg)?;
    match cmd {
        cli::AnalogCmd::Set { pin, voltage, .. } => {
            let uv = Microvolts::parse(&voltage).map_err(anyhow::Error::msg)?;
            let sig = lab
                .resolve(&SignalName::parse(&pin).map_err(anyhow::Error::msg)?)
                .map_err(anyhow::Error::msg)?;
            let owner = lab.owner("qemu-sil");
            let claimed = lab.claim(&owner, &sig).map_err(anyhow::Error::msg)?;
            lab.drive_voltage(&claimed, uv, When::Now)
                .await
                .map_err(anyhow::Error::msg)?;
        }
        cli::AnalogCmd::Get { pin } => {
            let sig = lab
                .resolve(&SignalName::parse(&pin).map_err(anyhow::Error::msg)?)
                .map_err(anyhow::Error::msg)?;
            let m = AnalogIo::measure(&mut lab, &sig)
                .await
                .map_err(anyhow::Error::msg)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "t": m.t.as_ns(),
                    "id": pin,
                    "uv": m.voltage.as_ref().map(|v| v.get()),
                }))?
            );
        }
    }
    Ok(())
}

/// Implements: SRS086, SRS087, SRS088
fn convert_cmd(cmd: cli::ConvertCmd) -> Result<()> {
    let events = qsi_capture::read_capture(&cmd.input)
        .with_context(|| format!("read capture {}", cmd.input.display()))?;
    capture::write_capture(
        &cmd.output,
        &events,
        cmd.sample_rate.as_deref(),
        cmd.interval.as_deref(),
        qsi_capture::NativeHeader::default(),
    )?;
    println!(
        "wrote {} events from {} to {}",
        events.len(),
        cmd.input.display(),
        cmd.output.display()
    );
    Ok(())
}

async fn qmp_cmd(qmp: Option<&Address>, cmd: cli::QmpCmd) -> Result<()> {
    let path = qmp.ok_or_else(|| anyhow::anyhow!("--qmp ADDRESS is required for qmp commands"))?;
    let mut q = Qmp::connect(path).await?;
    match cmd {
        cli::QmpCmd::Status => println!("{}", q.query_status().await?),
        cli::QmpCmd::Reset => q.system_reset().await?,
        cli::QmpCmd::Cont => q.cont().await?,
        cli::QmpCmd::Quit => q.quit().await?,
    }
    Ok(())
}

/// 500k, 125000, 1M: bits per second.
pub(crate) fn parse_bitrate(text: &str) -> Result<u32> {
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

async fn can_cmd(socket: &Address, cmd: cli::CanCmd) -> Result<()> {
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

/// One `candump -l` line with the virtual time, the interface and the
/// direction seen from the controller: `T` it sent, `R` it received.
// Implements: SRS065
#[cfg(any(target_os = "linux", test))]
fn write_can_log(
    out: &mut dyn std::io::Write,
    iface: &str,
    dir: qsi_can::Direction,
    frame: &qsi_can::CanFrame,
    t: i64,
) -> std::io::Result<()> {
    let mark = match dir {
        qsi_can::Direction::FromTarget => 'T',
        qsi_can::Direction::ToTarget => 'R',
    };
    writeln!(
        out,
        "({}.{:06}) {iface} {frame} {mark}",
        t.div_euclid(1_000_000_000),
        t.rem_euclid(1_000_000_000) / 1000
    )
}

#[cfg(not(target_os = "linux"))]
async fn can_bridge_cmd(_socket: &Address, _cmd: cli::CanBridgeCmd) -> Result<()> {
    bail!("can bridge binds SocketCAN, which only Linux has")
}

#[cfg(target_os = "linux")]
async fn can_bridge_cmd(socket: &Address, cmd: cli::CanBridgeCmd) -> Result<()> {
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
    let mut log = cmd
        .log
        .as_deref()
        .map(|p| {
            std::fs::File::create(p)
                .map(std::io::BufWriter::new)
                .with_context(|| format!("create {}", p.display()))
        })
        .transpose()?;
    let mut log_error = None;
    let iface = cmd.interface.clone();
    let stats = qsi_can::run_bridge(&mut client, &mut port, &cfg, &mut |dir, frame, t| {
        if let Some(out) = log.as_mut() {
            if let Err(e) = write_can_log(out, &iface, dir, frame, t) {
                log_error.get_or_insert(e);
            }
        }
    })
    .await?;
    if let Some(mut out) = log {
        use std::io::Write;
        out.flush()?;
    }
    if let Some(e) = log_error {
        return Err(anyhow::Error::from(e).context("write the frame log"));
    }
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

#[cfg(test)]
mod can_log_tests {
    use super::write_can_log;
    use qsi_can::{CanFrame, Direction};

    // Verifies: SRS065
    // Verifies: STD065
    #[test]
    fn bridge_log_lines_are_candump_with_virtual_time_and_direction() {
        let mut out = Vec::new();
        let frame = CanFrame::parse("123#DEADBEEF").unwrap();
        write_can_log(
            &mut out,
            "vcan0",
            Direction::FromTarget,
            &frame,
            1_234_567_890,
        )
        .unwrap();
        let remote = CanFrame::parse("12345678#R2").unwrap();
        write_can_log(&mut out, "vcan0", Direction::ToTarget, &remote, 5_000).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            text,
            "(1.234567) vcan0 123#DEADBEEF T\n(0.000005) vcan0 12345678#R2 R\n"
        );
        let parsed = qsi_capture::parse_candump(&text).unwrap();
        assert_eq!(parsed[0].id, 0x123);
        assert_eq!(parsed[0].data, vec![0xde, 0xad, 0xbe, 0xef]);
        assert_eq!(parsed[0].wall_ns, 1_234_567_000);
        assert!(parsed[1].extended && parsed[1].rtr);
    }
}
