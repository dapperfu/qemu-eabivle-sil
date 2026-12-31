// SPDX-License-Identifier: GPL-2.0-or-later

//! A stand-in for e200-sim, for tests only.
//!
//! It serves the SIL protocol, version 1, on a port of 127.0.0.1: the
//! operations this workspace uses, with the reply shapes of e200-sim and
//! its refusal of unknown members. It executes no firmware. A test gives
//! it the pads of a board and [`Model`]s that drive them in virtual time.
//!
//! Reference: plans/20261231_135615_e200-rs-backend.md, T05

use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// Supply of the pads, in microvolts.
pub const IO_UV: i64 = 3_300_000;

const PS: i64 = 1000;

/// What a pad settles to when nothing drives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Idle {
    Float,
    Low,
    High,
    Analog(i64),
}

/// A pad and the names that lead to it.
#[derive(Clone, Debug)]
pub struct Pad {
    pub pad: String,
    pub names: Vec<String>,
    /// The name among `names` that is a lamp to the supply.
    pub led: Option<String>,
    pub idle: Idle,
}

impl Pad {
    pub fn new(pad: &str, idle: Idle) -> Self {
        Self {
            pad: pad.into(),
            names: Vec::new(),
            led: None,
            idle,
        }
    }

    /// Another endpoint of the pad: a connector pin, package pin or part.
    pub fn name(mut self, name: &str) -> Self {
        self.names.push(name.into());
        self
    }

    /// A lamp on the pad, lit at a low level.
    pub fn led(mut self, name: &str) -> Self {
        self.led = Some(name.into());
        self.name(name)
    }
}

/// The level of one pad.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Level {
    /// `None` when it is neither low nor high.
    pub logic: Option<bool>,
    pub uv: Option<i64>,
    pub floating: bool,
    pub contention: bool,
}

pub type Levels = BTreeMap<String, Level>;

/// Drives of a model: a pad, and its level or `None` to let go.
pub type Drives = Vec<(String, Option<bool>)>;

/// Something on the board that drives pads: a part, or firmware.
pub trait Model: Send {
    /// Called after every change of a level and at every time of
    /// [`Model::next`].
    fn react(&mut self, now_ns: i64, levels: &Levels) -> Drives;

    /// The next virtual time this model acts on its own, after the last
    /// call of `react`.
    fn next(&self) -> Option<i64> {
        None
    }

    fn reset(&mut self, _now_ns: i64) {}
}

/// What the stand-in simulates.
pub struct Config {
    /// `<name>-rev-<revision>`.
    pub board: String,
    pub pads: Vec<Pad>,
    /// Endpoints without a pad, with the simulator's explanation.
    pub open: Vec<(String, String)>,
    pub models: Vec<Box<dyn Model>>,
    /// Operations that this simulator does not have.
    pub missing: Vec<String>,
    pub max_points: usize,
    pub max_batch: usize,
    pub queued_events: usize,
    /// Stop the run that reaches this time, with this `stop`.
    pub stop_at: Option<(i64, Value)>,
    /// Edges to report as lost in the next `EDGE_BATCH` that follows a run.
    pub lose: u64,
}

impl Config {
    pub fn new(pads: Vec<Pad>) -> Self {
        Self {
            board: "DEVKIT-MPC5744P-rev-E1".into(),
            pads,
            open: Vec::new(),
            models: Vec::new(),
            missing: Vec::new(),
            max_points: 65536,
            max_batch: 16384,
            queued_events: 1 << 20,
            stop_at: None,
            lose: 0,
        }
    }

    pub fn model(mut self, model: impl Model + 'static) -> Self {
        self.models.push(Box::new(model));
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Released,
    Strong(bool),
    Weak(bool),
    Analog(i64),
}

#[derive(Clone, Debug)]
enum Stimulus {
    Drive {
        source: String,
        pad: String,
        drive: Source,
    },
    Fault {
        name: String,
        fault: Option<(String, Fault)>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    Stuck(bool),
    Open,
}

struct Failure(&'static str, String);

type Done<T> = Result<T, Failure>;

fn invalid(message: impl Into<String>) -> Failure {
    Failure("invalid_params", message.into())
}

struct Sim {
    config: Config,
    now: i64,
    queue: Vec<(i64, u64, Stimulus)>,
    order: u64,
    sources: BTreeMap<(String, String), Source>,
    faults: BTreeMap<String, (String, Fault)>,
    driven: Vec<BTreeMap<String, bool>>,
    levels: Levels,
    wires: BTreeMap<String, BTreeSet<String>>,
    captured: BTreeSet<String>,
    edges: Vec<Value>,
    read: u64,
    ran: bool,
}

const OPERATIONS: &[(&str, &[&str])] = &[
    ("HELLO", &["versions", "client"]),
    ("DESCRIBE", &[]),
    ("READY", &[]),
    ("RESET", &["device"]),
    ("CONNECT", &["net", "endpoints"]),
    ("DISCONNECT", &["endpoint"]),
    ("DRIVE", &["source", "endpoint", "drive", "at"]),
    ("RELEASE", &["source", "endpoint", "at"]),
    ("WAVE", &["source", "tracks"]),
    ("FAULT", &["name", "fault", "at"]),
    ("RUN_UNTIL", &["until", "for"]),
    ("OBSERVE", &["endpoints"]),
    ("CAPTURE", &["endpoints"]),
    ("EDGE_BATCH", &["cursor", "max", "from", "to"]),
];

impl Sim {
    fn new(config: Config) -> Self {
        let mut sim = Self {
            driven: vec![BTreeMap::new(); config.models.len()],
            config,
            now: 0,
            queue: Vec::new(),
            order: 0,
            sources: BTreeMap::new(),
            faults: BTreeMap::new(),
            levels: Levels::new(),
            wires: BTreeMap::new(),
            captured: BTreeSet::new(),
            edges: Vec::new(),
            read: 0,
            ran: false,
        };
        sim.settle();
        sim
    }

    fn pad(&self, endpoint: &Value) -> Done<String> {
        let full = endpoint
            .as_str()
            .ok_or_else(|| invalid("an endpoint is a string"))?;
        let name = full.strip_prefix("dut.").unwrap_or("");
        self.config
            .pads
            .iter()
            .find(|p| p.pad == name || p.names.iter().any(|n| n == name))
            .map(|p| p.pad.clone())
            .ok_or_else(|| Failure("unknown_name", format!("no endpoint {full}")))
    }

    fn time(&self, params: &Value, name: &str) -> Done<Option<i64>> {
        match params.get(name) {
            None => Ok(None),
            Some(v) => {
                let t: i64 = v
                    .as_str()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| invalid(format!("{name} is not a decimal string")))?;
                if t < self.now {
                    return Err(Failure("time_in_past", format!("{t} is before now")));
                }
                Ok(Some(t))
            }
        }
    }

    /// Pads on the net of `pad`, itself included.
    fn joined(&self, pad: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::from([pad.to_string()]);
        for pads in self.wires.values().filter(|p| p.contains(pad)) {
            out.extend(pads.iter().cloned());
        }
        out
    }

    fn resolve(&self, pad: &Pad) -> Level {
        let digital = |b| Level {
            logic: Some(b),
            ..Level::default()
        };
        let idle = |idle| match idle {
            Idle::Float => Level {
                floating: true,
                ..Level::default()
            },
            Idle::Low => digital(false),
            Idle::High => digital(true),
            Idle::Analog(uv) => analog(uv),
        };
        for (at, fault) in self.faults.values() {
            match fault {
                Fault::Stuck(b) if *at == pad.pad => return digital(*b),
                Fault::Open if *at == pad.pad => return idle(pad.idle),
                _ => {}
            }
        }
        let net = self.joined(&pad.pad);
        let mut strong = Vec::new();
        let mut weak = Vec::new();
        for ((_, at), source) in &self.sources {
            if net.contains(at) {
                match source {
                    Source::Released => {}
                    Source::Strong(b) => strong.push(digital(*b)),
                    Source::Analog(uv) => strong.push(analog(*uv)),
                    Source::Weak(b) => weak.push(digital(*b)),
                }
            }
        }
        for model in &self.driven {
            strong.extend(net.iter().filter_map(|p| model.get(p)).map(|b| digital(*b)));
        }
        for list in [strong, weak] {
            if let Some(first) = list.first() {
                if list.iter().all(|l| l == first) {
                    return *first;
                }
                return Level {
                    contention: true,
                    ..Level::default()
                };
            }
        }
        idle(pad.idle)
    }

    /// Let levels and models settle at the current time.
    fn settle(&mut self) {
        let now_ns = self.now / PS;
        for _ in 0..64 {
            for i in 0..self.config.pads.len() {
                let level = self.resolve(&self.config.pads[i]);
                let pad = self.config.pads[i].pad.clone();
                if self.levels.get(&pad) == Some(&level) {
                    continue;
                }
                self.levels.insert(pad.clone(), level);
                if self.captured.contains(&pad) {
                    let mut edge = json!({
                        "seq": self.edges.len().to_string(), "time": self.now.to_string(),
                        "endpoint": format!("dut.{pad}"), "state": state(level),
                        "contention": level.contention,
                    });
                    if let Some(uv) = level.uv {
                        edge["microvolts"] = uv.to_string().into();
                    }
                    self.edges.push(edge);
                }
            }
            let mut changed = false;
            for (model, driven) in self.config.models.iter_mut().zip(&mut self.driven) {
                for (pad, drive) in model.react(now_ns, &self.levels) {
                    changed |= match drive {
                        Some(b) => driven.insert(pad, b) != Some(b),
                        None => driven.remove(&pad).is_some(),
                    };
                }
            }
            if !changed {
                return;
            }
        }
        panic!("the simulated board does not settle at {now_ns} ns");
    }

    fn schedule(&mut self, at: Option<i64>, stimulus: Stimulus) -> Done<()> {
        match at {
            None => {
                self.stimulate(stimulus);
                self.settle();
            }
            Some(_) if self.queue.len() >= self.config.queued_events => {
                return Err(Failure("limit_exceeded", "queued_events".into()));
            }
            Some(t) => {
                self.queue.push((t, self.order, stimulus));
                self.order += 1;
            }
        }
        Ok(())
    }

    fn stimulate(&mut self, stimulus: Stimulus) {
        match stimulus {
            Stimulus::Drive { source, pad, drive } => {
                self.sources.insert((source, pad), drive);
            }
            Stimulus::Fault { name, fault } => {
                match fault {
                    Some(f) => self.faults.insert(name, f),
                    None => self.faults.remove(&name),
                };
            }
        }
    }

    fn run(&mut self, until: i64) -> Value {
        self.ran = true;
        let stop = self
            .config
            .stop_at
            .clone()
            .filter(|(t, _)| t * PS <= until && t * PS >= self.now);
        let end = stop.as_ref().map_or(until, |(t, _)| t * PS);
        loop {
            self.queue.sort_by_key(|(t, order, _)| (*t, *order));
            let queued = self.queue.first().map(|(t, _, _)| *t);
            let models = self.config.models.iter().filter_map(|m| m.next());
            let next = models.map(|t| t * PS).filter(|t| *t > self.now).min();
            let Some(t) = queued.into_iter().chain(next).min().filter(|t| *t <= end) else {
                break;
            };
            self.now = t;
            while self.queue.first().is_some_and(|(at, _, _)| *at <= t) {
                let (_, _, stimulus) = self.queue.remove(0);
                self.stimulate(stimulus);
                self.settle();
            }
            self.settle();
        }
        self.now = end;
        stop.map_or(json!({"reason": "time_reached"}), |(_, s)| s)
    }

    fn describe(&self) -> Value {
        let mut endpoints = Vec::new();
        for pad in &self.config.pads {
            let net = self.wires.iter().find(|(_, p)| p.contains(&pad.pad));
            for name in std::iter::once(&pad.pad).chain(&pad.names) {
                let mut e = json!({"name": format!("dut.{name}"), "pad": pad.pad,
                    "drivable": true, "detail": "Drivable"});
                if let Some((net, _)) = net {
                    e["net"] = net.as_str().into();
                }
                endpoints.push(e);
            }
        }
        for (name, detail) in &self.config.open {
            endpoints
                .push(json!({"name": format!("dut.{name}"), "drivable": false, "detail": detail}));
        }
        json!({
            "config": {
                "devices": [{"name": "dut", "device": "MPC5744P", "revision": "2",
                    "package": "MPC5744P-LQFP144", "board": self.config.board, "watchdog": true}],
                "fidelity": "functional", "strict": true,
                "limits": {"queued_events": self.config.queued_events.to_string()},
            },
            "cores": [], "endpoints": endpoints,
            "nets": self.wires.keys().collect::<Vec<_>>(), "can_networks": [],
        })
    }

    fn observe(&self, endpoint: &Value) -> Done<Value> {
        let pad = self.pad(endpoint)?;
        let level = self.levels[&pad];
        let mut o = json!({"endpoint": endpoint, "state": state(level),
            "pad_drive": {"state": "released"}, "contention": level.contention});
        if let Some(uv) = level.uv {
            o["microvolts"] = uv.to_string().into();
        }
        for (model, _) in self.driven.iter().zip(&self.config.models) {
            if let Some(b) = model.get(&pad) {
                o["pad_drive"] = json!({"state": if *b { "high" } else { "low" }});
            }
        }
        let led = self.config.pads.iter().find(|p| p.pad == pad);
        if let Some(led) = led.and_then(|p| p.led.as_ref()) {
            if endpoint == &json!(format!("dut.{led}")) {
                o["led"] = if level.logic == Some(false) {
                    "on"
                } else {
                    "off"
                }
                .into();
            }
        }
        Ok(o)
    }

    fn edge_batch(&mut self, params: &Value) -> Done<Value> {
        let cursor = params["cursor"].as_str().and_then(|s| s.parse().ok());
        let mut next: usize = cursor.ok_or_else(|| invalid("cursor is not a decimal string"))?;
        let from = match params.get("from") {
            None => 0,
            Some(v) => v
                .as_str()
                .and_then(|s| s.parse::<i64>().ok())
                .ok_or_else(|| invalid("from is not a decimal string"))?,
        };
        let mut edges = Vec::new();
        let mut more = false;
        while let Some(edge) = self.edges.get(next) {
            if edges.len() == self.config.max_batch {
                more = true;
                break;
            }
            next += 1;
            if edge["time"].as_str().and_then(|t| t.parse().ok()) >= Some(from) {
                edges.push(edge.clone());
            }
        }
        self.read = next as u64;
        let lost = if self.ran {
            std::mem::take(&mut self.config.lose)
        } else {
            0
        };
        Ok(json!({"edges": edges, "next": next.to_string(),
                  "lost": lost.to_string(), "more": more}))
    }

    fn handle(&mut self, op: &str, params: &Value) -> Done<Value> {
        let known = OPERATIONS
            .iter()
            .find(|(name, _)| *name == op && !self.config.missing.iter().any(|m| m == op));
        let Some((_, members)) = known else {
            return Err(Failure("unknown_operation", op.into()));
        };
        let object = params
            .as_object()
            .ok_or_else(|| invalid("params is not an object"))?;
        if let Some(name) = object.keys().find(|k| !members.contains(&k.as_str())) {
            return Err(invalid(format!("unknown member {name}")));
        }
        let list = |name: &str| {
            params[name]
                .as_array()
                .cloned()
                .ok_or_else(|| invalid(format!("{name} is not a list")))
        };
        let text = |name: &str| {
            params[name]
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| invalid(format!("{name} is not a string")))
        };
        let status = |sim: &Self| json!({"time": sim.now.to_string(), "state": "paused"});
        match op {
            "HELLO" => {
                if !list("versions")?.contains(&json!(1)) {
                    return Err(Failure("unsupported_version", "this is version 1".into()));
                }
                let operations: Vec<&str> = OPERATIONS
                    .iter()
                    .map(|(name, _)| *name)
                    .filter(|name| !self.config.missing.iter().any(|m| m == name))
                    .collect();
                Ok(json!({
                    "version": 1, "versions": [1], "server": "fake-sim 1",
                    "operations": operations,
                    "limits": {"max_line": "16777216",
                               "max_points": self.config.max_points.to_string()},
                    "previous": {"edge_cursor": self.read.to_string()},
                }))
            }
            "DESCRIBE" => Ok(self.describe()),
            "READY" => Ok(status(self)),
            "RESET" => {
                for i in 0..self.config.models.len() {
                    self.config.models[i].reset(self.now / PS);
                    self.driven[i].clear();
                }
                self.settle();
                Ok(status(self))
            }
            "CONNECT" => {
                let net = text("net")?;
                let pads: Vec<String> = list("endpoints")?
                    .iter()
                    .map(|e| self.pad(e))
                    .collect::<Done<_>>()?;
                self.wires.entry(net).or_default().extend(pads);
                self.settle();
                Ok(status(self))
            }
            "DISCONNECT" => {
                let pad = self.pad(&params["endpoint"])?;
                for pads in self.wires.values_mut() {
                    pads.remove(&pad);
                }
                self.settle();
                Ok(status(self))
            }
            "DRIVE" | "RELEASE" => {
                let stimulus = Stimulus::Drive {
                    source: text("source")?,
                    pad: self.pad(&params["endpoint"])?,
                    drive: match op {
                        "DRIVE" => source(&params["drive"])?,
                        _ => Source::Released,
                    },
                };
                self.schedule(self.time(params, "at")?, stimulus)?;
                Ok(status(self))
            }
            "WAVE" => {
                let name = text("source")?;
                let mut points = Vec::new();
                for track in list("tracks")? {
                    let pad = self.pad(&track["endpoint"])?;
                    for p in track["points"].as_array().into_iter().flatten() {
                        let at = self
                            .time(p, "at")?
                            .ok_or_else(|| invalid("missing field `at`"))?;
                        points.push((
                            Some(at),
                            Stimulus::Drive {
                                source: name.clone(),
                                pad: pad.clone(),
                                drive: source(&p["drive"])?,
                            },
                        ));
                    }
                }
                if points.len() > self.config.max_points {
                    return Err(Failure("too_large", "too many points".into()));
                }
                for (at, stimulus) in points {
                    self.schedule(at, stimulus)?;
                }
                Ok(status(self))
            }
            "FAULT" => {
                let f = &params["fault"];
                let kind = f["kind"].as_str().unwrap_or("");
                let fault = match kind {
                    "clear" => None,
                    "stuck_low" => Some(Fault::Stuck(false)),
                    "stuck_high" => Some(Fault::Stuck(true)),
                    "disconnect" => Some(Fault::Open),
                    other => return Err(invalid(format!("no fault {other}"))),
                };
                let fault = match fault {
                    Some(fault) => Some((self.pad(&f["endpoint"])?, fault)),
                    None => None,
                };
                let name = text("name")?;
                self.schedule(self.time(params, "at")?, Stimulus::Fault { name, fault })?;
                Ok(status(self))
            }
            "RUN_UNTIL" => {
                let until = self
                    .time(params, "until")?
                    .ok_or_else(|| invalid("until is missing"))?;
                let stop = self.run(until);
                let mut done = status(self);
                done["stop"] = stop;
                done["instructions"] = json!([]);
                Ok(done)
            }
            "OBSERVE" => {
                let seen: Vec<Value> = list("endpoints")?
                    .iter()
                    .map(|e| self.observe(e))
                    .collect::<Done<_>>()?;
                Ok(json!({"time": self.now.to_string(), "observations": seen}))
            }
            "CAPTURE" => {
                for e in list("endpoints")? {
                    let pad = self.pad(&e)?;
                    self.captured.insert(pad);
                }
                Ok(json!({"time": self.now.to_string(), "channels": []}))
            }
            _ => self.edge_batch(params),
        }
    }

    fn answer(&mut self, line: &str) -> Value {
        let fail = |id: Value, Failure(code, message)| json!({"v": 1, "id": id, "ok": false, "error": {"code": code, "message": message}});
        let Ok(request) = serde_json::from_str::<Value>(line) else {
            return fail(Value::Null, Failure("malformed", "not JSON".into()));
        };
        let id = request["id"].clone();
        if request["v"] != 1 || !id.is_string() {
            return fail(
                Value::Null,
                Failure("invalid_request", "no envelope".into()),
            );
        }
        let op = request["op"].as_str().unwrap_or("");
        match self.handle(op, &request["params"]) {
            Ok(result) => json!({"v": 1, "id": id, "ok": true, "result": result}),
            Err(failure) => fail(id, failure),
        }
    }
}

fn analog(uv: i64) -> Level {
    Level {
        // Input thresholds at 35 % and 65 % of the supply.
        logic: match uv * 100 {
            v if v < IO_UV * 35 => Some(false),
            v if v > IO_UV * 65 => Some(true),
            _ => None,
        },
        uv: Some(uv),
        ..Level::default()
    }
}

fn state(level: Level) -> &'static str {
    match level.logic {
        Some(true) => "high",
        Some(false) => "low",
        None if level.floating => "high_z",
        None => "unknown",
    }
}

fn source(drive: &Value) -> Done<Source> {
    let weak = drive["strength"] == "resistor";
    match drive["state"].as_str() {
        Some("released") => Ok(Source::Released),
        Some(level @ ("low" | "high")) if weak => Ok(Source::Weak(level == "high")),
        Some(level @ ("low" | "high")) => Ok(Source::Strong(level == "high")),
        Some("analog") => drive["microvolts"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .map(Source::Analog)
            .ok_or_else(|| invalid("microvolts is not a decimal string")),
        _ => Err(invalid(format!("no drive {drive}"))),
    }
}

/// A running stand-in. It serves one client after another and ends when
/// it is dropped.
pub struct FakeSim {
    address: String,
    log: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FakeSim {
    pub fn spawn(config: Config) -> Self {
        let mut sim = Sim::new(config);
        Self::serve(move |line| (format!("{}\n", sim.answer(line)).into_bytes(), true))
    }

    /// Answer line `n` with `replies[n]`; close after the last.
    pub fn scripted(replies: Vec<Vec<u8>>) -> Self {
        let mut replies = replies.into_iter();
        Self::serve(move |_| {
            let reply = replies.next().unwrap_or_default();
            (reply, replies.len() > 0)
        })
    }

    fn serve(mut answer: impl FnMut(&str) -> (Vec<u8>, bool) + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the port of the stand-in");
        let address = format!("tcp:{}", listener.local_addr().expect("the port"));
        let log = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen, ending) = (log.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            while let Ok((stream, _)) = listener.accept() {
                if ending.load(Ordering::SeqCst) {
                    return;
                }
                stream.set_nodelay(true).expect("send without delay");
                let mut write = stream.try_clone().expect("clone the stream");
                let mut read = BufReader::new(stream);
                for line in read.by_ref().lines() {
                    let Ok(line) = line else { break };
                    let (reply, go_on) = answer(&line);
                    seen.lock().expect("the log").push(line);
                    if write.write_all(&reply).is_err() || !go_on {
                        break;
                    }
                }
                // Closing with requests unread would reset the connection,
                // and the client could lose the last reply.
                let _ = write.shutdown(Shutdown::Write);
                let _ = std::io::copy(&mut read, &mut std::io::sink());
            }
        });
        Self {
            address,
            log,
            stop,
            thread: Some(thread),
        }
    }

    /// Where it listens, as `tcp:HOST:PORT`.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// Every request line so far.
    pub fn lines(&self) -> Vec<String> {
        self.log.lock().expect("the log").clone()
    }

    /// Every request so far.
    pub fn requests(&self) -> Vec<Value> {
        self.lines()
            .iter()
            .map(|l| serde_json::from_str(l).expect("a request is JSON"))
            .collect()
    }

    /// The parameters of every request with this operation.
    pub fn params(&self, op: &str) -> Vec<Value> {
        self.requests()
            .into_iter()
            .filter(|r| r["op"] == op)
            .map(|mut r| r["params"].take())
            .collect()
    }
}

impl Drop for FakeSim {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wakes the thread when it waits for a client. While a client is
        // still connected the thread is left to end with the process.
        if TcpStream::connect(&self.address[4..]).is_ok() {
            if let Some(thread) = self.thread.take().filter(JoinHandle::is_finished) {
                let _ = thread.join();
            }
        }
    }
}
