// e200 fork only. Not an upstream QEMU file.

//! `decode`, `measure` and `trigger`: offline logic-analyzer commands
//! over a recorded capture (`.jsonl`, `.qsi` or `.vcd`). Results are JSON
//! lines on stdout; lossy conversions are reported on stderr.

use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use qsi_capture::{
    decode_i2c, decode_pwm, decode_spi, decode_uart, edge_delays, export_capture, i2c_bus_stats,
    lin_unsupported, measure_channel, parse_candump, pcap_unsupported, phase_deg, read_capture,
    response_latency, spi_bus_stats, uart_bus_stats, write_pcap_can, write_pcap_i2c, BitOrder,
    CaptureEvent, CaptureMode, Condition, EdgeKind, ExportOptions, ExportReport, I2cConfig,
    I2cTiming, Parity, ProtocolTrigger, RingCapture, RingConfig, Signal, SpiConfig, Stats,
    StopBits, Trigger, UartConfig,
};
use qsi_protocol::{parse_duration_ns, Microvolts};
use serde_json::json;
use std::path::{Path, PathBuf};

#[derive(Debug, Subcommand)]
pub enum DecodeCmd {
    /// I2C from SCL/SDA edges.
    I2c {
        capture: PathBuf,
        #[arg(long)]
        scl: String,
        #[arg(long)]
        sda: String,
        /// Remove and report pulses shorter than this (e.g. 50ns).
        #[arg(long)]
        glitch: Option<String>,
        /// SCL low longer than this is clock stretching (default: 2x median).
        #[arg(long)]
        stretch: Option<String>,
        /// Check timing minimums of this I2C mode.
        #[arg(long, value_enum)]
        timing: Option<I2cMode>,
        /// Write decoded messages as LINKTYPE_I2C_LINUX pcap.
        #[arg(long)]
        pcap: Option<PathBuf>,
        /// Bus number for the pcap header (0-127).
        #[arg(long, default_value_t = 0)]
        bus: u8,
    },
    /// SPI from SCLK/MOSI/MISO/CS edges.
    Spi {
        capture: PathBuf,
        #[arg(long)]
        sclk: String,
        #[arg(long)]
        mosi: Option<String>,
        #[arg(long)]
        miso: Option<String>,
        #[arg(long)]
        cs: Option<String>,
        /// CPOL/CPHA mode 0-3.
        #[arg(long, default_value_t = 0)]
        mode: u8,
        #[arg(long)]
        lsb_first: bool,
        /// Bits per word, 1-32.
        #[arg(long, default_value_t = 8)]
        bits: u8,
        #[arg(long)]
        cs_active_high: bool,
        /// Refused: no LINKTYPE carries SPI.
        #[arg(long)]
        pcap: Option<PathBuf>,
    },
    /// UART from one line's edges.
    Uart {
        capture: PathBuf,
        #[arg(long)]
        line: String,
        #[arg(long, default_value_t = 115_200)]
        baud: u32,
        #[arg(long, default_value_t = 8)]
        data_bits: u8,
        #[arg(long, value_enum, default_value_t = ParityArg::None)]
        parity: ParityArg,
        /// 1, 1.5 or 2.
        #[arg(long, default_value = "1")]
        stop_bits: String,
        /// Idle level is low.
        #[arg(long)]
        inverted: bool,
        /// Refused: no LINKTYPE carries UART.
        #[arg(long)]
        pcap: Option<PathBuf>,
    },
    /// PWM cycles of one pin.
    Pwm {
        capture: PathBuf,
        #[arg(long)]
        pin: String,
        #[arg(long)]
        active_low: bool,
    },
    /// CAN frames from a candump -l log (QEMU can-host-candump), or with
    /// --pin from the bits on a CAN TX or RX pad of a capture.
    Can {
        /// A candump -l log, or a capture when --pin is given.
        input: PathBuf,
        /// Decode the bit stream on this pad of a capture.
        #[arg(long)]
        pin: Option<String>,
        /// Nominal bit rate of the pad: 500k, 125000, 1M.
        #[arg(long, default_value = "500k")]
        bitrate: String,
        /// Sample point in percent of the bit.
        #[arg(long = "sample-point", default_value = "75")]
        sample_point: f64,
        /// Write frames as LINKTYPE_CAN_SOCKETCAN pcap.
        #[arg(long)]
        pcap: Option<PathBuf>,
    },
    /// LIN: refused, QEMU exposes no LIN event data.
    Lin {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        rest: Vec<String>,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum I2cMode {
    Standard,
    Fast,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum ParityArg {
    None,
    Even,
    Odd,
}

#[derive(Debug, Subcommand)]
pub enum MeasureCmd {
    /// Edge counts, frequency, period, duty, pulse widths and jitter.
    Pin {
        capture: PathBuf,
        #[arg(long)]
        pin: String,
    },
    /// Phase of B relative to A, in degrees.
    Phase {
        capture: PathBuf,
        a: String,
        b: String,
    },
    /// Delay from each edge of A to the next edge of B. EDGE is
    /// CHANNEL:rising|falling|any.
    Delay {
        capture: PathBuf,
        from: String,
        to: String,
    },
    /// Response latency. CONDITION is CHANNEL:rising|falling|any, or
    /// CHANNEL>VOLTAGE / CHANNEL<VOLTAGE for an analog crossing.
    Latency {
        capture: PathBuf,
        #[arg(long)]
        stimulus: String,
        #[arg(long)]
        response: String,
        #[arg(long, default_value = "1s")]
        timeout: String,
    },
}

#[derive(Debug, Args)]
pub struct TriggerCmd {
    pub capture: PathBuf,
    /// rising:PIN, falling:PIN, pulse:PIN:high|low:MIN:MAX (bounds may
    /// be empty), timeout:PIN:IDLE, pattern:A=1,B=0, fault[:PIN],
    /// i2c-address:SCL:SDA:ADDR, uart-value:LINE:BAUD:VALUE.
    #[arg(long)]
    pub on: String,
    #[arg(long, default_value = "0ns")]
    pub pre: String,
    #[arg(long, default_value = "0ns")]
    pub post: String,
    /// Bound on events held in memory.
    #[arg(long, default_value_t = 1_000_000)]
    pub max_events: usize,
    /// Re-arm after each window.
    #[arg(long)]
    pub continuous: bool,
    /// Write each window to PREFIX-N.EXT (extension picks the format).
    #[arg(long)]
    pub output: Option<PathBuf>,
}

fn print_json(v: &serde_json::Value) -> Result<()> {
    println!("{}", serde_json::to_string(v)?);
    Ok(())
}

fn dur(text: &str) -> Result<i64> {
    parse_duration_ns(text).map_err(|e| anyhow!("{text}: {e}"))
}

fn print_report(report: &ExportReport) {
    for line in report.lines() {
        eprintln!("warning: lossy conversion: {line}");
    }
}

fn load(path: &Path) -> Result<Vec<CaptureEvent>> {
    read_capture(path).with_context(|| format!("read capture {}", path.display()))
}

fn signal(events: &[CaptureEvent], name: &str) -> Result<Signal> {
    let s = Signal::from_events(events, name);
    if s.initial.is_none() {
        bail!("no logic level for channel {name} in the capture");
    }
    if s.non_logic > 0 {
        eprintln!(
            "warning: {name}: {} events that are not a logic level were ignored",
            s.non_logic
        );
    }
    Ok(s)
}

fn window(events: &[CaptureEvent]) -> Option<(i64, i64)> {
    Some((events.first()?.observe.t, events.last()?.observe.t))
}

pub fn decode_cmd(cmd: DecodeCmd) -> Result<()> {
    match cmd {
        DecodeCmd::I2c {
            capture,
            scl,
            sda,
            glitch,
            stretch,
            timing,
            pcap,
            bus,
        } => {
            let ev = load(&capture)?;
            let cfg = I2cConfig {
                glitch_ns: glitch.as_deref().map(dur).transpose()?.unwrap_or(0),
                stretch_threshold_ns: stretch.as_deref().map(dur).transpose()?,
                timing: timing.map(|m| match m {
                    I2cMode::Standard => I2cTiming::standard_mode(),
                    I2cMode::Fast => I2cTiming::fast_mode(),
                }),
            };
            let d = decode_i2c(&signal(&ev, &scl)?, &signal(&ev, &sda)?, &cfg)?;
            for e in &d.events {
                print_json(&json!(e))?;
            }
            for t in &d.transactions {
                print_json(&json!({ "transaction": t }))?;
            }
            print_json(&json!({ "summary": i2c_bus_stats(&d, window(&ev)) }))?;
            if let Some(p) = pcap {
                let r = write_pcap_i2c(&p, &d.transactions, bus)?;
                print_report(&r);
                eprintln!("wrote {} packets to {}", r.records, p.display());
            }
        }
        DecodeCmd::Spi {
            capture,
            sclk,
            mosi,
            miso,
            cs,
            mode,
            lsb_first,
            bits,
            cs_active_high,
            pcap,
        } => {
            if pcap.is_some() {
                return Err(pcap_unsupported("SPI").into());
            }
            let ev = load(&capture)?;
            let cfg = SpiConfig {
                mode,
                bit_order: if lsb_first {
                    BitOrder::LsbFirst
                } else {
                    BitOrder::MsbFirst
                },
                word_bits: bits,
                cs_active_low: !cs_active_high,
            };
            let mo = mosi.as_deref().map(|m| signal(&ev, m)).transpose()?;
            let mi = miso.as_deref().map(|m| signal(&ev, m)).transpose()?;
            let c = cs.as_deref().map(|m| signal(&ev, m)).transpose()?;
            let d = decode_spi(
                &signal(&ev, &sclk)?,
                mo.as_ref(),
                mi.as_ref(),
                c.as_ref(),
                &cfg,
            )?;
            for e in &d.events {
                print_json(&json!(e))?;
            }
            for t in &d.transactions {
                print_json(&json!({ "transaction": t }))?;
            }
            print_json(&json!({ "summary": spi_bus_stats(&d, window(&ev)) }))?;
        }
        DecodeCmd::Uart {
            capture,
            line,
            baud,
            data_bits,
            parity,
            stop_bits,
            inverted,
            pcap,
        } => {
            if pcap.is_some() {
                return Err(pcap_unsupported("UART").into());
            }
            let ev = load(&capture)?;
            let cfg = UartConfig {
                baud,
                data_bits,
                parity: match parity {
                    ParityArg::None => Parity::None,
                    ParityArg::Even => Parity::Even,
                    ParityArg::Odd => Parity::Odd,
                },
                stop_bits: match stop_bits.as_str() {
                    "1" => StopBits::One,
                    "1.5" => StopBits::OneAndHalf,
                    "2" => StopBits::Two,
                    other => bail!("stop bits are 1, 1.5 or 2, not {other}"),
                },
                idle_high: !inverted,
            };
            let d = decode_uart(&signal(&ev, &line)?, &cfg)?;
            for e in &d.events {
                print_json(&json!(e))?;
            }
            print_json(&json!({ "summary": uart_bus_stats(&d, window(&ev)) }))?;
        }
        DecodeCmd::Pwm {
            capture,
            pin,
            active_low,
        } => {
            let ev = load(&capture)?;
            let d = decode_pwm(&signal(&ev, &pin)?, !active_low);
            for c in &d.cycles {
                print_json(&json!(c))?;
            }
            let periods: Vec<i64> = d.cycles.iter().map(|c| c.period_ns).collect();
            let duties: Vec<f64> = d.cycles.iter().map(|c| c.duty).collect();
            print_json(&json!({ "summary": {
                "cycles": d.cycles.len(),
                "period_ns": Stats::of_ns(&periods),
                "duty": Stats::of_f64(&duties),
            }}))?;
        }
        DecodeCmd::Can {
            input,
            pin: Some(pin),
            bitrate,
            sample_point,
            pcap,
        } => {
            let ev = load(&input)?;
            let timing = qsi_can::Timing::new(
                crate::parse_bitrate(&bitrate)?,
                (sample_point * 10.0).round() as u32,
            )
            .map_err(anyhow::Error::msg)?;
            let frames = decode_can_pad(&signal(&ev, &pin)?, &pin, timing)?;
            if let Some(p) = pcap {
                let r = write_pcap_can(&p, &frames)?;
                print_report(&r);
                eprintln!("wrote {} packets to {}", r.records, p.display());
            }
        }
        DecodeCmd::Can {
            input: log,
            pin: None,
            pcap,
            ..
        } => {
            let text =
                std::fs::read_to_string(&log).with_context(|| format!("read {}", log.display()))?;
            let frames = parse_candump(&text)?;
            eprintln!("note: candump times are host wall-clock times, not simulation time");
            for f in &frames {
                print_json(&json!(f))?;
            }
            if let Some(p) = pcap {
                let r = write_pcap_can(&p, &frames)?;
                print_report(&r);
                eprintln!("wrote {} packets to {}", r.records, p.display());
            }
        }
        DecodeCmd::Lin { .. } => return Err(lin_unsupported().into()),
    }
    Ok(())
}

/// Frames on one CAN pad of a capture, printed as JSON lines with their
/// virtual completion time; bus errors are printed too.
// Implements: SRS064
fn decode_can_pad(
    sig: &Signal,
    pin: &str,
    timing: qsi_can::Timing,
) -> Result<Vec<qsi_capture::CanFrame>> {
    let mut pad = qsi_can::Waveform::new(sig.initial.unwrap_or(true));
    for e in &sig.edges {
        pad.push(e.t, e.level);
    }
    let start = sig
        .initial_t
        .unwrap_or(0)
        .min(sig.edges.first().map_or(0, |e| e.t) - 1);
    let end = sig.edges.last().map_or(start, |e| e.t) + 16 * timing.bit_ns;
    let mut frames = Vec::new();
    for event in qsi_can::decode_waveform(&pad, timing, start, end) {
        match event {
            qsi_can::NodeEvent::Received { frame, t } => {
                print_json(&json!({
                    "t": t, "pin": pin, "frame": frame.to_string(),
                    "id": frame.id.raw(), "extended": frame.id.is_extended(),
                    "rtr": frame.rtr, "dlc": frame.dlc, "data": frame.payload(),
                }))?;
                frames.push(qsi_capture::CanFrame {
                    wall_ns: t,
                    iface: pin.to_string(),
                    id: frame.id.raw(),
                    extended: frame.id.is_extended(),
                    rtr: frame.rtr,
                    rtr_len: frame.rtr.then_some(frame.dlc),
                    data: frame.payload().to_vec(),
                    ..Default::default()
                });
            }
            qsi_can::NodeEvent::Error { kind, t } => {
                print_json(&json!({ "t": t, "pin": pin, "error": format!("{kind:?}") }))?;
            }
            _ => {}
        }
    }
    eprintln!("note: frame times are virtual (simulation) nanoseconds");
    Ok(frames)
}

fn parse_edge(text: &str) -> Result<(String, EdgeKind)> {
    let (ch, k) = text
        .rsplit_once(':')
        .ok_or_else(|| anyhow!("expected CHANNEL:rising|falling|any, got {text}"))?;
    let kind = match k {
        "rising" => EdgeKind::Rising,
        "falling" => EdgeKind::Falling,
        "any" => EdgeKind::Any,
        other => bail!("edge is rising, falling or any, not {other}"),
    };
    Ok((ch.to_string(), kind))
}

fn parse_condition(text: &str) -> Result<Condition> {
    if let Some((ch, v)) = text.split_once('>') {
        return Ok(Condition::Above {
            channel: ch.to_string(),
            uv: Microvolts::parse(v).map_err(anyhow::Error::msg)?.get(),
        });
    }
    if let Some((ch, v)) = text.split_once('<') {
        return Ok(Condition::Below {
            channel: ch.to_string(),
            uv: Microvolts::parse(v).map_err(anyhow::Error::msg)?.get(),
        });
    }
    let (channel, kind) = parse_edge(text)?;
    Ok(Condition::Edge { channel, kind })
}

pub fn measure_cmd(cmd: MeasureCmd) -> Result<()> {
    match cmd {
        MeasureCmd::Pin { capture, pin } => {
            let ev = load(&capture)?;
            let m = measure_channel(&ev, &pin);
            print_json(&json!({
                "pin": pin,
                "rising": m.rising,
                "falling": m.falling,
                "frequency_hz": m.frequency_hz(),
                "period_ns": m.period_stats(),
                "duty": m.mean_duty(),
                "high_ns": m.high_stats(),
                "low_ns": m.low_stats(),
                "period_jitter_ns": m.period_jitter_ns(),
            }))?;
        }
        MeasureCmd::Phase { capture, a, b } => {
            let ev = load(&capture)?;
            let p = phase_deg(&signal(&ev, &a)?, &signal(&ev, &b)?);
            print_json(&json!({ "a": a, "b": b, "phase_deg": p }))?;
        }
        MeasureCmd::Delay { capture, from, to } => {
            let ev = load(&capture)?;
            let (ca, ka) = parse_edge(&from)?;
            let (cb, kb) = parse_edge(&to)?;
            let d = edge_delays(&signal(&ev, &ca)?, ka, &signal(&ev, &cb)?, kb);
            print_json(&json!({
                "from": from,
                "to": to,
                "delays_ns": d,
                "stats": Stats::of_ns(&d),
            }))?;
        }
        MeasureCmd::Latency {
            capture,
            stimulus,
            response,
            timeout,
        } => {
            let ev = load(&capture)?;
            let l = response_latency(
                &ev,
                &parse_condition(&stimulus)?,
                &parse_condition(&response)?,
                dur(&timeout)?,
            );
            print_json(&json!(l))?;
        }
    }
    Ok(())
}

fn parse_trigger(text: &str) -> Result<Trigger> {
    let parts: Vec<&str> = text.split(':').collect();
    let opt_dur = |s: &str| -> Result<Option<i64>> {
        if s.is_empty() {
            Ok(None)
        } else {
            dur(s).map(Some)
        }
    };
    Ok(match parts.as_slice() {
        ["rising", ch] => Trigger::Rising {
            channel: ch.to_string(),
        },
        ["falling", ch] => Trigger::Falling {
            channel: ch.to_string(),
        },
        ["pulse", ch, level, min, max] => Trigger::PulseWidth {
            channel: ch.to_string(),
            level: match *level {
                "high" => true,
                "low" => false,
                other => bail!("pulse level is high or low, not {other}"),
            },
            min_ns: opt_dur(min)?,
            max_ns: opt_dur(max)?,
        },
        ["timeout", ch, idle] => Trigger::Timeout {
            channel: ch.to_string(),
            idle_ns: dur(idle)?,
        },
        ["pattern", spec] => Trigger::Pattern {
            levels: spec
                .split(',')
                .map(|kv| {
                    let (k, v) = kv
                        .split_once('=')
                        .ok_or_else(|| anyhow!("pattern term {kv} is not CHANNEL=0|1"))?;
                    let l = match v {
                        "1" | "high" => true,
                        "0" | "low" => false,
                        other => bail!("pattern level is 0 or 1, not {other}"),
                    };
                    Ok((k.to_string(), l))
                })
                .collect::<Result<_>>()?,
        },
        ["fault"] => Trigger::Fault { channel: None },
        ["fault", ch] => Trigger::Fault {
            channel: Some(ch.to_string()),
        },
        ["i2c-address", scl, sda, addr] => Trigger::Protocol {
            protocol: ProtocolTrigger::I2cAddress {
                scl: scl.to_string(),
                sda: sda.to_string(),
                address: parse_int(addr)? as u8,
                read: None,
                cfg: I2cConfig::default(),
            },
            history_events: 4_096,
        },
        ["uart-value", line, baud, value] => Trigger::Protocol {
            protocol: ProtocolTrigger::UartValue {
                line: line.to_string(),
                value: parse_int(value)? as u16,
                cfg: UartConfig {
                    baud: baud.parse()?,
                    ..Default::default()
                },
            },
            history_events: 4_096,
        },
        _ => bail!("unrecognised trigger {text}"),
    })
}

fn parse_int(s: &str) -> Result<u32> {
    Ok(match s.strip_prefix("0x") {
        Some(h) => u32::from_str_radix(h, 16)?,
        None => s.parse()?,
    })
}

pub fn trigger_cmd(cmd: TriggerCmd) -> Result<()> {
    let ev = load(&cmd.capture)?;
    let mut rc = RingCapture::new(
        parse_trigger(&cmd.on)?,
        RingConfig {
            pre_ns: dur(&cmd.pre)?,
            post_ns: dur(&cmd.post)?,
            max_events: cmd.max_events,
            mode: if cmd.continuous {
                CaptureMode::Continuous
            } else {
                CaptureMode::Single
            },
        },
    )?;
    let mut windows = Vec::new();
    for e in ev {
        windows.extend(rc.push(e)?);
    }
    windows.extend(rc.finish());
    for (i, w) in windows.iter().enumerate() {
        let mut rec = json!({
            "window": i,
            "trigger_ns": w.trigger_ns,
            "start_ns": w.start_ns,
            "end_ns": w.end_ns,
            "events": w.events.len(),
            "pre_truncated": w.pre_truncated,
            "post_truncated": w.post_truncated,
        });
        if let Some(out) = &cmd.output {
            let stem = out
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or_else(|| anyhow!("output needs a file name"))?;
            let ext = out
                .extension()
                .and_then(|s| s.to_str())
                .ok_or_else(|| anyhow!("output needs an extension"))?;
            let path = out.with_file_name(format!("{stem}-{i}.{ext}"));
            let r = export_capture(&path, &w.with_initial(), &ExportOptions::default())?;
            print_report(&r);
            rec["file"] = json!(path.display().to_string());
        }
        print_json(&json!(rec))?;
    }
    if rc.evicted() > 0 {
        eprintln!(
            "note: {} events left the {}-event ring",
            rc.evicted(),
            cmd.max_events
        );
    }
    Ok(())
}
