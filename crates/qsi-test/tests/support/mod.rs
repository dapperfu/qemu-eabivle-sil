// e200 fork only. Not an upstream QEMU file.

//! A simulated peer for end-to-end tests: a fake `e200-sil-bridge` on a
//! Unix socket that speaks protocol version 2 in lockstep mode
//! (`docs/system/ppc/e200-sil.rst`) and plays a small firmware model in
//! virtual time. It is a test peer only, never a substitute for QEMU.
//!
//! The model, after the firmware it imitates:
//!
//! - `J1-2` (net `PA3`) follows `J1-4` (net `PA4`, pull-down), as
//!   `tests/e200/devkit_sil.c` in the QEMU tree; a fault `open` on `PA4`
//!   leaves the pad its pull-down.
//! - `LED_GREEN` (pad `PC12`, LED `led:D7-green`, active low) is a 100 Hz
//!   software PWM whose duty is `(code >> 4) / 255` of the ideal 12-bit
//!   conversion of `ADC1_AN6` against 3.3 V, taken at each period start,
//!   as `Buttons_Pot_CAN_MPC5744P` (the real one has a 99.98 Hz period
//!   from 255 PIT steps of 1569 counts at 40 MHz; this model uses 10 ms).
//! - `LED_RED` (pad `PC11`) toggles every 50 ms.

#![allow(dead_code)]

use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

pub const PWM_PERIOD_NS: i64 = 10_000_000;
pub const BLINK_NS: i64 = 50_000_000;
pub const IO_UV: i64 = 3_300_000;

/// What READY offers.
#[derive(Clone, Debug)]
pub struct Profile {
    pub machine: String,
    pub features: Vec<String>,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            machine: "devkit-mpc5744p".into(),
            features: [
                "drive",
                "sample",
                "fault",
                "reset",
                "lockstep",
                "free",
                "edge_batch",
                "diag",
                "wave",
                "on_disconnect",
                "pads",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        }
    }
}

const NETS: [&str; 6] = ["PA3", "PA4", "LED_GREEN", "LED_RED", "ADC1_AN6", "SW1"];

/// Duty steps (0..=255) of the PWM for a voltage on ADC1_AN6.
pub fn duty_steps(uv: i64) -> i64 {
    let code = if uv <= 0 {
        0
    } else {
        (uv * 4096 / IO_UV).min(4095)
    };
    code >> 4
}

/// Nanoseconds the LED is on (pad low) per period.
pub fn on_ns(uv: i64) -> i64 {
    (PWM_PERIOD_NS * duty_steps(uv) + 127) / 255
}

#[derive(Clone, Debug, PartialEq)]
enum Drive {
    Level(bool),
    Analog(i64),
    Raw(i64),
}

#[derive(Default)]
struct Board {
    drives: BTreeMap<String, Drive>,
    faults: BTreeMap<String, String>,
    pot: i64,
    sw1: bool,
    /// Duty steps of the current PWM period.
    duty: i64,
    period_start: i64,
    red_on: bool,
    /// net -> (value, uv) last reported.
    reported: BTreeMap<String, (String, Option<i64>)>,
    led_green_on: Option<bool>,
}

struct Pending {
    t: i64,
    seq: i64,
    req: Value,
}

struct Peer {
    profile: Profile,
    out_seq: i64,
    now: i64,
    sync_seq: i64,
    board: Board,
    queue: Vec<Pending>,
    out: Vec<String>,
    events_since_sync: u64,
    log: Vec<String>,
}

fn conn_net(id: &str) -> Option<&'static str> {
    match id {
        "J1-2" => Some("PA3"),
        "J1-4" => Some("PA4"),
        "J1-12" => Some("PA8"),
        _ => None,
    }
}

impl Peer {
    fn new(profile: Profile) -> Self {
        Self {
            profile,
            out_seq: 0,
            now: 0,
            sync_seq: -1,
            board: Board::default(),
            queue: Vec::new(),
            out: Vec::new(),
            events_since_sync: 0,
            log: Vec::new(),
        }
    }

    fn send(&mut self, kind: &str, mut body: Map<String, Value>) -> i64 {
        let seq = self.out_seq;
        self.out_seq += 1;
        body.insert("v".into(), json!(2));
        body.insert("type".into(), json!(kind));
        body.insert("seq".into(), json!(seq));
        body.entry("t").or_insert(json!(self.now));
        self.out.push(Value::Object(body).to_string());
        seq
    }

    fn reply(&mut self, kind: &str, r: i64, mut body: Map<String, Value>) {
        body.insert("ref".into(), json!(r));
        self.send(kind, body);
    }

    fn error(&mut self, r: i64, code: &str, message: &str) {
        let mut m = Map::new();
        m.insert("code".into(), json!(code));
        m.insert("message".into(), json!(message));
        self.reply("ERROR", r, m);
    }

    fn net_of(&self, id: &str) -> Option<String> {
        if let Some(n) = id.strip_prefix("net:") {
            return NETS.contains(&n).then(|| n.to_string());
        }
        if let Some(n) = conn_net(id) {
            return Some(n.to_string());
        }
        match id {
            "part:SW1" => Some("SW1".into()),
            "part:RV1" => Some("ADC1_AN6".into()),
            "led:D7-green" => Some("LED_GREEN".into()),
            _ => None,
        }
    }

    fn adc_uv(&self) -> i64 {
        match self.board.faults.get("ADC1_AN6").map(String::as_str) {
            Some("short_gnd") | Some("stuck_low") => return 0,
            Some("short_supply") | Some("stuck_high") => return IO_UV,
            _ => {}
        }
        match self.board.drives.get("ADC1_AN6") {
            Some(Drive::Analog(uv)) => *uv,
            Some(Drive::Level(true)) => IO_UV,
            Some(Drive::Level(false)) => 0,
            Some(Drive::Raw(_)) | None => self.board.pot * IO_UV / 4095,
        }
    }

    fn input_level(&self, net: &str) -> bool {
        match self.board.faults.get(net).map(String::as_str) {
            Some("stuck_high") | Some("short_supply") => return true,
            Some("stuck_low") | Some("short_gnd") | Some("open") => return false,
            _ => {}
        }
        match self.board.drives.get(net) {
            Some(Drive::Level(b)) => *b,
            Some(Drive::Analog(uv)) => *uv * 100 > IO_UV * 65,
            _ => false, // pull-down
        }
    }

    fn net_state(&self, net: &str) -> (String, Option<i64>) {
        let lvl = |b: bool| if b { "high" } else { "low" }.to_string();
        let forced = match self.board.faults.get(net).map(String::as_str) {
            Some("stuck_high") | Some("short_supply") => Some(true),
            Some("stuck_low") | Some("short_gnd") => Some(false),
            _ => None,
        };
        match net {
            "ADC1_AN6" => {
                let uv = self.adc_uv();
                let v = if uv * 100 < IO_UV * 35 {
                    "low"
                } else if uv * 100 > IO_UV * 65 {
                    "high"
                } else {
                    "between"
                };
                (v.into(), Some(uv))
            }
            "PA3" => (lvl(forced.unwrap_or_else(|| self.input_level("PA4"))), None),
            "PA4" => {
                // The net keeps what is outside the pad, even when the pad is open.
                let outside = match self.board.drives.get("PA4") {
                    Some(Drive::Level(b)) => *b,
                    _ => false,
                };
                (lvl(forced.unwrap_or(outside)), None)
            }
            "LED_GREEN" => {
                let on = self.green_on();
                (lvl(forced.unwrap_or(!on)), None)
            }
            "LED_RED" => (lvl(forced.unwrap_or(!self.board.red_on)), None),
            "SW1" => (lvl(self.board.sw1), None),
            _ => ("float".into(), None),
        }
    }

    fn green_on(&self) -> bool {
        let into = self.now - self.board.period_start;
        self.board.duty > 0 && into < (PWM_PERIOD_NS * self.board.duty + 127) / 255
    }

    fn observe_body(&self, net: &str) -> Map<String, Value> {
        let (value, uv) = self.net_state(net);
        let mut m = Map::new();
        m.insert("id".into(), json!(format!("net:{net}")));
        m.insert("value".into(), json!(value));
        m.insert("uv".into(), json!(uv));
        m.insert("net".into(), json!(net));
        let pad = match net {
            "LED_GREEN" => Some("PC12"),
            "LED_RED" => Some("PC11"),
            "ADC1_AN6" => Some("PE12"),
            "PA3" | "PA4" => Some(net),
            _ => None,
        };
        if let Some(p) = pad {
            m.insert("pad".into(), json!(p));
        }
        m
    }

    /// OBSERVE every net that changed, in netlist order.
    fn report(&mut self, cause: &str) {
        for net in NETS {
            let st = self.net_state(net);
            if self.board.reported.get(net) != Some(&st) {
                self.board.reported.insert(net.to_string(), st);
                let mut m = self.observe_body(net);
                m.insert("cause".into(), json!(cause));
                self.send("OBSERVE", m);
                self.events_since_sync += 1;
            }
        }
        let on = self.net_state("LED_GREEN").0 == "low";
        if self.board.led_green_on != Some(on) {
            self.board.led_green_on = Some(on);
            let mut m = Map::new();
            m.insert("id".into(), json!("led:D7-green"));
            m.insert("value".into(), json!(if on { "on" } else { "off" }));
            m.insert("net".into(), json!("LED_GREEN"));
            self.send("OBSERVE", m);
            self.events_since_sync += 1;
        }
    }

    fn apply(&mut self, req: &Value) -> Result<(), (&'static str, String)> {
        let kind = req["type"].as_str().unwrap_or("");
        let id = req["id"].as_str().unwrap_or("");
        let net = self
            .net_of(id)
            .ok_or(("unknown_signal", format!("no signal {id}")))?;
        match kind {
            "DRIVE" => {
                if id == "part:SW1" {
                    self.board.sw1 = req["value"].as_i64() == Some(1);
                } else if id == "part:RV1" {
                    self.board.pot = req["value"].as_i64().unwrap_or(0).clamp(0, 4095);
                } else if req["mode"] == "release"
                    || req["value"].is_null() && req["mode"] != "analog"
                {
                    self.board.drives.remove(&net);
                } else if req["mode"] == "analog" {
                    let uv = req["uv"].as_i64().unwrap_or(0);
                    if !(0..=IO_UV).contains(&uv) {
                        return Err(("out_of_range", format!("{uv} uV")));
                    }
                    self.board.drives.insert(net, Drive::Analog(uv));
                } else if let Some(v) = req["value"].as_i64() {
                    if req.get("mode").is_some() {
                        self.board.drives.insert(net, Drive::Level(v == 1));
                    } else {
                        self.board.drives.insert(net, Drive::Raw(v));
                    }
                }
            }
            "FAULT" => {
                let f = req["fault"].as_str().unwrap_or("none");
                if f == "none" {
                    self.board.faults.remove(&net);
                } else {
                    self.board.faults.insert(net, f.to_string());
                }
            }
            _ => {}
        }
        self.report("harness");
        Ok(())
    }

    fn handle(&mut self, line: &str) -> bool {
        self.log.push(line.to_string());
        let req: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => {
                self.error(-1, "bad_json", "not JSON");
                return true;
            }
        };
        let seq = req["seq"].as_i64().unwrap_or(-1);
        let kind = req["type"].as_str().unwrap_or("").to_string();
        match kind.as_str() {
            "HELLO" => {
                let ready = json!({
                    "session": "fake", "soc": "mpc5744p", "machine": self.profile.machine,
                    "board": "DEVKIT-MPC5744P", "rev": "E1", "source": "fake", "map_hash": "0",
                    "codec": "json-lines", "mode": req["mode"].as_str().unwrap_or("free"),
                    "quantum_ns": req["quantum_ns"].as_i64().unwrap_or(1_000_000),
                    "strict": false, "observe": "events", "on_disconnect": "release",
                    "timebase": {"unit": "ns", "clock": "virtual", "icount": true, "ns_per_insn": 16},
                    "io_mv": 3300, "max_line": 65536, "max_deferred": 4096,
                    "features": self.profile.features,
                    "unsupported": [{"type": "PWM_CONFIG", "reason": "no timer PWM output at the pins"}],
                    "conns": [
                        {"id": "J1-2", "role": "signal", "net": "PA3"},
                        {"id": "J1-4", "role": "signal", "net": "PA4"}
                    ],
                    "nets": NETS,
                    "parts": [
                        {"id": "part:SW1", "kind": "button", "net": "SW1"},
                        {"id": "part:RV1", "kind": "pot", "net": "ADC1_AN6"},
                        {"id": "led:D7-green", "kind": "led", "net": "LED_GREEN", "color": "green"}
                    ],
                    "pads": [
                        {"pad": "PA3", "net": "PA3"}, {"pad": "PA4", "net": "PA4"},
                        {"pad": "PC12", "net": "LED_GREEN"}, {"pad": "PC11", "net": "LED_RED"},
                        {"pad": "PE12", "net": "ADC1_AN6"}
                    ]
                });
                let mut m = ready.as_object().unwrap().clone();
                m.insert("ref".into(), json!(seq));
                self.send("READY", m);
                for net in NETS {
                    let st = self.net_state(net);
                    self.board.reported.insert(net.to_string(), st);
                }
                self.board.led_green_on = Some(self.green_on());
                if req["mode"] == "lockstep" {
                    self.sync();
                }
            }
            "DRIVE" | "FAULT" | "WAVE" => {
                let t = req["t"].as_i64();
                match t {
                    Some(t) if t < self.now => self.error(seq, "late", "in the past"),
                    Some(t) if t > self.now => {
                        if kind == "WAVE" {
                            self.queue_wave(&req, t);
                        } else {
                            self.queue.push(Pending {
                                t,
                                seq,
                                req: req.clone(),
                            });
                        }
                        let mut m = Map::new();
                        m.insert("scheduled".into(), json!(true));
                        self.reply("ACK", seq, m);
                    }
                    _ => {
                        if kind == "WAVE" {
                            self.queue_wave(&req, self.now);
                            self.reply("ACK", seq, Map::new());
                            self.run_due(self.now);
                        } else {
                            match self.apply(&req) {
                                Ok(()) => self.reply("ACK", seq, Map::new()),
                                Err((c, m)) => self.error(seq, c, &m),
                            }
                        }
                    }
                }
            }
            "SAMPLE" => {
                let id = req["id"].as_str().unwrap_or("");
                match self.net_of(id) {
                    Some(net) => {
                        let mut m = self.observe_body(&net);
                        m.insert("id".into(), json!(id));
                        if id == "led:D7-green" {
                            let on = self.net_state("LED_GREEN").0 == "low";
                            m.insert("value".into(), json!(if on { "on" } else { "off" }));
                        }
                        self.reply("SAMPLE_RESULT", seq, m);
                    }
                    None => self.error(seq, "unknown_signal", id),
                }
            }
            "RESET" => {
                self.board = Board::default();
                self.board.period_start = self.now - self.now.rem_euclid(PWM_PERIOD_NS);
                self.queue.clear();
                let signals: Vec<Value> = NETS
                    .iter()
                    .map(|n| Value::Object(self.observe_body(n)))
                    .collect();
                for net in NETS {
                    let st = self.net_state(net);
                    self.board.reported.insert(net.to_string(), st);
                }
                self.board.led_green_on = Some(self.green_on());
                let mut m = Map::new();
                m.insert("cause".into(), json!("harness"));
                m.insert("signals".into(), Value::Array(signals));
                self.reply("RESET_DONE", seq, m);
            }
            "CONTINUE" => {
                if req["ref"].as_i64() != Some(self.sync_seq) {
                    self.error(seq, "bad_ref", "CONTINUE answers the last SYNC");
                    return true;
                }
                let until = req["until"].as_i64().unwrap_or(self.now + 1_000_000);
                if until < self.now {
                    self.error(seq, "late", "until is in the past");
                    return true;
                }
                self.run_to(until);
                self.sync();
            }
            _ => self.error(seq, "unknown_type", &kind),
        }
        true
    }

    fn queue_wave(&mut self, req: &Value, t: i64) {
        let period = req["period_ns"].as_i64().unwrap_or(1);
        let high = req["high_ns"].as_i64().unwrap_or(0);
        let count = req["count"].as_i64().unwrap_or(0);
        let id = req["id"].as_str().unwrap_or("");
        let seq = req["seq"].as_i64().unwrap_or(0);
        for k in 0..count {
            let base = t + k * period;
            for (at, v) in [(base, 1), (base + high, 0)] {
                self.queue.push(Pending {
                    t: at,
                    seq,
                    req: json!({"type": "DRIVE", "id": id, "mode": "strong", "value": v}),
                });
            }
        }
        if req["release"] == true {
            self.queue.push(Pending {
                t: t + count * period,
                seq,
                req: json!({"type": "DRIVE", "id": id, "mode": "release", "value": null}),
            });
        }
    }

    fn run_due(&mut self, t: i64) {
        self.queue.sort_by_key(|p| (p.t, p.seq));
        while let Some(p) = self.queue.first() {
            if p.t > t {
                break;
            }
            let p = self.queue.remove(0);
            let _ = self.apply(&p.req);
        }
    }

    fn next_firmware(&self) -> i64 {
        let next_period = self.board.period_start + PWM_PERIOD_NS;
        let off = self.board.period_start + (PWM_PERIOD_NS * self.board.duty + 127) / 255;
        let next_blink = (self.now / BLINK_NS + 1) * BLINK_NS;
        let mut n = next_period.min(next_blink);
        if off > self.now {
            n = n.min(off);
        }
        n
    }

    fn run_to(&mut self, until: i64) {
        loop {
            let next_q = self.queue.iter().map(|p| p.t).min().unwrap_or(i64::MAX);
            let next = next_q.min(self.next_firmware());
            if next > until {
                break;
            }
            self.now = next;
            self.run_due(next);
            if next == self.board.period_start + PWM_PERIOD_NS {
                self.board.period_start = next;
                self.board.duty = duty_steps(self.adc_uv());
            }
            if next % BLINK_NS == 0 {
                self.board.red_on = !self.board.red_on;
            }
            self.report("mcu");
        }
        self.now = until;
    }

    fn sync(&mut self) {
        let mut m = Map::new();
        m.insert("boundary".into(), json!(self.now));
        m.insert("events".into(), json!(self.events_since_sync));
        m.insert("stopped".into(), Value::Null);
        self.events_since_sync = 0;
        self.sync_seq = self.send("SYNC", m);
    }
}

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// A fake bridge listening on a fresh socket. Serves one connection.
pub struct FakeBridge {
    pub path: PathBuf,
    pub handle: tokio::task::JoinHandle<Vec<String>>,
}

impl FakeBridge {
    pub fn spawn(profile: Profile) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!("qsi-fake-{}-{n}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).expect("bind fake bridge");
        let handle = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let (r, mut w) = stream.into_split();
            let mut lines = BufReader::new(r).lines();
            let mut peer = Peer::new(profile);
            while let Ok(Some(line)) = lines.next_line().await {
                peer.handle(&line);
                for out in std::mem::take(&mut peer.out) {
                    if w.write_all(out.as_bytes()).await.is_err()
                        || w.write_all(b"\n").await.is_err()
                    {
                        return peer.log;
                    }
                }
            }
            peer.log
        });
        Self { path, handle }
    }
}

impl Drop for FakeBridge {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
