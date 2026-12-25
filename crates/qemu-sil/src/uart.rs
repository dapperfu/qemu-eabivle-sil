// e200 fork only. Not an upstream QEMU file.

//! Bit-bang UART on named TX and RX pads in virtual time.

use crate::cli::UartCmd;
use anyhow::{bail, Result};
use qsi_client::{Client, DigitalState, Hello};
use std::path::Path;

/// Nanoseconds per UART bit at `baud`.
pub fn bit_ns(baud: u32) -> Result<i64> {
    if baud == 0 {
        bail!("baud must be positive");
    }
    Ok(1_000_000_000i64 / i64::from(baud))
}

/// 8N1 frame bits: start 0, data LSB first, stop 1.
pub fn frame_bits(byte: u8) -> [u8; 10] {
    let mut bits = [1u8; 10];
    bits[0] = 0;
    for i in 0..8 {
        bits[1 + i] = (byte >> i) & 1;
    }
    bits[9] = 1;
    bits
}

pub(crate) async fn run(socket: &Path, cmd: UartCmd) -> Result<()> {
    match cmd {
        UartCmd::Send {
            tx,
            rx,
            baud,
            loopback,
            data,
            lockstep,
        } => {
            let mut client = connect(socket, lockstep).await?;
            for byte in data.bytes() {
                send_byte(&mut client, &tx, &rx, baud, loopback, byte).await?;
                println!("{byte}");
            }
        }
        UartCmd::Recv {
            tx,
            rx,
            baud,
            loopback,
            lockstep,
        } => {
            let mut client = connect(socket, lockstep).await?;
            if loopback {
                send_byte(&mut client, &tx, &rx, baud, true, b'A').await?;
            }
            let byte = recv_byte(&mut client, &rx, baud).await?;
            println!("{byte}");
        }
    }
    Ok(())
}

async fn connect(socket: &Path, lockstep: bool) -> Result<Client> {
    let hello = if lockstep {
        Hello::lockstep(1_000_000)
    } else {
        Hello::default()
    };
    let mut hello = hello;
    hello.map_hash = crate::map_hash();
    let mut client = crate::connect_client(socket).await?;
    client.hello(hello).await?;
    Ok(client)
}

async fn send_byte(
    client: &mut Client,
    tx: &str,
    rx: &str,
    baud: u32,
    loopback: bool,
    byte: u8,
) -> Result<()> {
    let width = bit_ns(baud)?;
    let probe = client.resolve(tx)?.id;
    let start = client.virtual_now(&probe).await?;
    for (i, bit) in frame_bits(byte).into_iter().enumerate() {
        let state = if bit == 1 {
            DigitalState::High
        } else {
            DigitalState::Low
        };
        client.set_digital(tx, state, None).await?;
        if loopback {
            client.set_digital(rx, state, None).await?;
        }
        let t = start + (i as i64 + 1) * width;
        client.wait_until(t, &probe).await?;
    }
    Ok(())
}

async fn recv_byte(client: &mut Client, rx: &str, baud: u32) -> Result<u8> {
    let width = bit_ns(baud)?;
    let probe = client.resolve(rx)?.id;
    // Wait for the start bit (low).
    loop {
        let obs = client.sample(rx).await?;
        if obs.value == "low" || obs.value == "0" {
            break;
        }
        let now = client.virtual_now(&probe).await?;
        client.wait_until(now + width / 4, &probe).await?;
    }
    let start = client.virtual_now(&probe).await?;
    client.wait_until(start + width + width / 2, &probe).await?;
    let mut byte = 0u8;
    for i in 0..8 {
        let obs = client.sample(rx).await?;
        if obs.value == "high" || obs.value == "1" {
            byte |= 1 << i;
        }
        if i < 7 {
            let now = client.virtual_now(&probe).await?;
            client.wait_until(now + width, &probe).await?;
        }
    }
    Ok(byte)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies: SRS102
    /// Verifies: STD102
    #[test]
    fn uart_8n1_frame_and_bit_time() {
        assert_eq!(bit_ns(9600).unwrap(), 104_166);
        assert_eq!(frame_bits(0xA5), [0, 1, 0, 1, 0, 0, 1, 0, 1, 1]);
    }
}
