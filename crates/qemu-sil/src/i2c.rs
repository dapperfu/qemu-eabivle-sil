// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

//! `qemu-sil i2c`: bit-bang transfers on SDA/SCL through the lab HAL.

use anyhow::{bail, Context, Result};
use clap::Subcommand;
use qsi_backend_sil::{SilBackend, SilConfig, SilI2c};
use qsi_client::Address;
use qsi_hal::{
    Hertz, I2cAddress, I2cBus, I2cEvent, I2cFault, I2cOperation, I2cTiming, I2cTransfer,
    LabBackend, Nanos, SignalName, When,
};
use qsi_protocol::parse_duration_ns;

/// `i2c` subcommands.
#[derive(Debug, Subcommand)]
pub enum I2cCmd {
    /// Run one controller transfer (START, ops, STOP) in lockstep.
    Transfer {
        /// SDA signal (READY name: net:, pad:, conn:, …).
        #[arg(long)]
        sda: String,
        /// SCL signal.
        #[arg(long)]
        scl: String,
        /// 7-bit target address (0x48 or 72).
        #[arg(long)]
        addr: String,
        /// Bytes to write before any read (hex: `10,A7` or `0x10 0xa7`).
        #[arg(long, default_value = "")]
        write: String,
        /// Number of bytes to read after the write (repeated START).
        #[arg(long)]
        read: Option<usize>,
        /// SCL frequency: `100k`, `400kHz`, `100000`.
        #[arg(long, default_value = "100k")]
        freq: String,
        /// Clock-stretch timeout.
        #[arg(long, default_value = "1ms")]
        stretch: String,
        /// Lockstep quantum (must be below one quarter SCL period).
        #[arg(long, default_value = "1us")]
        quantum: String,
    },
    /// Inject a physical fault on SDA or SCL.
    Fault {
        #[arg(long)]
        sda: String,
        #[arg(long)]
        scl: String,
        /// `sda-stuck-low`, `sda-stuck-high`, `scl-stuck-low`, `scl-stuck-high`,
        /// `sda-open`, `scl-open`.
        #[arg(long)]
        kind: String,
        /// Delay from now before the fault activates.
        #[arg(long, default_value = "0")]
        at: String,
        /// How long the fault lasts; omit to leave it asserted.
        #[arg(long)]
        duration: Option<String>,
        #[arg(long, default_value = "100k")]
        freq: String,
        #[arg(long, default_value = "1ms")]
        stretch: String,
        #[arg(long, default_value = "1us")]
        quantum: String,
    },
}

/// Run an `i2c` subcommand.
// Implements: SRS013
pub async fn run(socket: &Address, cmd: I2cCmd) -> Result<()> {
    match cmd {
        I2cCmd::Transfer {
            sda,
            scl,
            addr,
            write,
            read,
            freq,
            stretch,
            quantum,
        } => {
            transfer(
                socket, &sda, &scl, &addr, &write, read, &freq, &stretch, &quantum,
            )
            .await
        }
        I2cCmd::Fault {
            sda,
            scl,
            kind,
            at,
            duration,
            freq,
            stretch,
            quantum,
        } => {
            fault(
                socket,
                &sda,
                &scl,
                &kind,
                &at,
                duration.as_deref(),
                &freq,
                &stretch,
                &quantum,
            )
            .await
        }
    }
}

async fn open_bus(
    socket: &Address,
    sda: &str,
    scl: &str,
    freq: &str,
    stretch: &str,
    quantum: &str,
) -> Result<(SilBackend, SilI2c)> {
    let q = parse_duration_ns(quantum).map_err(anyhow::Error::msg)?;
    if q < 1 {
        bail!("--quantum is at least 1 ns");
    }
    let mut lab = SilBackend::connect(crate::sil_config(SilConfig::lockstep(
        socket,
        Nanos::from_ns(q),
    )))
    .await
    .map_err(anyhow::Error::msg)?;
    let sda_sig = lab
        .resolve(&SignalName::parse(sda).map_err(anyhow::Error::msg)?)
        .map_err(anyhow::Error::msg)?;
    let scl_sig = lab
        .resolve(&SignalName::parse(scl).map_err(anyhow::Error::msg)?)
        .map_err(anyhow::Error::msg)?;
    let owner = lab.owner("qemu-sil-i2c");
    let timing = I2cTiming {
        frequency: parse_hertz(freq)?,
        stretch_timeout: Nanos::from_ns(parse_duration_ns(stretch).map_err(anyhow::Error::msg)?),
    };
    let bus = SilI2c::new(&mut lab, &owner, &sda_sig, &scl_sig, timing)
        .await
        .map_err(anyhow::Error::msg)?;
    Ok((lab, bus))
}

#[allow(clippy::too_many_arguments)]
async fn transfer(
    socket: &Address,
    sda: &str,
    scl: &str,
    addr: &str,
    write: &str,
    read: Option<usize>,
    freq: &str,
    stretch: &str,
    quantum: &str,
) -> Result<()> {
    let address = parse_addr(addr)?;
    let written = parse_hex_bytes(write)?;
    if written.is_empty() && read.is_none() {
        bail!("give --write BYTES and/or --read N");
    }
    let mut operations = Vec::new();
    if !written.is_empty() {
        operations.push(I2cOperation::Write(written));
    }
    if let Some(n) = read {
        if n == 0 {
            bail!("--read is at least 1");
        }
        operations.push(I2cOperation::Read(n));
    }
    let (mut lab, mut bus) = open_bus(socket, sda, scl, freq, stretch, quantum).await?;
    let result = bus
        .transfer(
            &mut lab,
            &I2cTransfer {
                address,
                operations,
            },
        )
        .await
        .map_err(anyhow::Error::msg)?;
    println!(
        "i2c addr=0x{:02x} start={} ns end={} ns",
        address.get(),
        result.start.as_ns(),
        result.end.as_ns()
    );
    for (i, chunk) in result.reads.iter().enumerate() {
        print!("read[{i}]");
        for b in chunk {
            print!(" {b:02x}");
        }
        println!();
    }
    for ev in bus.observe(&mut lab) {
        print_event(&ev);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn fault(
    socket: &Address,
    sda: &str,
    scl: &str,
    kind: &str,
    at: &str,
    duration: Option<&str>,
    freq: &str,
    stretch: &str,
    quantum: &str,
) -> Result<()> {
    let fault = parse_fault(kind)?;
    let at_ns = parse_duration_ns(at).map_err(anyhow::Error::msg)?;
    let duration_ns = duration
        .map(parse_duration_ns)
        .transpose()
        .map_err(anyhow::Error::msg)?;
    let (mut lab, mut bus) = open_bus(socket, sda, scl, freq, stretch, quantum).await?;
    let when = When::At(
        lab.now()
            .after(Nanos::from_ns(at_ns))
            .map_err(anyhow::Error::msg)?,
    );
    bus.fault(&mut lab, fault, when, duration_ns.map(Nanos::from_ns))
        .await
        .map_err(anyhow::Error::msg)?;
    println!("i2c fault {kind} at +{at_ns} ns");
    Ok(())
}

fn parse_addr(text: &str) -> Result<I2cAddress> {
    let v = parse_u8(text).with_context(|| format!("I2C address {text}"))?;
    I2cAddress::seven_bit(v).map_err(anyhow::Error::msg)
}

fn parse_fault(text: &str) -> Result<I2cFault> {
    Ok(match text.trim().to_ascii_lowercase().as_str() {
        "sda-stuck-low" | "sda_stuck_low" => I2cFault::SdaStuckLow,
        "sda-stuck-high" | "sda_stuck_high" => I2cFault::SdaStuckHigh,
        "scl-stuck-low" | "scl_stuck_low" => I2cFault::SclStuckLow,
        "scl-stuck-high" | "scl_stuck_high" => I2cFault::SclStuckHigh,
        "sda-open" | "sda_open" => I2cFault::SdaOpen,
        "scl-open" | "scl_open" => I2cFault::SclOpen,
        other => bail!(
            "I2C fault is sda-stuck-low|sda-stuck-high|scl-stuck-low|\
             scl-stuck-high|sda-open|scl-open, not {other}"
        ),
    })
}

fn print_event(ev: &I2cEvent) {
    match ev {
        I2cEvent::Start { t } => println!("event start t={}", t.as_ns()),
        I2cEvent::RepeatedStart { t } => println!("event repeated-start t={}", t.as_ns()),
        I2cEvent::Stop { t } => println!("event stop t={}", t.as_ns()),
        I2cEvent::Byte { t, value, ack } => {
            println!(
                "event byte t={} value=0x{value:02x} {}",
                t.as_ns(),
                if *ack { "ack" } else { "nack" }
            );
        }
        other => println!("event {other:?}"),
    }
}

/// Parse `100k`, `400kHz`, `100000` into hertz.
pub(crate) fn parse_hertz(text: &str) -> Result<Hertz> {
    let t = text.trim().to_ascii_lowercase();
    let t = t.strip_suffix("hz").unwrap_or(&t);
    let (digits, scale) = if let Some(d) = t.strip_suffix('k') {
        (d, 1_000u64)
    } else if let Some(d) = t.strip_suffix('m') {
        (d, 1_000_000u64)
    } else {
        (t, 1u64)
    };
    let n: u64 = digits
        .trim()
        .parse()
        .with_context(|| format!("frequency {text}"))?;
    Ok(Hertz(n.checked_mul(scale).context("frequency overflow")?))
}

/// Parse comma- or whitespace-separated hex bytes (`10,A7` or `0x10 0xa7`).
pub(crate) fn parse_hex_bytes(text: &str) -> Result<Vec<u8>> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for part in text.split(|c: char| c == ',' || c.is_whitespace()) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        out.push(parse_hex_u8(part)?);
    }
    Ok(out)
}

fn parse_hex_u8(text: &str) -> Result<u8> {
    let t = text.trim();
    let hex = t
        .strip_prefix("0x")
        .or_else(|| t.strip_prefix("0X"))
        .unwrap_or(t);
    u8::from_str_radix(hex, 16).with_context(|| format!("hex byte {text}"))
}

fn parse_u8(text: &str) -> Result<u8> {
    let t = text.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u8::from_str_radix(hex, 16).with_context(|| format!("byte {text}"))
    } else {
        t.parse::<u8>().with_context(|| format!("byte {text}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hertz_suffixes() {
        assert_eq!(parse_hertz("100k").unwrap().0, 100_000);
        assert_eq!(parse_hertz("400kHz").unwrap().0, 400_000);
        assert_eq!(parse_hertz("100000").unwrap().0, 100_000);
    }

    // Verifies: STD013 (parse path only; NACK behaviour is in qsi-backend-sil)
    #[test]
    fn hex_bytes() {
        assert_eq!(parse_hex_bytes("10,A7").unwrap(), vec![0x10, 0xA7]);
        assert_eq!(parse_hex_bytes("0x10 0xa7").unwrap(), vec![0x10, 0xA7]);
        assert!(parse_hex_bytes("").unwrap().is_empty());
    }
}
