// SPDX-License-Identifier: GPL-2.0-or-later

//! The names of a session, from the `DESCRIBE` reply of e200-sim. There is
//! no pin database here: a name the reply does not have does not resolve.
//!
//! e200-sim lists endpoints such as `dut.PA4`, `dut.J1-4`, `dut.LED_RED`
//! and `dut.MCU-80`, each with the pad it leads to. Every endpoint of one
//! pad is the same signal here. Its net is named after the board part on
//! the pad when there is one, else after the pad: `net:LED_RED`, `net:PA4`.

use qsi_protocol::{ErrorCode, Hello, WireError, VERSION};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

/// Voltage of the pads' supply, in millivolts. The MPC57xx boards run
/// their I/O at 3.3 V; `DESCRIBE` does not report it.
const IO_MV: i64 = 3300;

/// Timed requests the client sends one by one. A waveform with more
/// changes goes as `WAVE` points instead.
pub const DEFAULT_MAX_DEFERRED: usize = 4096;

/// A lockstep quantum when the session names none.
pub(crate) const DEFAULT_QUANTUM_NS: i64 = 1_000_000;

/// Identity, limits and inventory of a session.
#[derive(Clone, Debug, Deserialize)]
pub struct Ready {
    /// The simulator, with its version.
    pub session: String,
    pub soc: String,
    #[serde(default)]
    pub machine: String,
    pub board: String,
    pub rev: String,
    pub source: String,
    /// Hash of the configuration and the endpoints.
    pub map_hash: String,
    pub codec: String,
    pub mode: String,
    pub quantum_ns: i64,
    pub strict: bool,
    pub timebase: Timebase,
    pub io_mv: i64,
    pub max_line: u64,
    pub max_deferred: u32,
    /// Most points of one `WAVE`.
    #[serde(default = "default_points")]
    pub max_points: usize,
    /// The device in the simulation: endpoints are `<device>.<name>`.
    #[serde(default = "default_device")]
    pub device: String,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default)]
    pub unsupported: Vec<Unsupported>,
    #[serde(default)]
    pub conns: Vec<Conn>,
    #[serde(default)]
    pub nets: Vec<String>,
    #[serde(default)]
    pub parts: Vec<Part>,
    #[serde(default)]
    pub pads: Vec<Pad>,
    /// `release` or `hold`: what the client does when the session ends.
    #[serde(default)]
    pub on_disconnect: Option<String>,
}

fn default_points() -> usize {
    65536
}

fn default_device() -> String {
    "dut".into()
}

/// Why a session's description could not be used.
#[derive(Debug, Error)]
pub enum ReadyError {
    #[error("the simulator's description has no {0}")]
    Missing(&'static str),
    #[error("{field} is invalid: {reason}")]
    Invalid { field: &'static str, reason: String },
}

/// Operations of the protocol and the feature names tools ask for.
const FEATURES: &[(&str, &str)] = &[
    ("DRIVE", "drive"),
    ("OBSERVE", "sample"),
    ("FAULT", "fault"),
    ("RESET", "reset"),
    ("RUN_UNTIL", "lockstep"),
    ("RUN_UNTIL", "free"),
    ("EDGE_BATCH", "edge_batch"),
    ("WAVE", "wave"),
    ("RELEASE", "on_disconnect"),
    ("DESCRIBE", "pads"),
    ("CONNECT", "wire"),
];

/// FNV-1a, 64 bits: a fixed, documented hash, so the value can be stored.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Hash of what the firmware is wired to: the configuration without its
/// resource limits, and every endpoint without the net a session put it on.
// Implements: SRS134
fn configuration_hash(describe: &Value) -> String {
    let mut config = describe["config"].clone();
    if let Some(c) = config.as_object_mut() {
        c.remove("limits");
    }
    let endpoints: Vec<Value> = describe["endpoints"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| json!([e["name"], e["pad"], e["drivable"], e["detail"]]))
        .collect();
    let text = json!([config, endpoints]).to_string();
    format!("{:016x}", fnv1a(text.as_bytes()))
}

fn is_connector(name: &str) -> bool {
    canon_conn(name).is_some()
}

/// Board parts of `describe`: endpoints that are no pad, connector pin or
/// package pin.
pub(crate) fn part_endpoints(describe: &Value) -> Vec<String> {
    describe["endpoints"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let full = e["name"].as_str()?;
            let (_, name) = full.split_once('.')?;
            let pad = e["pad"].as_str()?;
            (name != pad && !name.starts_with("MCU-") && !is_connector(name))
                .then(|| full.to_string())
        })
        .collect()
}

impl Ready {
    /// Put a session's description together.
    ///
    /// `server` is the `HELLO` result, `describe` the `DESCRIBE` result
    /// and `leds` the part endpoints that `OBSERVE` reported a light for.
    ///
    /// # Errors
    ///
    /// A description without a device, or a session request with a mode,
    /// quantum or disconnect policy that does not exist.
    // Implements: SRS134
    // Implements: SRS130
    pub fn from_session(
        server: &Value,
        describe: &Value,
        leds: &BTreeSet<String>,
        hello: &Hello,
    ) -> Result<Self, ReadyError> {
        let one_of = |field: &'static str, value: &Option<String>, all: [&str; 2]| match value {
            None => Ok(all[0].to_string()),
            Some(v) if all.contains(&v.as_str()) => Ok(v.clone()),
            Some(v) => Err(ReadyError::Invalid {
                field,
                reason: format!("{v} is not {} or {}", all[0], all[1]),
            }),
        };
        let mode = one_of("mode", &hello.mode, ["free", "lockstep"])?;
        let on_disconnect = one_of("on_disconnect", &hello.on_disconnect, ["release", "hold"])?;
        let quantum_ns = hello.quantum_ns.unwrap_or(DEFAULT_QUANTUM_NS);
        if quantum_ns <= 0 {
            return Err(ReadyError::Invalid {
                field: "quantum_ns",
                reason: format!("{quantum_ns} is not above 0"),
            });
        }

        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let device = &describe["config"]["devices"][0];
        let name = device["name"]
            .as_str()
            .ok_or(ReadyError::Missing("device"))?
            .to_string();
        let full = match device["board"].as_str() {
            Some(board) => board.to_string(),
            None => text(&device["device"]),
        };
        let (board, rev) = match full.split_once("-rev-") {
            Some((board, rev)) => (board.to_string(), rev.to_string()),
            None => (full, text(&device["revision"])),
        };

        let mut pads: Vec<Pad> = Vec::new();
        let mut parts: Vec<Part> = Vec::new();
        let mut conns: Vec<Conn> = Vec::new();
        let list = describe["endpoints"]
            .as_array()
            .ok_or(ReadyError::Missing("endpoints"))?;
        // Names of the first device only: these tools drive one controller
        // per session.
        let own: Vec<(&str, &Value)> = list
            .iter()
            .filter_map(|e| {
                let (dev, n) = e["name"].as_str()?.split_once('.')?;
                (dev == name).then_some((n, e))
            })
            .collect();
        for (n, e) in &own {
            if e["pad"].as_str() == Some(n) {
                pads.push(Pad {
                    pad: n.to_string(),
                    net: n.to_string(),
                    lqfp: None,
                    ball: None,
                });
            }
        }
        let index: BTreeMap<String, usize> = pads
            .iter()
            .enumerate()
            .map(|(i, p)| (p.pad.clone(), i))
            .collect();
        let slot = |e: &Value| e["pad"].as_str().and_then(|p| index.get(p).copied());
        for (n, e) in &own {
            let Some(i) = slot(e) else { continue };
            if let Some(pin) = n.strip_prefix("MCU-") {
                match pin.parse() {
                    Ok(number) => pads[i].lqfp = Some(number),
                    Err(_) => pads[i].ball = Some(pin.to_string()),
                }
            } else if *n != pads[i].pad && !is_connector(n) {
                let led = leds.contains(&format!("{name}.{n}"));
                if pads[i].net == pads[i].pad {
                    pads[i].net = n.to_string();
                }
                parts.push(Part {
                    id: format!("{}:{n}", if led { "led" } else { "part" }),
                    // SW and RV are the schematic designators of switches
                    // and variable resistors.
                    kind: match n {
                        _ if led => "led",
                        n if n.starts_with("SW") => "button",
                        n if n.starts_with("RV") => "pot",
                        _ => "part",
                    }
                    .into(),
                    net: pads[i].net.clone(),
                    color: led
                        .then(|| n.strip_prefix("LED_").map(str::to_ascii_lowercase))
                        .flatten(),
                });
            }
        }
        for (n, e) in own.iter().filter(|(n, _)| is_connector(n)) {
            let net = slot(e).map(|i| pads[i].net.clone());
            conns.push(Conn {
                id: n.to_string(),
                role: if net.is_some() { "signal" } else { "open" }.into(),
                net,
                detail: e["detail"].as_str().map(str::to_string),
            });
        }

        let operations: Vec<&str> = server["operations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let limit = |field: &str, default: u64| {
            qsi_protocol::count_from_wire(&server["limits"][field]).unwrap_or(default)
        };
        Ok(Ready {
            session: text(&server["server"]),
            soc: text(&device["device"]),
            machine: board.to_ascii_lowercase(),
            source: text(&server["server"]),
            map_hash: configuration_hash(describe),
            codec: format!("sil-v{VERSION}"),
            mode,
            quantum_ns,
            strict: describe["config"]["strict"].as_bool().unwrap_or(false),
            timebase: Timebase {
                unit: "ns".into(),
                clock: "virtual".into(),
                icount: true,
                ns_per_insn: None,
            },
            io_mv: IO_MV,
            max_line: limit("max_line", qsi_protocol::MAX_LINE as u64),
            max_deferred: DEFAULT_MAX_DEFERRED as u32,
            max_points: limit("max_points", 65536) as usize,
            device: name,
            features: FEATURES
                .iter()
                .filter(|(op, _)| operations.contains(op))
                .map(|(_, f)| f.to_string())
                .collect(),
            unsupported: [
                (
                    "PWM_CONFIG",
                    "e200-sim has no operation that configures a timer",
                ),
                ("FCCU_FAULT", FCCU_REASON),
            ]
            .map(|(kind, reason)| Unsupported {
                kind: kind.into(),
                reason: reason.into(),
            })
            .to_vec(),
            nets: pads.iter().map(|p| p.net.clone()).collect(),
            conns,
            parts,
            pads,
            board,
            rev,
            on_disconnect: Some(on_disconnect),
        })
    }

    /// Refuse a session with another board or configuration than `hello`
    /// expects.
    // Implements: SRS134
    pub(crate) fn check_identity(&self, hello: &Hello) -> Result<(), WireError> {
        let differs = |want: &Option<String>, got: &str| {
            want.as_deref()
                .filter(|w| !w.eq_ignore_ascii_case(got))
                .map(str::to_string)
        };
        for (what, want, got) in [
            ("board", &hello.board, &self.board),
            ("revision", &hello.rev, &self.rev),
            ("SoC", &hello.soc, &self.soc),
        ] {
            if let Some(want) = differs(want, got) {
                return Err(WireError::local(
                    ErrorCode::BoardMismatch,
                    format!("the {what} is {got}, not {want}"),
                ));
            }
        }
        if let Some(want) = differs(&hello.map_hash, &self.map_hash) {
            return Err(WireError::local(
                ErrorCode::MapMismatch,
                format!("the map hash is {}, not {want}", self.map_hash),
            ));
        }
        Ok(())
    }

    pub fn is_lockstep(&self) -> bool {
        self.mode == "lockstep"
    }

    pub fn has_feature(&self, name: &str) -> bool {
        self.features.iter().any(|f| f == name)
    }

    pub fn io_uv(&self) -> i64 {
        self.io_mv.saturating_mul(1000)
    }
}

const FCCU_REASON: &str = "e200-sim has no operation for FCCU fault inputs";

#[derive(Clone, Debug, Deserialize)]
pub struct Timebase {
    pub unit: String,
    pub clock: String,
    pub icount: bool,
    #[serde(default)]
    pub ns_per_insn: Option<i64>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Unsupported {
    #[serde(rename = "type")]
    pub kind: String,
    pub reason: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Conn {
    pub id: String,
    pub role: String,
    #[serde(default)]
    pub net: Option<String>,
    /// What the simulator says about the pin, such as the jumper that
    /// disconnects it.
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Part {
    pub id: String,
    pub kind: String,
    pub net: String,
    #[serde(default)]
    pub color: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Pad {
    pub pad: String,
    pub net: String,
    #[serde(default)]
    pub lqfp: Option<u16>,
    #[serde(default)]
    pub ball: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Endpoint {
    Net,
    Connector,
    Pad,
    Part,
    Led,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    /// Name of the signal for the client's requests and events.
    pub id: String,
    pub net: Option<String>,
    pub pad: Option<String>,
    pub lqfp: Option<u16>,
    pub ball: Option<String>,
    pub kind: Endpoint,
    pub drivable: bool,
}

#[derive(Clone, Debug)]
pub struct Inventory {
    pub ready: Ready,
}

#[derive(Debug)]
pub struct ResolveError {
    pub name: String,
    pub reason: String,
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.name, self.reason)
    }
}

impl std::error::Error for ResolveError {}

/// `J1-04` and `J1-4` name the same connector when the session has `J1-4`.
// Implements: SRS099
fn conn_ids_match(ready_id: &str, name: &str) -> bool {
    if ready_id == name {
        return true;
    }
    match (canon_conn(ready_id), canon_conn(name)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

fn canon_conn(name: &str) -> Option<String> {
    let rest = name.strip_prefix('J').or_else(|| name.strip_prefix('j'))?;
    let (bank, pin) = rest.split_once('-')?;
    if bank.is_empty() || pin.is_empty() || !bank.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let pin_digits = pin.trim_start_matches('0');
    let pin_digits = if pin_digits.is_empty() {
        "0"
    } else {
        pin_digits
    };
    if !pin.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(format!("J{bank}-{pin_digits}"))
}

impl Inventory {
    pub fn from_ready(ready: Ready) -> Self {
        Self { ready }
    }

    pub fn pin(&self, name: &str) -> Result<Resolved, ResolveError> {
        self.resolve(name)
    }

    pub fn resolve(&self, name: &str) -> Result<Resolved, ResolveError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(ResolveError {
                name: name.into(),
                reason: "empty pin name".into(),
            });
        }
        if let Some(rest) = name.strip_prefix("net:") {
            return self.by_net(name, rest);
        }
        if let Some(rest) = name.strip_prefix("pad:") {
            return self.by_pad(name, rest);
        }
        if let Some(rest) = name.strip_prefix("pin:") {
            let n: u16 = rest.parse().map_err(|_| ResolveError {
                name: name.into(),
                reason: "pin:N needs a package pin number".into(),
            })?;
            return self.by_lqfp(name, n);
        }
        if let Some(rest) = name.strip_prefix("ball:") {
            return self.by_ball(name, rest);
        }
        if let Some(rest) = name.strip_prefix("part:") {
            return self.by_part(name, rest);
        }
        if let Some(rest) = name.strip_prefix("led:") {
            return self.by_led(name, rest);
        }
        // Implements: SRS119
        if name.starts_with("fccu:") {
            return Err(ResolveError {
                name: name.into(),
                reason: FCCU_REASON.into(),
            });
        }

        let mut hits: Vec<Resolved> = Vec::new();
        if self.ready.nets.iter().any(|n| n == name) {
            hits.push(self.net_resolved(name));
        }
        if let Some(c) = self
            .ready
            .conns
            .iter()
            .find(|c| conn_ids_match(&c.id, name))
        {
            hits.push(self.conn_resolved(c));
        }
        hits.extend(
            self.pads_named(name)
                .into_iter()
                .map(|p| self.pad_resolved(p)),
        );
        if let Some(p) = self.ready.parts.iter().find(|p| part_short(&p.id) == name) {
            // The net of a part has the part's name. The part takes levels
            // and its own values, so the bare name means the part.
            hits.retain(|h| h.net.as_deref() != Some(p.net.as_str()));
            hits.push(self.part_resolved(p));
        }
        // A pad named like its net (PA3) is one endpoint, not two.
        hits.dedup_by(|a, b| a.id == b.id && a.net == b.net);
        match hits.len() {
            0 => Err(ResolveError {
                name: name.into(),
                reason: format!(
                    "no signal \"{name}\" on {} Rev. {}",
                    self.ready.board, self.ready.rev
                ),
            }),
            1 => Ok(hits.pop().unwrap()),
            _ => Err(ResolveError {
                name: name.into(),
                reason: format!(
                    "ambiguous; matches {}",
                    hits.iter()
                        .map(|h| h.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }),
        }
    }

    /// Pads, one line each, for `pin list`.
    pub fn list_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if !self.ready.pads.is_empty() {
            for pad in &self.ready.pads {
                let lqfp = pad.lqfp.map(|n| format!(" lqfp {n}")).unwrap_or_default();
                let ball = pad
                    .ball
                    .as_ref()
                    .map(|b| format!(" ball {b}"))
                    .unwrap_or_default();
                let conns = self.conns_on(&pad.net);
                lines.push(format!(
                    "{:<8} net {:<16}{}{}{}",
                    pad.pad,
                    pad.net,
                    lqfp,
                    ball,
                    if conns.is_empty() {
                        String::new()
                    } else {
                        format!(" conns {conns}")
                    }
                ));
            }
        } else {
            for net in &self.ready.nets {
                lines.push(format!("net {net}"));
            }
        }
        lines
    }

    fn conns_on(&self, net: &str) -> String {
        self.ready
            .conns
            .iter()
            .filter(|c| c.net.as_deref() == Some(net) && c.role == "signal")
            .map(|c| c.id.as_str())
            .collect::<Vec<_>>()
            .join(",")
    }

    fn by_net(&self, original: &str, net: &str) -> Result<Resolved, ResolveError> {
        if !self.ready.nets.iter().any(|n| n == net) {
            return Err(missing(original, &self.ready));
        }
        Ok(self.net_resolved(net))
    }

    fn pads_named(&self, pad: &str) -> Vec<&Pad> {
        self.ready.pads.iter().filter(|p| p.pad == pad).collect()
    }

    fn by_pad(&self, original: &str, pad: &str) -> Result<Resolved, ResolveError> {
        let hits = self.pads_named(pad);
        if hits.is_empty() {
            return Err(missing(original, &self.ready));
        }
        if hits.len() != 1 {
            return Err(ambiguous(original, hits.len()));
        }
        Ok(self.pad_resolved(hits[0]))
    }

    fn by_lqfp(&self, original: &str, n: u16) -> Result<Resolved, ResolveError> {
        let hits: Vec<&Pad> = self
            .ready
            .pads
            .iter()
            .filter(|p| p.lqfp == Some(n))
            .collect();
        match hits.len() {
            0 => Err(ResolveError {
                name: original.into(),
                reason: format!("no pad has LQFP pin {n}"),
            }),
            1 => Ok(self.pad_resolved(hits[0])),
            _ => Err(ambiguous(original, hits.len())),
        }
    }

    fn by_ball(&self, original: &str, ball: &str) -> Result<Resolved, ResolveError> {
        let hits: Vec<&Pad> = self
            .ready
            .pads
            .iter()
            .filter(|p| p.ball.as_deref() == Some(ball))
            .collect();
        match hits.len() {
            0 => Err(missing(original, &self.ready)),
            1 => Ok(self.pad_resolved(hits[0])),
            _ => Err(ambiguous(original, hits.len())),
        }
    }

    fn by_part(&self, original: &str, name: &str) -> Result<Resolved, ResolveError> {
        let id = if original.starts_with("part:") {
            original.to_string()
        } else {
            format!("part:{name}")
        };
        match self
            .ready
            .parts
            .iter()
            .find(|p| p.id == id || part_short(&p.id) == name)
        {
            Some(p) => Ok(self.part_resolved(p)),
            None => Err(missing(original, &self.ready)),
        }
    }

    fn by_led(&self, original: &str, name: &str) -> Result<Resolved, ResolveError> {
        let id = if original.starts_with("led:") {
            original.to_string()
        } else {
            format!("led:{name}")
        };
        match self
            .ready
            .parts
            .iter()
            .find(|p| p.kind == "led" && p.id == id)
        {
            Some(p) => Ok(Resolved {
                id: p.id.clone(),
                net: Some(p.net.clone()),
                pad: self.pad_on(Some(&p.net)),
                lqfp: None,
                ball: None,
                kind: Endpoint::Led,
                drivable: false,
            }),
            None => Err(missing(original, &self.ready)),
        }
    }

    fn net_resolved(&self, net: &str) -> Resolved {
        let pad = self.ready.pads.iter().find(|p| p.net == net);
        Resolved {
            id: format!("net:{net}"),
            net: Some(net.to_string()),
            pad: pad.map(|p| p.pad.clone()),
            lqfp: pad.and_then(|p| p.lqfp),
            ball: pad.and_then(|p| p.ball.clone()),
            kind: Endpoint::Net,
            drivable: true,
        }
    }

    fn pad_resolved(&self, pad: &Pad) -> Resolved {
        Resolved {
            id: format!("net:{}", pad.net),
            net: Some(pad.net.clone()),
            pad: Some(pad.pad.clone()),
            lqfp: pad.lqfp,
            ball: pad.ball.clone(),
            kind: Endpoint::Pad,
            drivable: true,
        }
    }

    fn conn_resolved(&self, c: &Conn) -> Resolved {
        Resolved {
            id: c.id.clone(),
            net: c.net.clone(),
            pad: self.pad_on(c.net.as_deref()),
            lqfp: None,
            ball: None,
            kind: Endpoint::Connector,
            drivable: c.role == "signal",
        }
    }

    fn pad_on(&self, net: Option<&str>) -> Option<String> {
        let net = net?;
        let pad = self.ready.pads.iter().find(|p| p.net == net)?;
        Some(pad.pad.clone())
    }

    /// The simulator's endpoint of `name`: the pad every alias leads to.
    ///
    /// # Errors
    ///
    /// An unknown name, or a connector pin that leads to no pad.
    // Implements: SRS130
    pub fn endpoint(&self, name: &str) -> Result<String, ResolveError> {
        let r = self.resolve(name)?;
        let pad = r.pad.or_else(|| self.pad_on(r.net.as_deref()));
        match pad {
            Some(pad) => Ok(format!("{}.{pad}", self.ready.device)),
            None => Err(ResolveError {
                name: name.into(),
                reason: self
                    .ready
                    .conns
                    .iter()
                    .find(|c| c.id == r.id)
                    .and_then(|c| c.detail.clone())
                    .unwrap_or_else(|| "it leads to no pad".into()),
            }),
        }
    }

    fn part_resolved(&self, p: &Part) -> Resolved {
        let led = p.kind == "led";
        Resolved {
            id: p.id.clone(),
            net: Some(p.net.clone()),
            pad: self.pad_on(Some(&p.net)),
            lqfp: None,
            ball: None,
            kind: if led { Endpoint::Led } else { Endpoint::Part },
            drivable: !led,
        }
    }
}

fn part_short(id: &str) -> &str {
    id.strip_prefix("part:").unwrap_or(id)
}

fn missing(name: &str, ready: &Ready) -> ResolveError {
    ResolveError {
        name: name.into(),
        reason: format!("no signal \"{name}\" on {} Rev. {}", ready.board, ready.rev),
    }
}

fn ambiguous(name: &str, n: usize) -> ResolveError {
    ResolveError {
        name: name.into(),
        reason: format!("ambiguous; {n} signals match"),
    }
}

/// Last vref reported for a net, from samples the caller kept.
#[derive(Clone, Debug, Default)]
pub struct VrefMap {
    by_net: BTreeMap<String, i64>,
}

impl VrefMap {
    pub fn note(&mut self, net: &str, vref_uv: i64) {
        self.by_net.insert(net.to_string(), vref_uv);
    }

    pub fn get(&self, net: &str) -> Option<i64> {
        self.by_net.get(net).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> Value {
        json!({"server": "e200-sim 0.1.0", "operations": ["HELLO", "DESCRIBE", "DRIVE",
               "RELEASE", "OBSERVE", "FAULT", "RUN_UNTIL", "EDGE_BATCH", "WAVE", "RESET"],
               "limits": {"max_line": "16777216", "max_points": "65536"}})
    }

    fn describe() -> Value {
        let e = |name: &str, pad: &str| json!({"name": name, "pad": pad, "drivable": true, "detail": "Drivable"});
        json!({
            "config": {"devices": [{"name": "dut", "device": "MPC5744P", "revision": "2",
                "package": "MPC5744P-LQFP144", "board": "DEVKIT-MPC5744P-rev-E1", "watchdog": true}],
                "fidelity": "functional", "strict": true, "limits": {"queued_events": "9"}},
            "endpoints": [
                e("dut.PA3", "PA3"), e("dut.PC11", "PC11"), e("dut.PE12", "PE12"), e("dut.PF12", "PF12"),
                e("dut.J1-2", "PA3"),
                {"name": "dut.J2-1", "drivable": false, "detail": "not supported: jumper J178 disconnects dut.J2-1 from the MCU"},
                e("dut.LED_RED", "PC11"), e("dut.SW1", "PF12"), e("dut.RV1", "PE12"),
                e("dut.MCU-92", "PA3"), e("dut.MCU-B12", "PC11")
            ],
            "nets": []
        })
    }

    fn ready(hello: &Hello) -> Result<Ready, ReadyError> {
        let leds = BTreeSet::from(["dut.LED_RED".to_string()]);
        Ready::from_session(&server(), &describe(), &leds, hello)
    }

    fn sample() -> Inventory {
        Inventory::from_ready(ready(&Hello::default()).unwrap())
    }

    #[test]
    fn a_session_is_described_from_the_replies() {
        let r = ready(&Hello::lockstep(5)).unwrap();
        assert_eq!(
            (r.board.as_str(), r.rev.as_str()),
            ("DEVKIT-MPC5744P", "E1")
        );
        assert_eq!(r.machine, "devkit-mpc5744p");
        assert_eq!(r.soc, "MPC5744P");
        assert!(r.is_lockstep() && r.strict);
        assert_eq!(r.quantum_ns, 5);
        assert!(r.has_feature("wave") && !r.has_feature("wire"));
        assert_eq!(r.on_disconnect.as_deref(), Some("release"));
        assert_eq!(r.io_uv(), 3_300_000);
        let kinds: Vec<_> = r
            .parts
            .iter()
            .map(|p| (p.id.as_str(), p.kind.as_str()))
            .collect();
        assert_eq!(
            kinds,
            vec![
                ("led:LED_RED", "led"),
                ("part:SW1", "button"),
                ("part:RV1", "pot")
            ]
        );
        assert_eq!(
            part_endpoints(&describe()),
            ["dut.LED_RED", "dut.SW1", "dut.RV1"]
        );

        for hello in [
            Hello {
                mode: Some("turbo".into()),
                ..Hello::default()
            },
            Hello {
                on_disconnect: Some("drop".into()),
                ..Hello::default()
            },
            Hello::lockstep(0),
        ] {
            assert!(
                matches!(ready(&hello), Err(ReadyError::Invalid { .. })),
                "{hello:?}"
            );
        }
        assert!(matches!(
            Ready::from_session(&server(), &json!({}), &BTreeSet::new(), &Hello::default()),
            Err(ReadyError::Missing("device"))
        ));
    }

    // Verifies: SRS134
    // Verifies: STD134
    #[test]
    fn the_hash_follows_the_wiring_only() {
        let base = configuration_hash(&describe());
        assert_eq!(base.len(), 16);
        let mut other = describe();
        other["config"]["limits"]["queued_events"] = json!("10");
        other["endpoints"][0]["net"] = json!("w1");
        assert_eq!(configuration_hash(&other), base);
        other["endpoints"][0]["pad"] = json!("PA9");
        assert_ne!(configuration_hash(&other), base);

        let r = ready(&Hello::default()).unwrap();
        let expect = |hash: &str| Hello {
            map_hash: Some(hash.into()),
            ..Hello::default()
        };
        assert!(r.check_identity(&expect(&base)).is_ok());
        let err = r.check_identity(&expect("0123456789abcdef")).unwrap_err();
        assert_eq!(err.code, ErrorCode::MapMismatch);
        assert!(err.message.contains(&base) && err.message.contains("0123456789abcdef"));
        let board = Hello {
            board: Some("OTHER".into()),
            ..Hello::default()
        };
        assert_eq!(
            r.check_identity(&board).unwrap_err().code,
            ErrorCode::BoardMismatch
        );
    }

    // Verifies: SRS130
    // Verifies: STD130
    #[test]
    fn every_alias_of_a_pad_is_one_signal() {
        let inv = sample();
        let pa3 = inv.pin("PA3").unwrap();
        assert_eq!(pa3.id, "net:PA3");
        assert!(pa3.drivable);
        assert_eq!(inv.pin("pin:92").unwrap().pad.as_deref(), Some("PA3"));
        assert_eq!(inv.pin("ball:B12").unwrap().net.as_deref(), Some("LED_RED"));
        assert_eq!(inv.pin("J1-2").unwrap().id, "J1-2");
        for name in ["PA3", "net:PA3", "pad:PA3", "J1-2", "J1-02", "pin:92"] {
            assert_eq!(inv.endpoint(name).unwrap(), "dut.PA3", "{name}");
        }
        for name in ["LED_RED", "net:LED_RED", "led:LED_RED", "pad:PC11", "PC11"] {
            assert_eq!(inv.endpoint(name).unwrap(), "dut.PC11", "{name}");
        }
        assert_eq!(inv.endpoint("part:SW1").unwrap(), "dut.PF12");
        assert_eq!(inv.pin("SW1").unwrap().id, "part:SW1");
        assert_eq!(inv.pin("LED_RED").unwrap().id, "net:LED_RED");
        assert!(!inv.pin("led:LED_RED").unwrap().drivable);
        assert!(inv.pin("part:SW1").unwrap().drivable);
        let err = inv.pin("nope").unwrap_err().to_string();
        assert!(err.contains("nope"), "{err}");
    }

    // Verifies: SRS099
    // Verifies: STD099
    #[test]
    fn zero_padded_connector_names_and_open_pins() {
        let inv = sample();
        assert_eq!(inv.pin("J1-02").unwrap().id, "J1-2");
        assert!(!inv.pin("J2-1").unwrap().drivable);
        let err = inv.endpoint("J2-1").unwrap_err().to_string();
        assert!(err.contains("J178"), "{err}");
    }

    // Verifies: SRS119
    // Verifies: STD119
    #[test]
    fn fccu_fault_inputs_are_refused_with_the_reason() {
        let err = sample().pin("fccu:ncf:3").unwrap_err();
        assert_eq!(err.name, "fccu:ncf:3");
        assert!(err.reason.contains("no operation"), "{}", err.reason);
    }
}
