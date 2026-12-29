// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

use clap::{Args, Parser, Subcommand};
use qsi_client::Address;
use std::path::PathBuf;

/// Unix sockets are private to the user, so they stay the default where the
/// host has them.
#[cfg(unix)]
const DEFAULT_SOCKET: &str = "/tmp/sil.sock";
#[cfg(not(unix))]
const DEFAULT_SOCKET: &str = "tcp:127.0.0.1:5744";

#[derive(Debug, Parser)]
#[command(
    name = "qemu-eabivle-sil",
    about = "Laboratory instrument for the e200 SIL harness",
    long_about = "Talks JSON Lines protocol version 2 to the e200-sil-bridge \
chardev. Pin names come from QEMU's READY inventory. e200 fork only."
)]
pub struct Cli {
    /// Where QEMU listens for the harness, its sil= machine property:
    /// tcp:HOST:PORT, or a Unix socket as unix:PATH or PATH.
    #[arg(long, global = true, value_name = "ADDRESS", default_value = DEFAULT_SOCKET)]
    pub socket: Address,

    /// Where QEMU listens for QMP, for machine lifecycle: tcp:HOST:PORT,
    /// unix:PATH or PATH.
    #[arg(long, global = true, value_name = "ADDRESS")]
    pub qmp: Option<Address>,

    /// Netlist hash the board must have: 16 hex digits, READY's map_hash
    /// (`info` prints it). Sent in every HELLO. Needed for a machine
    /// started with sil-strict=on; any machine with another netlist
    /// refuses the session with map_mismatch.
    #[arg(long, global = true, value_parser = parse_map_hash)]
    pub map_hash: Option<String>,

    /// Talk to `serve` at this address instead of opening QEMU.
    #[arg(long, global = true, value_name = "ADDRESS")]
    pub via: Option<Address>,

    /// Print one JSON value instead of text.
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub cmd: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Show what READY reported.
    Info,
    /// Print the current virtual time.
    Time,
    /// Advance virtual time by --for.
    Run {
        /// Virtual duration, for example 10s or 10ms.
        #[arg(long = "for")]
        duration: String,
        #[arg(long)]
        lockstep: bool,
        #[arg(long)]
        quantum: Option<String>,
    },
    /// Change machine pacing through QMP.
    Speed {
        /// `max` or a positive multiplier.
        spec: String,
    },
    /// Bit-bang UART on named pads.
    #[command(subcommand)]
    Uart(UartCmd),
    #[command(subcommand)]
    Pin(PinCmd),
    #[command(subcommand)]
    Analog(AnalogCmd),
    #[command(subcommand)]
    Fault(FaultCmd),
    Capture(CaptureCmd),
    #[command(subcommand)]
    Generate(GenerateCmd),
    Convert(ConvertCmd),
    /// Decode a bus from a recorded capture.
    #[command(subcommand)]
    Decode(crate::decode::DecodeCmd),
    /// Measure timing in a recorded capture.
    #[command(subcommand)]
    Measure(crate::decode::MeasureCmd),
    /// Cut pre/post-trigger windows from a recorded capture.
    Trigger(crate::decode::TriggerCmd),
    #[command(subcommand)]
    Test(crate::test_cmd::TestCmd),
    /// Play a trace onto board signals in virtual time.
    Replay(crate::replay::ReplayCmd),
    #[command(subcommand)]
    Qmp(QmpCmd),
    #[command(subcommand)]
    Can(CanCmd),
    /// Bit-bang I2C on SDA/SCL through the laboratory HAL.
    #[command(subcommand)]
    I2c(crate::i2c::I2cCmd),
    /// Bit-bang SPI on SCK/MOSI/MISO/CS through the laboratory HAL.
    #[command(subcommand)]
    Spi(crate::spi::SpiCmd),
    /// Hold one QEMU session and multiplex JSON-RPC clients.
    Serve(crate::serve::ServeCmd),
    /// Pad jumpers the bridge copies in virtual time.
    #[command(subcommand)]
    Wire(WireCmd),
}

/// UART bit-bang on TX and RX pads.
#[derive(Debug, Subcommand)]
pub enum UartCmd {
    /// Send bytes on TX, optionally sampling RX.
    Send {
        #[arg(long)]
        tx: String,
        #[arg(long)]
        rx: String,
        #[arg(long)]
        baud: u32,
        /// Drive RX from TX in the helper.
        #[arg(long)]
        loopback: bool,
        /// Bytes to send, as text.
        data: String,
        #[arg(long)]
        lockstep: bool,
    },
    /// Receive one byte on RX.
    Recv {
        #[arg(long)]
        tx: String,
        #[arg(long)]
        rx: String,
        #[arg(long)]
        baud: u32,
        #[arg(long)]
        loopback: bool,
        #[arg(long)]
        lockstep: bool,
    },
}

/// Jumpers: copy one pad onto another until removed.
#[derive(Debug, Subcommand)]
pub enum WireCmd {
    /// Copy FROM onto TO, optionally after a virtual delay.
    Add {
        from: String,
        to: String,
        /// Virtual delay before the copy lands (for example 10us).
        #[arg(long)]
        delay: Option<String>,
    },
    /// Print the jumpers the bridge holds.
    List,
    /// Stop copying FROM onto TO.
    Rm { from: String, to: String },
}

/// Pin-level CAN: a path beside QEMU's own `canbusN` frame backends.
#[derive(Debug, Subcommand)]
pub enum CanCmd {
    /// Pass frames both ways between a CAN interface and the TX and
    /// RX pads of a CAN controller, as bit streams in lockstep.
    Bridge(CanBridgeCmd),
    /// Print the bit stream of one frame (candump spelling, 123#DEADBEEF).
    Encode {
        frame: String,
        #[arg(long, default_value = "500k")]
        bitrate: String,
    },
}

#[derive(Debug, Parser)]
pub struct CanBridgeCmd {
    /// The controller's TX pad: the encoder reads it.
    #[arg(long)]
    pub tx: String,
    /// The controller's RX pad: the encoder drives it.
    #[arg(long)]
    pub rx: String,
    /// CAN interface of the host (can0, vcan0): SocketCAN on Linux,
    /// vcan-rs on Windows. It must be up.
    #[arg(long, default_value = "vcan0")]
    pub interface: String,
    /// Nominal bit rate: 500k, 125000, 1M.
    #[arg(long, default_value = "500k")]
    pub bitrate: String,
    /// Sample point in percent of the bit.
    #[arg(long = "sample-point", default_value = "75")]
    pub sample_point: f64,
    /// Lockstep quantum. Default: one eighth of a bit.
    #[arg(long)]
    pub quantum: Option<String>,
    /// Bus-to-RX-pad delay, at least one quantum. Default: two quanta.
    #[arg(long = "loop-delay")]
    pub loop_delay: Option<String>,
    /// Do not return the controller's own TX level on its RX pad.
    #[arg(long = "no-echo")]
    pub no_echo: bool,
    /// Do not acknowledge the controller's frames.
    #[arg(long = "no-ack")]
    pub no_ack: bool,
    /// Count a host frame as sent when the controller does not acknowledge it.
    #[arg(long = "no-ack-required")]
    pub no_ack_required: bool,
    /// Do not signal detected errors with an error flag.
    #[arg(long = "no-error-flags")]
    pub no_error_flags: bool,
    /// Decode the TX pad only; never drive a dominant level on RX.
    #[arg(long = "listen-only")]
    pub listen_only: bool,
    /// Virtual time to run for. Default: until the machine stops.
    #[arg(long)]
    pub duration: Option<String>,
    /// Write every bridged frame here in candump -l format, stamped with
    /// virtual time and marked T (controller sent) or R (received).
    #[arg(long)]
    pub log: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
pub enum PinCmd {
    List,
    Get {
        pin: String,
    },
    Set {
        pin: String,
        state: String,
        /// Keep the level after this command disconnects.
        #[arg(long)]
        hold: bool,
    },
    Release {
        /// Pin to release. Omit with --all.
        pin: Option<String>,
        /// Release every net the inventory lists.
        #[arg(long)]
        all: bool,
    },
    /// PIN=state pairs, applied in order with the same virtual time omitted.
    SetMany {
        assignments: Vec<String>,
        /// Keep the levels after this command disconnects.
        #[arg(long)]
        hold: bool,
    },
    Watch {
        pins: Vec<String>,
        #[arg(long, default_value = "5")]
        seconds: f64,
    },
}

#[derive(Debug, Subcommand)]
pub enum AnalogCmd {
    Set {
        pin: String,
        voltage: String,
        /// Keep the voltage after this command disconnects.
        #[arg(long)]
        hold: bool,
    },
    Get {
        pin: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum FaultCmd {
    /// Print the fault kinds `fault inject --type` accepts.
    Types,
    /// Inject a fault now or at a virtual time, and release it after a
    /// virtual duration.
    Inject {
        pin: String,
        #[arg(
            long = "type",
            long_help = "stuck_low, stuck_high, short_gnd, short_supply, open, contention, analog_out_of_range"
        )]
        type_: String,
        /// Virtual time from now to the activation.
        #[arg(long)]
        at: Option<String>,
        /// Virtual time from activation to release.
        #[arg(long)]
        duration: Option<String>,
        #[arg(long)]
        mv: Option<i64>,
        #[command(flatten)]
        timing: TimingArgs,
    },
}

#[derive(Debug, Parser)]
pub struct CaptureCmd {
    #[arg(long, default_value = "")]
    pub pins: String,
    #[arg(long)]
    pub all_pins: bool,
    #[arg(long, default_value = "1s")]
    pub duration: String,
    /// Capture file. Extension selects the format: .jsonl, .csv, .vcd,
    /// .qsi, .sr, .h5 or .hdf5. An HDF5 file also writes a CSV companion
    /// beside it.
    #[arg(long)]
    pub output: PathBuf,
    /// Uniform sample rate for Sigrok, HDF5 and wide CSV (for example
    /// 1kHz). Without this or --interval, HDF5 keeps native OBSERVE times
    /// and CSV is one row per change.
    #[arg(long)]
    pub sample_rate: Option<String>,
    /// Uniform resampling interval for wide CSV and HDF5 (for example
    /// 1ms). Takes precedence over --sample-rate.
    #[arg(long)]
    pub interval: Option<String>,
    /// Step the machine in lockstep for a repeatable capture.
    #[arg(long)]
    pub lockstep: bool,
    #[arg(long)]
    pub quantum: Option<String>,
    /// With --lockstep: QEMU sends each quantum's edges as one EDGE_BATCH.
    #[arg(long)]
    pub batch: bool,
}

// How a command that schedules stimuli meets virtual time. (A plain
// comment: clap would show a doc comment as each subcommand's about.)
#[derive(Debug, Args)]
pub struct TimingArgs {
    /// Step the machine in lockstep from this command, so the run is
    /// repeatable. Without it the machine runs free and the command waits
    /// for virtual time to reach the end of its schedule.
    #[arg(long)]
    pub lockstep: bool,
    /// Lockstep quantum (default 1ms).
    #[arg(long)]
    pub quantum: Option<String>,
    /// Keep the last levels on the board when this command disconnects
    /// (HELLO on_disconnect=hold). The default lets go of them.
    #[arg(long)]
    pub hold: bool,
}

/// Stimuli in virtual time: timed DRIVEs, or one WAVE when they would not
/// fit in the bridge's deferred queue. The command stays connected until
/// the stimulus has played.
#[derive(Debug, Subcommand)]
pub enum GenerateCmd {
    /// Square wave on a digital pin, released at the end.
    Pwm {
        pin: String,
        #[arg(long)]
        frequency: String,
        #[arg(long, default_value = "50%")]
        duty: String,
        #[arg(long, default_value = "1s")]
        duration: String,
        /// Virtual time from now to the first period.
        #[arg(long)]
        delay: Option<String>,
        #[command(flatten)]
        timing: TimingArgs,
    },
    /// One pulse, or COUNT pulses every PERIOD, driven low after each.
    Pulse {
        pin: String,
        #[arg(long)]
        width: String,
        /// Virtual time from now to the first rising edge.
        #[arg(long)]
        delay: Option<String>,
        /// Rising edge to rising edge; needed for more than one pulse.
        #[arg(long)]
        period: Option<String>,
        #[arg(long, default_value_t = 1)]
        count: u64,
        #[command(flatten)]
        timing: TimingArgs,
    },
    /// Analog sine, one sample every update interval.
    Sine {
        pin: String,
        #[arg(long)]
        offset: String,
        #[arg(long)]
        amplitude: String,
        #[arg(long)]
        frequency: String,
        #[arg(long = "update-interval", default_value = "100us")]
        update_interval: String,
        #[arg(long, default_value = "1s")]
        duration: String,
        #[arg(long)]
        delay: Option<String>,
        #[command(flatten)]
        timing: TimingArgs,
    },
    /// Analog ramp from one voltage to another.
    Ramp {
        pin: String,
        #[arg(long = "from")]
        from: String,
        #[arg(long = "to")]
        to: String,
        #[arg(long)]
        duration: String,
        #[arg(long = "update-interval", default_value = "100us")]
        update_interval: String,
        #[arg(long)]
        delay: Option<String>,
        #[command(flatten)]
        timing: TimingArgs,
    },
    /// Seeded uniform noise around an offset voltage (reproducible).
    Noise {
        pin: String,
        /// Centre voltage.
        #[arg(long)]
        offset: String,
        /// Peak deviation from the centre.
        #[arg(long)]
        amplitude: String,
        #[arg(long = "update-interval", default_value = "100us")]
        update_interval: String,
        #[arg(long, default_value = "1s")]
        duration: String,
        /// Deterministic seed (SRS037).
        #[arg(long, default_value_t = 1)]
        seed: u64,
        #[arg(long)]
        delay: Option<String>,
        #[command(flatten)]
        timing: TimingArgs,
    },
    /// Timed drives as T:PIN=V. Reads the same lines from stdin when none are given.
    Drive {
        events: Vec<String>,
        #[command(flatten)]
        timing: TimingArgs,
    },
}

#[derive(Debug, Parser)]
pub struct ConvertCmd {
    /// JSONL or .qsi capture to convert.
    pub input: PathBuf,
    /// Output file. Extension selects .csv, .h5, .hdf5, .jsonl, .vcd,
    /// .qsi or .sr. An HDF5 file also writes a CSV companion beside it.
    #[arg(long)]
    pub output: PathBuf,
    /// Uniform sample rate for Sigrok, HDF5 and wide CSV.
    #[arg(long)]
    pub sample_rate: Option<String>,
    /// Uniform resampling interval for wide CSV and HDF5.
    #[arg(long)]
    pub interval: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum QmpCmd {
    Status,
    Reset,
    Cont,
    Quit,
}

/// A netlist hash as READY reports it: 16 hexadecimal digits, lower case.
// Implements: SRS027
pub fn parse_map_hash(s: &str) -> Result<String, String> {
    let h = s.trim().to_ascii_lowercase();
    if h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(h)
    } else {
        Err(format!(
            "{s:?} is not a netlist hash: expected 16 hex digits, as `info` prints after \"map hash\""
        ))
    }
}

#[cfg(test)]
mod map_hash_tests {
    use super::*;
    use clap::Parser;

    // Verifies: SRS027
    #[test]
    fn map_hash_is_global_and_checked() {
        let cli = Cli::try_parse_from([
            "qemu-eabivle-sil",
            "capture",
            "--output",
            "x.jsonl",
            "--map-hash",
            "5BA9B98E6DEAEC93",
        ])
        .unwrap();
        assert_eq!(cli.map_hash.as_deref(), Some("5ba9b98e6deaec93"));
        assert!(Cli::try_parse_from(["qemu-eabivle-sil", "--map-hash", "5ba9", "info"]).is_err());
        assert!(Cli::try_parse_from([
            "qemu-eabivle-sil",
            "--map-hash",
            "5ba9b98e6deaec9z",
            "info"
        ])
        .is_err());
        let cli = Cli::try_parse_from(["qemu-eabivle-sil", "info"]).unwrap();
        assert!(cli.map_hash.is_none());
    }

    /// Verifies: SRS092
    #[test]
    fn hold_is_opt_in_on_pin_and_replay() {
        let cli = Cli::try_parse_from([
            "qemu-eabivle-sil",
            "pin",
            "set",
            "net:PA0",
            "high",
            "--hold",
        ])
        .unwrap();
        assert!(matches!(
            cli.cmd,
            Command::Pin(PinCmd::Set { hold: true, .. })
        ));
        let cli = Cli::try_parse_from(["qemu-eabivle-sil", "pin", "release", "--all"]).unwrap();
        assert!(matches!(
            cli.cmd,
            Command::Pin(PinCmd::Release { all: true, .. })
        ));
        let cli = Cli::try_parse_from([
            "qemu-eabivle-sil",
            "replay",
            "t.csv",
            "--map",
            "m.yaml",
            "--hold",
        ])
        .unwrap();
        assert!(matches!(cli.cmd, Command::Replay(r) if r.hold));
    }

    /// Verifies: SRS097
    #[test]
    fn wire_add_list_rm_parse() {
        let cli = Cli::try_parse_from([
            "qemu-eabivle-sil",
            "wire",
            "add",
            "J1-2",
            "J1-1",
            "--delay",
            "10us",
        ])
        .unwrap();
        assert!(matches!(
            cli.cmd,
            Command::Wire(WireCmd::Add { delay: Some(_), .. })
        ));
        let cli = Cli::try_parse_from(["qemu-eabivle-sil", "wire", "list"]).unwrap();
        assert!(matches!(cli.cmd, Command::Wire(WireCmd::List)));
        let cli = Cli::try_parse_from(["qemu-eabivle-sil", "wire", "rm", "J1-2", "J1-1"]).unwrap();
        assert!(matches!(cli.cmd, Command::Wire(WireCmd::Rm { .. })));
    }

    /// Verifies: SRS100
    #[test]
    fn json_flag_is_global() {
        let cli = Cli::try_parse_from(["qemu-eabivle-sil", "--json", "info"]).unwrap();
        assert!(cli.json);
    }

    /// Verifies: SRS101
    #[test]
    fn time_and_run_parse() {
        let cli = Cli::try_parse_from(["qemu-eabivle-sil", "time"]).unwrap();
        assert!(matches!(cli.cmd, Command::Time));
        let cli = Cli::try_parse_from(["qemu-eabivle-sil", "run", "--for", "10ms", "--lockstep"])
            .unwrap();
        assert!(matches!(cli.cmd, Command::Run { lockstep: true, .. }));
    }

    /// Verifies: SRS104
    #[test]
    fn fault_types_parse() {
        let cli = Cli::try_parse_from(["qemu-eabivle-sil", "fault", "types"]).unwrap();
        assert!(matches!(cli.cmd, Command::Fault(FaultCmd::Types)));
    }
}
