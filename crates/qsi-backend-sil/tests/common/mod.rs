// e200 fork only. Not an upstream QEMU file.

//! A fake e200-sil-bridge for simulated-peer tests.
//!
//! It is a test peer, not an implementation of the board: it speaks
//! enough of protocol v2 (HELLO, DRIVE, SAMPLE, FAULT, WAVE square,
//! CONTINUE, RESET) on a real Unix socket, keeps virtual time that only
//! moves on CONTINUE, applies timed requests in (t, seq) order, resolves
//! nets from strong drivers, analog drives and pull-ups, and emits
//! OBSERVE for every change. Optional peers (an I2C target, an SPI
//! device) react to net levels the way parts on the board would.

// Each integration test binary uses a different subset of this module.
#![allow(dead_code)]

use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::task::JoinHandle;

pub const IO_UV: i64 = 3_300_000;

/// Something on the board that drives nets in reaction to levels.
pub trait Peer: Send {
    /// Levels of every net after a change; returns this peer's drives:
    /// `Some(level)` to drive, `None` to let go.
    fn react(&mut self, levels: &BTreeMap<String, Option<bool>>) -> Vec<(String, Option<bool>)>;
}

#[derive(Clone, Debug)]
enum Src {
    Strong(bool),
    Weak(bool),
    Analog(i64),
}

#[derive(Clone, Debug)]
struct Net {
    pad: Option<String>,
    pull_up: bool,
    harness: Option<Src>,
    peers: BTreeMap<usize, bool>,
    fault: Option<String>,
    value: String,
    uv: Option<i64>,
}

#[derive(Clone, Debug)]
enum Deferred {
    Drive(String, Option<Src>),
    Fault(String, Option<String>),
}

struct Board {
    nets: BTreeMap<String, Net>,
    order: Vec<String>,
    conns: Vec<(String, String, String)>,
    peers: Vec<Box<dyn Peer>>,
    now: i64,
    out_seq: i64,
    quantum: i64,
    lockstep: bool,
    sync_seq: i64,
    boundary: i64,
    deferred: Vec<(i64, i64, Deferred)>,
    out: Vec<String>,
}

/// Nets of the fake board: (net, pad, pull-up).
const NETS: &[(&str, Option<&str>, bool)] = &[
    ("PA3", Some("PA3"), false),
    ("PB3", Some("PB3"), false),
    ("SDA", Some("PD0"), true),
    ("SCL", Some("PD1"), true),
    ("SCK", Some("PE0"), false),
    ("MOSI", Some("PE1"), false),
    ("MISO", Some("PE2"), false),
    ("CS0", Some("PE3"), true),
    ("PWM", Some("PF0"), false),
    ("PF12", Some("PF12"), false),
    ("PC11", Some("PC11"), false),
    ("VDD", None, false),
];

impl Board {
    fn new(peers: Vec<Box<dyn Peer>>) -> Self {
        let mut nets = BTreeMap::new();
        let mut order = Vec::new();
        for (name, pad, pull) in NETS {
            order.push(name.to_string());
            nets.insert(
                name.to_string(),
                Net {
                    pad: pad.map(str::to_string),
                    pull_up: *pull,
                    harness: None,
                    peers: BTreeMap::new(),
                    fault: None,
                    value: String::new(),
                    uv: None,
                },
            );
        }
        let mut board = Self {
            nets,
            order,
            conns: vec![
                ("J1-2".into(), "signal".into(), "PA3".into()),
                ("J1-4".into(), "signal".into(), "PA3".into()),
                ("J3-7".into(), "power".into(), "VDD".into()),
            ],
            peers,
            now: 0,
            out_seq: 0,
            quantum: 1_000_000,
            lockstep: false,
            sync_seq: -1,
            boundary: 0,
            deferred: Vec::new(),
            out: Vec::new(),
        };
        for name in board.order.clone() {
            let (v, uv) = board.resolve(&name);
            let net = board.nets.get_mut(&name).unwrap();
            net.value = v;
            net.uv = uv;
        }
        board.settle("reset");
        board.out.clear();
        board
    }

    fn resolve(&self, name: &str) -> (String, Option<i64>) {
        let net = &self.nets[name];
        let lvl = |b: bool| {
            (
                if b { "high" } else { "low" }.to_string(),
                Some(if b { IO_UV } else { 0 }),
            )
        };
        match net.fault.as_deref() {
            Some("stuck_low") | Some("short_gnd") => return lvl(false),
            Some("stuck_high") | Some("short_supply") => return lvl(true),
            _ => {}
        }
        let mut strong: Vec<bool> = net.peers.values().copied().collect();
        if let Some(Src::Strong(b)) = net.harness {
            strong.push(b);
        }
        if let Some(first) = strong.first() {
            if strong.iter().all(|b| b == first) {
                return lvl(*first);
            }
            return ("conflict".into(), None);
        }
        match net.harness {
            Some(Src::Analog(uv)) => {
                let v = if uv * 100 < IO_UV * 35 {
                    "low"
                } else if uv * 100 > IO_UV * 65 {
                    "high"
                } else {
                    "between"
                };
                (v.into(), Some(uv))
            }
            Some(Src::Weak(b)) => lvl(b),
            _ if net.pull_up => lvl(true),
            _ => ("float".into(), None),
        }
    }

    fn levels(&self) -> BTreeMap<String, Option<bool>> {
        self.nets
            .iter()
            .map(|(k, n)| {
                let l = match n.value.as_str() {
                    "high" => Some(true),
                    "low" => Some(false),
                    _ => None,
                };
                (k.clone(), l)
            })
            .collect()
    }

    fn header(&mut self, kind: &str) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("v".into(), json!(2));
        m.insert("type".into(), json!(kind));
        m.insert("seq".into(), json!(self.out_seq));
        m.insert("t".into(), json!(self.now));
        self.out_seq += 1;
        m
    }

    fn emit(&mut self, m: Map<String, Value>) {
        self.out.push(Value::Object(m).to_string());
    }

    fn net_fields(&self, name: &str, m: &mut Map<String, Value>) {
        let net = &self.nets[name];
        m.insert("net".into(), json!(name));
        m.insert("value".into(), json!(net.value));
        m.insert("uv".into(), json!(net.uv));
        m.insert("conns".into(), json!([]));
        if let Some(pad) = &net.pad {
            m.insert("pad".into(), json!(pad));
            m.insert("function".into(), json!("GPIO"));
            m.insert("direction".into(), json!("in"));
        }
        if let Some(f) = &net.fault {
            m.insert("fault".into(), json!(f));
        }
    }

    /// Re-resolve every net, let peers react until nothing changes, and
    /// emit an OBSERVE per change.
    fn settle(&mut self, cause: &str) {
        for _ in 0..32 {
            let mut changed = false;
            for name in self.order.clone() {
                let (v, uv) = self.resolve(&name);
                let net = self.nets.get_mut(&name).unwrap();
                if net.value != v || net.uv != uv {
                    net.value = v;
                    net.uv = uv;
                    changed = true;
                    let mut m = self.header("OBSERVE");
                    m.insert("id".into(), json!(format!("net:{name}")));
                    self.net_fields(&name, &mut m);
                    m.insert("cause".into(), json!(cause));
                    self.emit(m);
                }
            }
            let levels = self.levels();
            let mut peer_changed = false;
            for i in 0..self.peers.len() {
                for (net, drive) in self.peers[i].react(&levels) {
                    let n = self.nets.get_mut(&net).unwrap();
                    let before = n.peers.get(&i).copied();
                    match drive {
                        Some(b) => n.peers.insert(i, b),
                        None => n.peers.remove(&i),
                    };
                    peer_changed |= before != drive;
                }
            }
            if !changed && !peer_changed {
                return;
            }
        }
        panic!("fake board did not settle");
    }

    fn net_of(&self, id: &str) -> Option<String> {
        if let Some(n) = id.strip_prefix("net:") {
            return self.nets.contains_key(n).then(|| n.to_string());
        }
        if let Some(c) = self.conns.iter().find(|c| c.0 == id) {
            return Some(c.2.clone());
        }
        match id {
            "part:SW1" => Some("PF12".into()),
            "led:D7-red" => Some("PC11".into()),
            _ => self
                .nets
                .iter()
                .find(|(_, n)| n.pad.as_deref() == id.strip_prefix("pad:"))
                .map(|(k, _)| k.clone()),
        }
    }

    fn reply(&mut self, kind: &str, seq: i64) -> Map<String, Value> {
        let mut m = self.header(kind);
        m.insert("ref".into(), json!(seq));
        m
    }

    fn error(&mut self, seq: i64, code: &str, message: &str) {
        let mut m = self.reply("ERROR", seq);
        m.insert("code".into(), json!(code));
        m.insert("message".into(), json!(message));
        m.insert("rejected".into(), json!(1));
        self.emit(m);
    }

    fn apply(&mut self, d: Deferred) {
        match d {
            Deferred::Drive(net, src) => self.nets.get_mut(&net).unwrap().harness = src,
            Deferred::Fault(net, f) => self.nets.get_mut(&net).unwrap().fault = f,
        }
        self.settle("harness");
    }

    /// Apply now, or defer; ACK either way.
    fn timed(&mut self, req: &Value, seq: i64, d: Deferred) {
        match req.get("t").and_then(Value::as_i64) {
            Some(t) if t < self.now => self.error(seq, "late", "t is before now"),
            Some(t) if t > self.now => {
                self.deferred.push((t, seq, d));
                let mut m = self.reply("ACK", seq);
                m.insert("scheduled".into(), json!(true));
                self.emit(m);
            }
            _ => {
                self.apply(d);
                let m = self.reply("ACK", seq);
                self.emit(m);
            }
        }
    }

    fn ready(&mut self, seq: i64) {
        let mut m = self.reply("READY", seq);
        let pads: Vec<Value> = self
            .order
            .iter()
            .filter_map(|n| {
                self.nets[n]
                    .pad
                    .as_ref()
                    .map(|p| json!({"pad": p, "net": n, "lqfp": 100 + self.order.iter().position(|x| x == n).unwrap()}))
            })
            .collect();
        let fields = json!({
            "session": "fake", "soc": "MPC5744P", "machine": "devkit-mpc5744p",
            "board": "FAKE-BOARD", "rev": "T1", "source": "test fixture",
            "map_hash": "0000000000000000", "codec": "json-lines",
            "mode": if self.lockstep { "lockstep" } else { "free" },
            "quantum_ns": self.quantum, "strict": false, "observe": "events",
            "on_disconnect": "release",
            "timebase": {"unit": "ns", "clock": "virtual", "icount": true},
            "io_mv": IO_UV / 1000, "max_line": 65536, "max_deferred": 4096,
            "features": ["drive", "sample", "fault", "reset", "lockstep", "free",
                         "edge_batch", "diag", "wave", "on_disconnect", "pads"],
            "unsupported": [{"type": "PWM_CONFIG", "reason": "no timer PWM output model"}],
            "conns": self.conns.iter().map(|c| json!({"id": c.0, "role": c.1, "net": c.2})).collect::<Vec<_>>(),
            "nets": self.order,
            "parts": [
                {"id": "part:SW1", "kind": "button", "net": "PF12"},
                {"id": "led:D7-red", "kind": "led", "net": "PC11", "color": "red"}
            ],
            "pads": pads,
        });
        for (k, v) in fields.as_object().unwrap() {
            m.insert(k.clone(), v.clone());
        }
        self.emit(m);
    }

    fn sync(&mut self) {
        let mut m = self.header("SYNC");
        self.sync_seq = m["seq"].as_i64().unwrap();
        m.insert("boundary".into(), json!(self.boundary));
        m.insert("events".into(), json!(0));
        self.emit(m);
    }

    fn handle(&mut self, req: &Value) {
        let seq = req["seq"].as_i64().unwrap();
        let kind = req["type"].as_str().unwrap().to_string();
        let id = req.get("id").and_then(Value::as_str).unwrap_or("");
        match kind.as_str() {
            "HELLO" => {
                self.lockstep = req.get("mode").and_then(Value::as_str) == Some("lockstep");
                if let Some(q) = req.get("quantum_ns").and_then(Value::as_i64) {
                    self.quantum = q;
                }
                self.ready(seq);
                if self.lockstep {
                    self.sync();
                }
            }
            "DRIVE" => {
                let Some(net) = self.net_of(id) else {
                    return self.error(seq, "unknown_signal", id);
                };
                if id.starts_with("pad:") || id.starts_with("led:") {
                    return self.error(seq, "not_drivable", id);
                }
                let src = if id == "part:SW1" {
                    match req["value"].as_i64() {
                        Some(1) => Some(Src::Strong(true)),
                        Some(0) => None,
                        _ => return self.error(seq, "bad_value", "a button takes 0 or 1"),
                    }
                } else {
                    match req.get("mode").and_then(Value::as_str).unwrap_or("strong") {
                        "release" => None,
                        "analog" => {
                            let uv = req["uv"].as_i64().unwrap();
                            if !(0..=IO_UV).contains(&uv) {
                                return self.error(seq, "out_of_range", "beyond the I/O supply");
                            }
                            Some(Src::Analog(uv))
                        }
                        "weak" => Some(Src::Weak(req["value"].as_i64() == Some(1))),
                        _ => Some(Src::Strong(req["value"].as_i64() == Some(1))),
                    }
                };
                self.timed(req, seq, Deferred::Drive(net, src));
            }
            "FAULT" => {
                let Some(net) = self.net_of(id) else {
                    return self.error(seq, "unknown_signal", id);
                };
                let f = req["fault"].as_str().unwrap();
                let f = (f != "none").then(|| f.to_string());
                self.timed(req, seq, Deferred::Fault(net, f));
            }
            "SAMPLE" => {
                let Some(net) = self.net_of(id) else {
                    return self.error(seq, "unknown_signal", id);
                };
                let mut m = self.reply("SAMPLE_RESULT", seq);
                self.net_fields(&net, &mut m);
                m.insert("id".into(), json!(id));
                m.insert("adc".into(), json!([]));
                self.emit(m);
            }
            "WAVE" => {
                let Some(net) = self.net_of(id) else {
                    return self.error(seq, "unknown_signal", id);
                };
                if req["shape"] != "square" {
                    let m = self.reply("ACK", seq);
                    return self.emit(m);
                }
                let start = req.get("t").and_then(Value::as_i64).unwrap_or(self.now);
                let period = req["period_ns"].as_i64().unwrap();
                let high = req["high_ns"].as_i64().unwrap();
                let count = req["count"].as_i64().unwrap();
                for k in 0..count {
                    let t = start + k * period;
                    self.deferred.push((
                        t,
                        seq,
                        Deferred::Drive(net.clone(), Some(Src::Strong(true))),
                    ));
                    self.deferred.push((
                        t + high,
                        seq,
                        Deferred::Drive(net.clone(), Some(Src::Strong(false))),
                    ));
                }
                if req["release"] == true {
                    self.deferred
                        .push((start + count * period, seq, Deferred::Drive(net, None)));
                }
                let mut m = self.reply("ACK", seq);
                m.insert("scheduled".into(), json!(true));
                self.emit(m);
            }
            "CONTINUE" => {
                if !self.lockstep {
                    return self.error(seq, "wrong_mode", "CONTINUE is for lockstep mode");
                }
                if req["ref"].as_i64() != Some(self.sync_seq) {
                    return self.error(seq, "bad_ref", "CONTINUE answers the last SYNC");
                }
                let until = req
                    .get("until")
                    .and_then(Value::as_i64)
                    .unwrap_or(self.now + self.quantum);
                if until < self.now {
                    return self.error(seq, "late", "until is before now");
                }
                loop {
                    let next = self
                        .deferred
                        .iter()
                        .enumerate()
                        .filter(|(_, d)| d.0 <= until)
                        .min_by_key(|(_, d)| (d.0, d.1))
                        .map(|(i, _)| i);
                    let Some(i) = next else { break };
                    let (t, _, d) = self.deferred.remove(i);
                    self.now = t;
                    self.apply(d);
                }
                self.now = until;
                self.boundary += 1;
                self.sync();
            }
            "RESET" => {
                self.deferred.clear();
                for n in self.nets.values_mut() {
                    n.harness = None;
                    n.fault = None;
                }
                self.settle("reset");
                let mut m = self.reply("RESET_DONE", seq);
                m.insert("cause".into(), json!("harness"));
                m.insert("signals".into(), json!([]));
                self.emit(m);
            }
            _ => self.error(seq, "unknown_type", &kind),
        }
    }
}

/// A running fake bridge.
pub struct Fake {
    pub path: PathBuf,
    task: JoinHandle<Vec<Value>>,
}

impl Fake {
    /// Wait for the client to disconnect; every request it sent.
    pub async fn finish(self) -> Vec<Value> {
        let log = self.task.await.unwrap();
        let _ = std::fs::remove_file(&self.path);
        log
    }
}

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// Start a fake bridge with these peers on a fresh socket.
pub async fn spawn(peers: Vec<Box<dyn Peer>>) -> Fake {
    let path = std::env::temp_dir().join(format!(
        "qsi-backend-sil-{}-{}.sock",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut lines = BufReader::new(read).lines();
        let mut board = Board::new(peers);
        let mut log = Vec::new();
        while let Ok(Some(line)) = lines.next_line().await {
            let req: Value = serde_json::from_str(&line).unwrap();
            board.handle(&req);
            log.push(req);
            for out in board.out.drain(..) {
                if write
                    .write_all(format!("{out}\n").as_bytes())
                    .await
                    .is_err()
                {
                    return log;
                }
            }
        }
        log
    });
    Fake { path, task }
}

/// An open-drain I2C target with 256 byte registers: the first byte of
/// a write sets the register pointer, later bytes are stored from it; a
/// read returns bytes from the pointer. No clock stretching.
pub struct I2cTarget {
    pub address: u8,
    pub regs: Arc<Mutex<[u8; 256]>>,
    ptr: u8,
    pointer_next: bool,
    sda: Option<bool>,
    scl: Option<bool>,
    phase: Phase,
    drive_low: bool,
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Idle,
    Recv { addr: bool, bits: u8, count: u8 },
    AckOut { read: bool },
    Send { byte: u8, bit: u8 },
    WaitAck { ack: Option<bool> },
    Ignore,
}

impl I2cTarget {
    pub fn new(address: u8, regs: Arc<Mutex<[u8; 256]>>) -> Self {
        Self {
            address,
            regs,
            ptr: 0,
            pointer_next: false,
            sda: Some(true),
            scl: Some(true),
            phase: Phase::Idle,
            drive_low: false,
        }
    }

    fn load(&mut self) -> u8 {
        let b = self.regs.lock().unwrap()[usize::from(self.ptr)];
        self.ptr = self.ptr.wrapping_add(1);
        b
    }

    fn on_rise(&mut self, sda: bool) {
        self.phase = match self.phase {
            Phase::Recv { addr, bits, count } if count < 8 => Phase::Recv {
                addr,
                bits: (bits << 1) | u8::from(sda),
                count: count + 1,
            },
            Phase::WaitAck { .. } => Phase::WaitAck { ack: Some(!sda) },
            other => other,
        };
    }

    fn on_fall(&mut self) {
        self.phase = match self.phase {
            Phase::Recv {
                addr: true,
                bits,
                count: 8,
            } => {
                if bits >> 1 == self.address {
                    self.drive_low = true;
                    self.pointer_next = bits & 1 == 0;
                    Phase::AckOut {
                        read: bits & 1 == 1,
                    }
                } else {
                    Phase::Ignore
                }
            }
            Phase::Recv {
                addr: false,
                bits,
                count: 8,
            } => {
                if self.pointer_next {
                    self.ptr = bits;
                    self.pointer_next = false;
                } else {
                    self.regs.lock().unwrap()[usize::from(self.ptr)] = bits;
                    self.ptr = self.ptr.wrapping_add(1);
                }
                self.drive_low = true;
                Phase::AckOut { read: false }
            }
            Phase::AckOut { read: false } => {
                self.drive_low = false;
                Phase::Recv {
                    addr: false,
                    bits: 0,
                    count: 0,
                }
            }
            Phase::AckOut { read: true } | Phase::WaitAck { ack: Some(true) } => {
                let byte = self.load();
                self.drive_low = byte & 0x80 == 0;
                Phase::Send { byte, bit: 7 }
            }
            Phase::Send { byte, bit } if bit > 0 => {
                self.drive_low = (byte >> (bit - 1)) & 1 == 0;
                Phase::Send { byte, bit: bit - 1 }
            }
            Phase::Send { .. } => {
                self.drive_low = false;
                Phase::WaitAck { ack: None }
            }
            Phase::WaitAck { .. } => {
                self.drive_low = false;
                Phase::Ignore
            }
            other => other,
        };
    }
}

impl Peer for I2cTarget {
    fn react(&mut self, levels: &BTreeMap<String, Option<bool>>) -> Vec<(String, Option<bool>)> {
        let sda = levels["SDA"];
        let scl = levels["SCL"];
        let (psda, pscl) = (self.sda, self.scl);
        self.sda = sda;
        self.scl = scl;
        if pscl == Some(true) && scl == Some(true) && psda != sda {
            if sda == Some(false) && psda == Some(true) {
                // START or repeated START.
                self.drive_low = false;
                self.phase = Phase::Recv {
                    addr: true,
                    bits: 0,
                    count: 0,
                };
            } else if sda == Some(true) && psda == Some(false) {
                self.drive_low = false;
                self.phase = Phase::Idle;
            }
        } else if pscl == Some(false) && scl == Some(true) {
            self.on_rise(sda == Some(true));
        } else if pscl == Some(true) && scl == Some(false) {
            self.on_fall();
        }
        vec![("SDA".into(), self.drive_low.then_some(false))]
    }
}

/// A mode 0, MSB-first, 8-bit SPI device on CS0 (active low): it shifts
/// out `response` and records what it received.
pub struct SpiShift {
    pub response: u8,
    pub received: Arc<Mutex<Vec<u8>>>,
    prev: BTreeMap<String, Option<bool>>,
    selected: bool,
    out: u8,
    bit: u8,
    rx: u8,
    count: u8,
    miso: Option<bool>,
}

impl SpiShift {
    pub fn new(response: u8, received: Arc<Mutex<Vec<u8>>>) -> Self {
        Self {
            response,
            received,
            prev: BTreeMap::new(),
            selected: false,
            out: 0,
            bit: 0,
            rx: 0,
            count: 0,
            miso: None,
        }
    }
}

impl Peer for SpiShift {
    fn react(&mut self, levels: &BTreeMap<String, Option<bool>>) -> Vec<(String, Option<bool>)> {
        let prev = std::mem::take(&mut self.prev);
        let was = |k: &str| prev.get(k).copied().flatten();
        let cs = levels["CS0"];
        let sck = levels["SCK"];
        if was("CS0") != Some(false) && cs == Some(false) {
            self.selected = true;
            self.out = self.response;
            self.bit = 7;
            self.rx = 0;
            self.count = 0;
            self.miso = Some(self.out & 0x80 != 0);
        } else if was("CS0") == Some(false) && cs != Some(false) {
            self.selected = false;
            self.miso = None;
        } else if self.selected && was("SCK") == Some(false) && sck == Some(true) {
            self.rx = (self.rx << 1) | u8::from(levels["MOSI"] == Some(true));
            self.count += 1;
            if self.count == 8 {
                self.received.lock().unwrap().push(self.rx);
                self.count = 0;
                self.rx = 0;
            }
        } else if self.selected && was("SCK") == Some(true) && sck == Some(false) && self.bit > 0 {
            self.bit -= 1;
            self.miso = Some((self.out >> self.bit) & 1 == 1);
        }
        self.prev = levels.clone();
        vec![("MISO".into(), self.miso)]
    }
}
