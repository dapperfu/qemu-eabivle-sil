// e200 fork only. Not an upstream QEMU file.

//! `qemu-sil replay`: play a trace onto board signals in lockstep virtual
//! time (`qsi_test::replay` has the mapping format).

use anyhow::{bail, Context, Result};
use clap::Parser;
use qsi_capture::CaptureEvent;
use qsi_client::Address;
use qsi_protocol::parse_duration_ns;
use qsi_test::{
    build_schedule, load_trace, run_replay, Interpolation, Lockstep, Op, ReplayMapping, Timebase,
};
use std::path::{Path, PathBuf};

/// `replay` arguments.
#[derive(Debug, Parser)]
pub struct ReplayCmd {
    /// Trace: .csv, .jsonl, .qsi, .vcd, .h5 or .hdf5.
    pub trace: PathBuf,
    /// Channel mapping YAML.
    #[arg(long)]
    pub map: PathBuf,
    /// simulation (lockstep virtual time). wall and hil need a HIL backend.
    #[arg(long, default_value = "simulation")]
    pub timebase: String,
    /// linear or zoh; overrides the mapping.
    #[arg(long)]
    pub interpolation: Option<String>,
    /// Lockstep quantum; also the linear step when the mapping has none.
    #[arg(long, default_value = "1ms")]
    pub quantum: String,
    /// Keep running this long after the last op.
    #[arg(long, default_value = "0ms")]
    pub tail: String,
    /// Record these signals (comma separated) while replaying.
    #[arg(long, default_value = "")]
    pub pins: String,
    /// Write the recording here (.vcd, .csv, else JSON Lines).
    #[arg(long)]
    pub output: Option<PathBuf>,
    /// Print the schedule and do not connect.
    #[arg(long)]
    pub dry_run: bool,
    /// Keep the last driven levels after replay disconnects.
    #[arg(long)]
    pub hold: bool,
}

/// Run `replay`.
pub async fn replay_cmd(socket: &Address, cmd: ReplayCmd) -> Result<()> {
    let timebase = match cmd.timebase.as_str() {
        "simulation" => Timebase::Simulation,
        "wall" => Timebase::Wall,
        "hil" => Timebase::Hil,
        other => bail!("--timebase is simulation, wall or hil, not {other}"),
    };
    if let Some(msg) = timebase.backend_error() {
        bail!("{msg}");
    }
    let interpolation = cmd
        .interpolation
        .as_deref()
        .map(Interpolation::parse)
        .transpose()
        .map_err(anyhow::Error::msg)?;
    let quantum = parse_duration_ns(&cmd.quantum).map_err(anyhow::Error::msg)?;
    let tail = parse_duration_ns(&cmd.tail).map_err(anyhow::Error::msg)?;
    if quantum <= 0 {
        bail!("--quantum is not positive");
    }
    let map = ReplayMapping::load(&cmd.map).with_context(|| format!("{}", cmd.map.display()))?;
    let trace = load_trace(&cmd.trace, &map).with_context(|| format!("{}", cmd.trace.display()))?;
    let schedule = build_schedule(&trace, &map, interpolation, quantum)?;

    if cmd.dry_run {
        for (t, op) in &schedule.ops {
            println!("{t} {}", describe(op));
        }
        println!("end {}", schedule.end_ns);
        return Ok(());
    }

    let pins: Vec<String> = cmd
        .pins
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let mut client = crate::connect_client(socket).await?;
    let mut hello = qsi_protocol::Hello::lockstep(quantum);
    hello.map_hash = crate::map_hash();
    if cmd.hold {
        hello.on_disconnect = Some("hold".into());
    }
    client.hello(hello).await?;
    let mut ls = Lockstep::start(&mut client, quantum).await?;
    if !pins.is_empty() {
        ls.capture(&pins, &[]).await?;
    }
    let report = run_replay(&mut ls, &schedule, tail).await?;
    eprintln!(
        "replayed {} ops from {} ns to {} ns",
        report.ops, report.t0, report.end
    );
    if let Some(out) = &cmd.output {
        let mut events: Vec<CaptureEvent> = ls.take_events();
        events.sort_by_key(|e| e.observe.t);
        write(out, &events)?;
    }
    Ok(())
}

fn describe(op: &Op) -> String {
    match op {
        Op::Digital { pin, state } => {
            format!("{pin} {}", format!("{state:?}").to_ascii_lowercase())
        }
        Op::Raw { pin, value } => format!("{pin} raw {value}"),
        Op::Analog { pin, uv } => format!("{pin} {uv}"),
        Op::Release { pin } => format!("{pin} release"),
        Op::Fault { pin, kind, .. } => format!("{pin} fault {}", kind.wire()),
        Op::Wave { pin, .. } => format!("{pin} wave"),
        Op::Reset => "reset".into(),
    }
}

fn write(path: &Path, events: &[CaptureEvent]) -> Result<()> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("vcd") => {
            qsi_capture::write_vcd(path, events, &qsi_capture::VcdOptions::default())?;
        }
        Some("csv") => {
            qsi_capture::write_event_csv(path, events)?;
        }
        _ => {
            let mut w = qsi_capture::JsonlWriter::create(path)?;
            for ev in events {
                w.write_event(ev)?;
            }
            w.flush()?;
        }
    }
    Ok(())
}
