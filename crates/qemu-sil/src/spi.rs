// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

//! `qemu-sil spi`: bit-bang transfers on SCK/MOSI/MISO/CS through the lab HAL.

use crate::i2c::{parse_hertz, parse_hex_bytes};
use anyhow::{bail, Result};
use clap::Subcommand;
use qsi_backend_sil::{SilBackend, SilConfig, SilSpi, SpiLines};
use qsi_client::Address;
use qsi_hal::{
    BitOrder, ChipSelectPolarity, LabBackend, Nanos, Signal, SignalName, SpiBus, SpiConfig,
    SpiEvent, SpiFault, SpiMode, When,
};
use qsi_protocol::parse_duration_ns;

/// `spi` subcommands.
#[derive(Debug, Subcommand)]
pub enum SpiCmd {
    /// Run one controller transfer on a chip select in lockstep.
    Transfer {
        #[arg(long)]
        sck: String,
        #[arg(long)]
        mosi: String,
        /// Optional MISO; omit to send only.
        #[arg(long)]
        miso: Option<String>,
        /// Chip-select signal (repeat for multi-CS buses; `--cs-index` picks one).
        #[arg(long = "cs", required = true)]
        cs: Vec<String>,
        /// Chip-select index into `--cs` (default 0).
        #[arg(long = "cs-index", default_value_t = 0)]
        cs_index: usize,
        /// Hex frames to send (`A5` or `A5,5A`); width is `--bits`.
        #[arg(long, default_value = "")]
        write: String,
        /// SPI mode 0..3.
        #[arg(long, default_value_t = 0)]
        mode: u8,
        #[arg(long, default_value = "1M")]
        freq: String,
        /// Bits per frame, 1..32.
        #[arg(long, default_value_t = 8)]
        bits: u8,
        /// `msb` or `lsb`.
        #[arg(long, default_value = "msb")]
        order: String,
        /// `low` (active-low) or `high`.
        #[arg(long = "cs-polarity", default_value = "low")]
        cs_polarity: String,
        #[arg(long, default_value = "1us")]
        quantum: String,
    },
    /// Inject a physical fault on a SPI line.
    Fault {
        #[arg(long)]
        sck: String,
        #[arg(long)]
        mosi: String,
        #[arg(long)]
        miso: Option<String>,
        #[arg(long = "cs", required = true)]
        cs: Vec<String>,
        /// `miso-stuck-high`, `miso-stuck-low`, `mosi-stuck-low`, `mosi-stuck-high`,
        /// `sck-stuck-low`, `sck-stuck-high`, `miso-open`.
        #[arg(long)]
        kind: String,
        #[arg(long, default_value = "0")]
        at: String,
        #[arg(long)]
        duration: Option<String>,
        #[arg(long, default_value = "1us")]
        quantum: String,
    },
}

/// Run a `spi` subcommand.
// Implements: SRS016
// Implements: SRS017
// Implements: SRS018
pub async fn run(socket: &Address, cmd: SpiCmd) -> Result<()> {
    match cmd {
        SpiCmd::Transfer {
            sck,
            mosi,
            miso,
            cs,
            cs_index,
            write,
            mode,
            freq,
            bits,
            order,
            cs_polarity,
            quantum,
        } => {
            transfer(
                socket,
                &sck,
                &mosi,
                miso.as_deref(),
                &cs,
                cs_index,
                &write,
                mode,
                &freq,
                bits,
                &order,
                &cs_polarity,
                &quantum,
            )
            .await
        }
        SpiCmd::Fault {
            sck,
            mosi,
            miso,
            cs,
            kind,
            at,
            duration,
            quantum,
        } => {
            fault(
                socket,
                &sck,
                &mosi,
                miso.as_deref(),
                &cs,
                &kind,
                &at,
                duration.as_deref(),
                &quantum,
            )
            .await
        }
    }
}

async fn connect(socket: &Address, quantum: &str) -> Result<SilBackend> {
    let q = parse_duration_ns(quantum).map_err(anyhow::Error::msg)?;
    if q < 1 {
        bail!("--quantum is at least 1 ns");
    }
    SilBackend::connect(crate::sil_config(SilConfig::lockstep(
        socket,
        Nanos::from_ns(q),
    )))
    .await
    .map_err(anyhow::Error::msg)
}

fn resolve(lab: &SilBackend, name: &str) -> Result<Signal> {
    lab.resolve(&SignalName::parse(name).map_err(anyhow::Error::msg)?)
        .map_err(anyhow::Error::msg)
}

async fn open_spi(
    lab: &mut SilBackend,
    sck: &str,
    mosi: &str,
    miso: Option<&str>,
    cs: &[String],
) -> Result<SilSpi> {
    if cs.is_empty() {
        bail!("at least one --cs is required");
    }
    let sck_sig = resolve(lab, sck)?;
    let mosi_sig = resolve(lab, mosi)?;
    let miso_sig = miso.map(|m| resolve(lab, m)).transpose()?;
    let cs_sigs: Vec<Signal> = cs.iter().map(|c| resolve(lab, c)).collect::<Result<_>>()?;
    let owner = lab.owner("qemu-sil-spi");
    let lines = SpiLines {
        sck: &sck_sig,
        mosi: &mosi_sig,
        miso: miso_sig.as_ref(),
        cs: &cs_sigs,
    };
    SilSpi::new(lab, &owner, lines)
        .await
        .map_err(anyhow::Error::msg)
}

#[allow(clippy::too_many_arguments)]
async fn transfer(
    socket: &Address,
    sck: &str,
    mosi: &str,
    miso: Option<&str>,
    cs: &[String],
    cs_index: usize,
    write: &str,
    mode: u8,
    freq: &str,
    bits: u8,
    order: &str,
    cs_polarity: &str,
    quantum: &str,
) -> Result<()> {
    if cs_index >= cs.len() {
        bail!("--cs-index {cs_index} is outside --cs (len {})", cs.len());
    }
    let frames = parse_frames(write, bits)?;
    if frames.is_empty() {
        bail!("give --write HEX frames");
    }
    let config = SpiConfig {
        mode: SpiMode::from_number(mode).map_err(anyhow::Error::msg)?,
        frequency: parse_hertz(freq)?,
        bits,
        order: parse_order(order)?,
        cs_polarity: parse_cs_polarity(cs_polarity)?,
    };
    config.validate().map_err(anyhow::Error::msg)?;
    let mut lab = connect(socket, quantum).await?;
    let mut bus = open_spi(&mut lab, sck, mosi, miso, cs).await?;
    let result = bus
        .transfer(&mut lab, cs_index, &config, &frames)
        .await
        .map_err(anyhow::Error::msg)?;
    println!(
        "spi cs={cs_index} mode={mode} bits={bits} start={} ns end={} ns",
        result.start.as_ns(),
        result.end.as_ns()
    );
    for (i, (tx, rx)) in frames.iter().zip(result.rx.iter()).enumerate() {
        println!("frame[{i}] mosi=0x{tx:x} miso=0x{rx:x}");
    }
    for ev in bus.observe(&mut lab) {
        print_event(&ev);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn fault(
    socket: &Address,
    sck: &str,
    mosi: &str,
    miso: Option<&str>,
    cs: &[String],
    kind: &str,
    at: &str,
    duration: Option<&str>,
    quantum: &str,
) -> Result<()> {
    let fault = parse_fault(kind)?;
    let at_ns = parse_duration_ns(at).map_err(anyhow::Error::msg)?;
    let duration_ns = duration
        .map(parse_duration_ns)
        .transpose()
        .map_err(anyhow::Error::msg)?;
    let mut lab = connect(socket, quantum).await?;
    let mut bus = open_spi(&mut lab, sck, mosi, miso, cs).await?;
    let when = When::At(
        lab.now()
            .after(Nanos::from_ns(at_ns))
            .map_err(anyhow::Error::msg)?,
    );
    bus.fault(&mut lab, fault, when, duration_ns.map(Nanos::from_ns))
        .await
        .map_err(anyhow::Error::msg)?;
    println!("spi fault {kind} at +{at_ns} ns");
    Ok(())
}

fn parse_frames(text: &str, bits: u8) -> Result<Vec<u32>> {
    let bytes = parse_hex_bytes(text)?;
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if bits <= 8 {
        return Ok(bytes.into_iter().map(u32::from).collect());
    }
    // Wider frames: pack consecutive bytes big-endian into each frame.
    let width = (bits as usize).div_ceil(8);
    if bytes.len() % width != 0 {
        bail!(
            "--write length {} is not a multiple of {width} bytes for --bits {bits}",
            bytes.len()
        );
    }
    let mut out = Vec::new();
    for chunk in bytes.chunks(width) {
        let mut v = 0u32;
        for b in chunk {
            v = (v << 8) | u32::from(*b);
        }
        out.push(v);
    }
    Ok(out)
}

fn parse_order(text: &str) -> Result<BitOrder> {
    Ok(match text.trim().to_ascii_lowercase().as_str() {
        "msb" | "msb-first" => BitOrder::MsbFirst,
        "lsb" | "lsb-first" => BitOrder::LsbFirst,
        other => bail!("--order is msb or lsb, not {other}"),
    })
}

fn parse_cs_polarity(text: &str) -> Result<ChipSelectPolarity> {
    Ok(match text.trim().to_ascii_lowercase().as_str() {
        "low" | "active-low" | "active_low" => ChipSelectPolarity::ActiveLow,
        "high" | "active-high" | "active_high" => ChipSelectPolarity::ActiveHigh,
        other => bail!("--cs-polarity is low or high, not {other}"),
    })
}

fn parse_fault(text: &str) -> Result<SpiFault> {
    Ok(match text.trim().to_ascii_lowercase().as_str() {
        "miso-stuck-high" | "miso_stuck_high" => SpiFault::MisoStuckHigh,
        "miso-stuck-low" | "miso_stuck_low" => SpiFault::MisoStuckLow,
        "mosi-stuck-low" | "mosi_stuck_low" => SpiFault::MosiStuckLow,
        "mosi-stuck-high" | "mosi_stuck_high" => SpiFault::MosiStuckHigh,
        "sck-stuck-low" | "sck_stuck_low" => SpiFault::SckStuckLow,
        "sck-stuck-high" | "sck_stuck_high" => SpiFault::SckStuckHigh,
        "miso-open" | "miso_open" => SpiFault::MisoOpen,
        other => bail!(
            "SPI fault is miso-stuck-high|miso-stuck-low|mosi-stuck-low|\
             mosi-stuck-high|sck-stuck-low|sck-stuck-high|miso-open, not {other}"
        ),
    })
}

fn print_event(ev: &SpiEvent) {
    match ev {
        SpiEvent::Frame { t, mosi, miso } => match miso {
            Some(m) => println!("event frame t={} mosi=0x{mosi:x} miso=0x{m:x}", t.as_ns()),
            None => println!("event frame t={} mosi=0x{mosi:x}", t.as_ns()),
        },
        other => println!("event {other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_pack_bytes() {
        assert_eq!(parse_frames("A5,5A", 8).unwrap(), vec![0xA5, 0x5A]);
        assert_eq!(parse_frames("12,34", 16).unwrap(), vec![0x1234]);
    }
}
