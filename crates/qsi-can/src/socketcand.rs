// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

//! The host side of the encoder where there is no SocketCAN: an interface
//! behind a socketcand server.
//!
//! On Windows that server is `vcan-gateway` of the vcan-rs project, which
//! QEMU's `canbusN=INTERFACE` uses as well. socketcand carries CAN as text:
//! the server greets with `< hi >`, answers `< open BUS >` and `< rawmode >`
//! with `< ok >`, and then `< send ID LEN B0 B1 .. >` and
//! `< frame ID SECONDS.MICROS B0B1.. >` are the frames.
//!
//! The server does not return a connection's own frames to it. It never
//! delivers remote frames, for which the protocol has no text; they pass from
//! the controller to the interface only.

use crate::bridge::FramePort;
use crate::frame::{CanFrame, CanId};
use std::io::{BufRead, BufReader, Error, ErrorKind, Read, Result, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::mpsc::{sync_channel, Receiver, TryRecvError};
use std::thread::JoinHandle;
use std::time::Duration;

/// vcan-gateway; the socketcand daemon of Linux has port 29536.
const GATEWAY: ([u8; 4], u16) = ([127, 0, 0, 1], 29537);
/// The broker of vcan-rs, which knows the state of the interfaces.
const BROKER: ([u8; 4], u16) = ([127, 0, 0, 1], 29536);
/// For the connection, and for each answer while opening.
const TIMEOUT: Duration = Duration::from_secs(2);
/// Frames buffered between the interface and the virtual bus.
const QUEUE: usize = 1024;
/// The longest element; a received CAN FD frame has about 180 characters.
const MAX_ELEMENT: usize = 1024;

/// The state bit that marks a remote frame in an identifier.
const REMOTE: u32 = 1 << 30;

pub struct SocketcandPort {
    interface: String,
    stream: TcpStream,
    /// The last item is why there are no more.
    frames: Receiver<std::result::Result<CanFrame, String>>,
    reader: Option<JoinHandle<()>>,
}

/// Splits the stream into the texts inside `< .. >`.
struct Elements {
    stream: TcpStream,
    buffer: Vec<u8>,
}

impl Elements {
    /// The next element; `None` when the server closed the connection.
    fn next(&mut self) -> Result<Option<String>> {
        loop {
            if let Some(end) = self.buffer.iter().position(|&b| b == b'>') {
                let element: Vec<u8> = self.buffer.drain(..=end).collect();
                let start = element
                    .iter()
                    .position(|&b| b == b'<')
                    .map_or(end, |i| i + 1);
                let text = String::from_utf8_lossy(&element[start..end]);
                return Ok(Some(text.trim().to_string()));
            }
            if self.buffer.len() > MAX_ELEMENT {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "the server does not speak socketcand",
                ));
            }
            let mut chunk = [0u8; 4096];
            match self.stream.read(&mut chunk) {
                Ok(0) => return Ok(None),
                Ok(n) => self.buffer.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    fn expect(&mut self, answer: &str, interface: &str) -> Result<()> {
        match self.next()? {
            Some(text) if text == answer => Ok(()),
            Some(text) => Err(Error::other(format!(
                "the server answered \"{text}\" for CAN interface {interface}"
            ))),
            None => Err(Error::new(
                ErrorKind::ConnectionAborted,
                format!("the server closed the connection for CAN interface {interface}"),
            )),
        }
    }
}

/// `frame ID SECONDS.MICROS DATA`. `None` for any other element, CAN FD
/// frames (`fdframe`) among them.
fn parse(text: &str) -> Option<CanFrame> {
    let mut words = text.split_ascii_whitespace();
    if words.next()? != "frame" {
        return None;
    }
    let id = words.next()?;
    words.next()?; // the time on the host
    let data: String = words.collect();
    // As in candump, 8 digits make the identifier extended.
    CanFrame::parse(&format!("{id}#{data}"))
        .ok()
        .filter(|frame| !frame.rtr)
}

fn command(frame: &CanFrame) -> String {
    let id = match (frame.id, frame.rtr) {
        (CanId::Standard(id), false) => format!("{id:03X}"),
        (CanId::Extended(id), false) => format!("{id:08X}"),
        // 8 digits would make it extended.
        (CanId::Standard(id), true) => format!("{:016X}", u32::from(id) | REMOTE),
        (CanId::Extended(id), true) => format!("{:08X}", id | REMOTE),
    };
    let mut text = format!("< send {id} {} ", frame.dlc.min(8));
    for byte in frame.payload() {
        text.push_str(&format!("{byte:02X} "));
    }
    text.push('>');
    text
}

fn connect(server: SocketAddr) -> Result<TcpStream> {
    let stream = TcpStream::connect_timeout(&server, TIMEOUT)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    Ok(stream)
}

/// Refuse an interface that the broker says is stopped. The gateway opens it
/// all the same, and its frames are lost. A broker that cannot be asked is no
/// error: the gateway has the last word.
fn check_active(broker: SocketAddr, interface: &str) -> Result<()> {
    let ask = || -> Result<String> {
        let mut stream = connect(broker)?;
        stream.write_all(b"{\"version\":1,\"command\":\"status\"}\n")?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line)?;
        Ok(line)
    };
    let Ok(line) = ask() else {
        return Ok(());
    };
    let status: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
    let state = status["result"]["interfaces"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|i| i["name"] == interface)
        .and_then(|i| i["state"].as_str());
    match state {
        None | Some("active") => Ok(()),
        Some(state) => Err(Error::new(
            ErrorKind::NetworkDown,
            format!(
                "CAN interface {interface} is {state} in vcan-rs; start it with: \
                 vcanctl start {interface}"
            ),
        )),
    }
}

// Implements: SRS112
impl SocketcandPort {
    /// Join `interface` of vcan-rs. It must exist and be started; this does
    /// not create it or set its bit rate.
    pub fn open(interface: &str) -> Result<Self> {
        check_active(BROKER.into(), interface)?;
        Self::open_at(GATEWAY.into(), interface).map_err(|e| match e.kind() {
            ErrorKind::ConnectionRefused | ErrorKind::TimedOut => Error::new(
                e.kind(),
                format!("vcan-gateway of vcan-rs does not answer: {e}; is it running?"),
            ),
            _ => e,
        })
    }

    /// Join `interface` of the socketcand server at `server`.
    pub fn open_at(server: SocketAddr, interface: &str) -> Result<Self> {
        if interface.is_empty()
            || interface.contains(|c: char| c.is_whitespace() || "<>".contains(c))
        {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!("{interface:?} is not the name of a CAN interface"),
            ));
        }
        let mut stream = connect(server)?;
        let mut elements = Elements {
            stream: stream.try_clone()?,
            buffer: Vec::new(),
        };
        elements.expect("hi", interface)?;
        for text in [format!("< open {interface} >"), "< rawmode >".into()] {
            stream.write_all(text.as_bytes())?;
            elements.expect("ok", interface)?;
        }
        // From here a quiet bus is no error. Drop ends the read. On Windows
        // the timeout belongs to the handle, not to the socket.
        elements.stream.set_read_timeout(None)?;

        let (sender, frames) = sync_channel(QUEUE);
        let reader = std::thread::Builder::new()
            .name(format!("qsi-can-{interface}"))
            .spawn(move || loop {
                let item = match elements.next() {
                    Ok(Some(text)) => match parse(&text) {
                        Some(frame) => Ok(frame),
                        None => continue,
                    },
                    Ok(None) => Err("the socketcand server closed the connection".to_string()),
                    Err(e) => Err(format!(
                        "the connection to the socketcand server ended: {e}"
                    )),
                };
                let last = item.is_err();
                // Blocks when the bus is slower than the interface.
                if sender.send(item).is_err() || last {
                    break;
                }
            })?;
        Ok(Self {
            interface: interface.to_string(),
            stream,
            frames,
            reader: Some(reader),
        })
    }

    pub fn interface(&self) -> &str {
        &self.interface
    }
}

impl FramePort for SocketcandPort {
    fn try_recv(&mut self) -> std::result::Result<Option<CanFrame>, String> {
        match self.frames.try_recv() {
            Ok(Ok(frame)) => Ok(Some(frame)),
            Ok(Err(e)) => Err(format!("{}: {e}", self.interface)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => {
                Err(format!("{}: no longer connected", self.interface))
            }
        }
    }

    fn send(&mut self, frame: &CanFrame) -> std::result::Result<(), String> {
        self.stream
            .write_all(command(frame).as_bytes())
            .map_err(|e| format!("{}: {e}", self.interface))
    }
}

impl Drop for SocketcandPort {
    fn drop(&mut self) {
        // Fails only when the connection is gone already.
        let _ = self.stream.shutdown(Shutdown::Both);
        if let Some(reader) = self.reader.take() {
            // It may wait on a full queue.
            while !reader.is_finished() {
                while self.frames.try_recv().is_ok() {}
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = reader.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::time::Instant;

    fn frame(text: &str) -> CanFrame {
        CanFrame::parse(text).unwrap()
    }

    fn listen() -> (TcpListener, SocketAddr) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        (listener, address)
    }

    fn hear(stream: &mut TcpStream, want: &str) {
        let mut got = vec![0; want.len()];
        stream.read_exact(&mut got).unwrap();
        assert_eq!(String::from_utf8_lossy(&got), want);
    }

    /// The server's side of opening `interface`. It reads every command: a
    /// socket closed with unread input resets the connection, and the peer
    /// loses what it has not read yet.
    fn accept(listener: &TcpListener, interface: &str) -> TcpStream {
        let (mut s, _) = listener.accept().unwrap();
        s.write_all(b"< hi >").unwrap();
        hear(&mut s, &format!("< open {interface} >"));
        s.write_all(b"< ok >").unwrap();
        hear(&mut s, "< rawmode >");
        s.write_all(b"< ok >").unwrap();
        s
    }

    fn receive(port: &mut SocketcandPort) -> std::result::Result<CanFrame, String> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(frame) = port.try_recv()? {
                return Ok(frame);
            }
            assert!(Instant::now() < deadline, "no frame");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    // Verifies: SRS112
    // Verifies: STD112
    #[test]
    fn frames_cross_both_ways() {
        let (listener, address) = listen();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            s.write_all(b"< hi >").unwrap();
            hear(&mut s, "< open vcan3 >");
            s.write_all(b"< ok >").unwrap();
            hear(&mut s, "< rawmode >");
            // Frames may follow the answer at once, and arrive in pieces.
            s.write_all(b"< ok >< frame 123 23.424242 DEADBEEF >< echo >< fra")
                .unwrap();
            s.write_all(b"me 1ABCDEF0 1.000000 01 02 >< fdframe 7 01 1.0 00 >")
                .unwrap();
            s.write_all(b"< frame 00000001 1.000000  >").unwrap();
            hear(
                &mut s,
                "< send 005 0 >< send 7E1 8 11 22 33 44 55 66 77 88 >\
                 < send 00000123 2 01 FF >",
            );
        });
        let mut port = SocketcandPort::open_at(address, "vcan3").unwrap();
        for text in ["123#DEADBEEF", "1ABCDEF0#0102", "00000001#"] {
            assert_eq!(receive(&mut port), Ok(frame(text)));
        }
        for text in ["005#", "7E1#1122334455667788", "00000123#01FF"] {
            port.send(&frame(text)).unwrap();
        }
        server.join().unwrap();
        assert!(receive(&mut port).unwrap_err().contains("vcan3"));
    }

    #[test]
    fn remote_frames_carry_the_flag_of_socketcan() {
        assert_eq!(command(&frame("123#R4")), "< send 0000000040000123 4 >");
        assert_eq!(command(&frame("00000123#R4")), "< send 40000123 4 >");
    }

    #[test]
    fn a_refused_interface_is_named() {
        let (listener, address) = listen();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            s.write_all(b"< hi >").unwrap();
            hear(&mut s, "< open vcan9 >");
            s.write_all(b"< error no such bus >").unwrap();
        });
        let error = SocketcandPort::open_at(address, "vcan9").err().unwrap();
        assert!(error.to_string().contains("vcan9"), "{error}");
        server.join().unwrap();
        assert!(SocketcandPort::open_at(address, "a >< b").is_err());
    }

    #[test]
    fn a_stopped_interface_is_refused() {
        let (listener, address) = listen();
        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let (mut s, _) = listener.accept().unwrap();
                hear(&mut s, "{\"version\":1,\"command\":\"status\"}\n");
                s.write_all(
                    b"{\"version\":1,\"ok\":true,\"result\":{\"interfaces\":[\
                      {\"name\":\"can0\",\"state\":\"down\"},\
                      {\"name\":\"vcan0\",\"state\":\"active\"}]}}\n",
                )
                .unwrap();
            }
        });
        let error = check_active(address, "can0").unwrap_err().to_string();
        assert!(error.contains("vcanctl start can0"), "{error}");
        check_active(address, "vcan0").unwrap();
        // The gateway says what is wrong with an unknown one.
        check_active(address, "vcan9").unwrap();
        server.join().unwrap();
    }

    #[test]
    fn dropping_a_port_with_a_full_queue_ends() {
        let (listener, address) = listen();
        let server = std::thread::spawn(move || {
            let mut s = accept(&listener, "vcan0");
            for _ in 0..3 * QUEUE {
                if s.write_all(b"< frame 123 1.000000 00 >").is_err() {
                    break;
                }
            }
        });
        let mut port = SocketcandPort::open_at(address, "vcan0").unwrap();
        receive(&mut port).unwrap();
        drop(port);
        server.join().unwrap();
    }

    #[test]
    fn a_quiet_bus_is_no_error() {
        let (listener, address) = listen();
        let server = std::thread::spawn(move || {
            let mut s = accept(&listener, "vcan0");
            std::thread::sleep(TIMEOUT + Duration::from_millis(500));
            s.write_all(b"< frame 123 1.000000 00 >").unwrap();
            s
        });
        let mut port = SocketcandPort::open_at(address, "vcan0").unwrap();
        assert_eq!(receive(&mut port), Ok(frame("123#00")));
        drop(server.join().unwrap());
    }
}
