// e200 fork only. Not an upstream QEMU file.

//! The host side of the encoder: one raw SocketCAN socket bound to a Linux
//! CAN interface (`can0`, `vcan0`).
//!
//! One socket both reads and writes. Linux does not return a socket's own
//! frames to it, so frames the encoder writes do not come back as frames
//! to encode again.

use crate::bridge::FramePort;
use crate::frame::{CanFrame, CanId};
use socketcan::{
    CanFrame as HostFrame, CanSocket, EmbeddedFrame, ExtendedId, Id, Socket, StandardId,
};
use std::io::ErrorKind;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, TryRecvError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;
use tracing::warn;

/// Frames buffered between the interface and the virtual bus.
const QUEUE: usize = 1024;
const POLL: Duration = Duration::from_millis(100);

pub struct SocketCanPort {
    interface: String,
    socket: Arc<CanSocket>,
    frames: Receiver<CanFrame>,
    stop: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
}

fn from_host(frame: &HostFrame) -> Option<CanFrame> {
    let id = match frame.id() {
        Id::Standard(id) => CanId::Standard(id.as_raw()),
        Id::Extended(id) => CanId::Extended(id.as_raw()),
    };
    match frame {
        HostFrame::Data(_) => CanFrame::data(id, frame.data()).ok(),
        HostFrame::Remote(_) => CanFrame::remote(id, frame.dlc().min(8) as u8).ok(),
        HostFrame::Error(_) => None,
    }
}

fn to_host(frame: &CanFrame) -> Option<HostFrame> {
    let id: Id = match frame.id {
        CanId::Standard(id) => StandardId::new(id)?.into(),
        CanId::Extended(id) => ExtendedId::new(id)?.into(),
    };
    if frame.rtr {
        HostFrame::new_remote(id, usize::from(frame.dlc.min(8)))
    } else {
        HostFrame::new(id, frame.payload())
    }
}

impl SocketCanPort {
    /// Bind `interface`. The interface must exist and be up; this does not
    /// create it or set its bit rate.
    pub fn open(interface: &str) -> std::io::Result<Self> {
        let socket = Arc::new(CanSocket::open(interface)?);
        socket.set_read_timeout(POLL)?;
        let (sender, frames) = sync_channel(QUEUE);
        let stop = Arc::new(AtomicBool::new(false));
        let reader = {
            let socket = Arc::clone(&socket);
            let stop = Arc::clone(&stop);
            let interface = interface.to_string();
            std::thread::Builder::new()
                .name(format!("qsi-can-{interface}"))
                .spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        match socket.read_frame() {
                            Ok(frame) => {
                                let Some(frame) = from_host(&frame) else {
                                    continue;
                                };
                                /* Blocks when the bus is slower than the
                                 * interface: back-pressure, not loss. */
                                if sender.send(frame).is_err() {
                                    break;
                                }
                            }
                            Err(e)
                                if matches!(
                                    e.kind(),
                                    ErrorKind::WouldBlock
                                        | ErrorKind::TimedOut
                                        | ErrorKind::Interrupted
                                ) => {}
                            Err(e) => {
                                warn!(%interface, error = %e, "SocketCAN read failed");
                                break;
                            }
                        }
                    }
                })?
        };
        Ok(Self {
            interface: interface.to_string(),
            socket,
            frames,
            stop,
            reader: Some(reader),
        })
    }

    pub fn interface(&self) -> &str {
        &self.interface
    }
}

impl FramePort for SocketCanPort {
    fn try_recv(&mut self) -> Result<Option<CanFrame>, String> {
        match self.frames.try_recv() {
            Ok(frame) => Ok(Some(frame)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => {
                Err(format!("{} stopped delivering frames", self.interface))
            }
        }
    }

    fn send(&mut self, frame: &CanFrame) -> Result<(), String> {
        let host = to_host(frame).ok_or_else(|| format!("{frame} does not fit SocketCAN"))?;
        self.socket
            .write_frame(&host)
            .map_err(|e| format!("{}: {e}", self.interface))
    }
}

impl Drop for SocketCanPort {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        /* Unblock a reader waiting on a full queue. */
        while self.frames.try_recv().is_ok() {}
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_convert_both_ways() {
        for text in [
            "123#DEADBEEF",
            "18FF0001#0102030405060708",
            "7FF#",
            "123#R2",
        ] {
            let frame = CanFrame::parse(text).unwrap();
            let host = to_host(&frame).unwrap();
            assert_eq!(from_host(&host), Some(frame), "{text}");
        }
    }

    /// Needs `ip link add dev vcan0 type vcan && ip link set vcan0 up`.
    #[test]
    fn vcan0_carries_frames_between_the_port_and_another_socket() {
        let Ok(mut port) = SocketCanPort::open("vcan0") else {
            eprintln!("skipped: no vcan0 interface");
            return;
        };
        let peer = CanSocket::open("vcan0").unwrap();
        peer.set_read_timeout(Duration::from_secs(2)).unwrap();

        let out = CanFrame::parse("321#CAFE").unwrap();
        port.send(&out).unwrap();
        assert_eq!(from_host(&peer.read_frame().unwrap()), Some(out));

        let back = CanFrame::parse("1ABCDEF0#0102").unwrap();
        peer.write_frame(&to_host(&back).unwrap()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let got = loop {
            if let Some(frame) = port.try_recv().unwrap() {
                break Some(frame);
            }
            if std::time::Instant::now() > deadline {
                break None;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        /* Only the peer's frame arrives: the port's own frame does not. */
        assert_eq!(got, Some(back));
    }
}
