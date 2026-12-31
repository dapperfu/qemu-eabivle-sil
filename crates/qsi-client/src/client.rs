// SPDX-License-Identifier: GPL-2.0-or-later

//! Client for e200-sim, on TCP or a Unix socket ([`Address`]).
//!
//! The simulator advances only when this client tells it to, so every
//! stimulus and every report has an exact virtual time. Host timers bound
//! only how long the client waits for the socket; they never decide when
//! anything happens on the board.
//!
//! Reference: plans/20261231_135615_e200-rs-backend.md, T04

use crate::address::{Address, Stream};
use crate::inventory::{part_endpoints, Inventory, Ready, ReadyError, ResolveError, Resolved};
use qsi_protocol::{
    count_from_wire, ns_from_wire, ns_to_wire, request_line, Action, Drive, ErrorCode, FaultKind,
    Hello, LineDecoder, Microvolts, Observe, ProtocolError, Reply, Schedule, Wave, WireError,
    MAX_LINE, VERSION,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::{debug, warn};

/// Name under which this client drives endpoints and sets faults. It is
/// one name for every session, so a later session can change or release
/// what an earlier one left with `--hold`.
const SOURCE: &str = "qsi";

/// Longest wait for the releases that end a session.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(5);

const READ_SIZE: usize = 65536;

/// Full travel of a potentiometer given as a raw value.
const POT_FULL_SCALE: i64 = 4095;

#[derive(Debug, Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
    #[error("{0}")]
    Message(String),
    #[error("the simulator closed the connection")]
    Closed,
    #[error("timed out waiting for the simulator")]
    Timeout,
    #[error(transparent)]
    Resolve(#[from] ResolveError),
    #[error(transparent)]
    Ready(#[from] ReadyError),
    /// The simulator answered with an error, or the session is not the
    /// one the user expects.
    #[error("the simulator refused the request: {0}")]
    Refused(WireError),
    /// A run ended before the time it was asked for.
    #[error("the simulation stopped at {t} ns ({reason})")]
    Stopped { t: i64, reason: String },
    /// Edges were dropped before this client read them.
    #[error("{lost} edges were lost before they were read")]
    EdgesLost { lost: u64 },
    /// A stimulus has more timed changes than the simulator queues.
    #[error("the stimulus has {needed} timed changes; the simulator queues {max}")]
    QueueCapacity { needed: u128, max: usize },
}

impl Error {
    /// The error of the simulator when it refused the request.
    pub fn refusal(&self) -> Option<&WireError> {
        match self {
            Error::Refused(e) => Some(e),
            _ => None,
        }
    }
}

/// A digital stimulus the CLI names the way an engineer does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DigitalState {
    Low,
    High,
    /// External driver disconnected.
    Z,
    OpenDrainLow,
    OpenDrainRelease,
}

impl DigitalState {
    pub fn parse(text: &str) -> Result<Self, String> {
        Ok(match text.trim().to_ascii_lowercase().as_str() {
            "0" | "low" | "l" => Self::Low,
            "1" | "high" | "h" => Self::High,
            "z" | "hz" | "hi-z" | "hiz" | "release" => Self::Z,
            "open-drain-low" | "od-low" | "odl" => Self::OpenDrainLow,
            "open-drain-release" | "od-release" | "odr" => Self::OpenDrainRelease,
            other => {
                return Err(format!(
                    "digital state is high, low, z, open-drain-low or \
                     open-drain-release, not {other}"
                ))
            }
        })
    }

    pub fn to_drive(self) -> Drive {
        match self {
            Self::Low | Self::OpenDrainLow => Drive::Strong(0),
            Self::High => Drive::Strong(1),
            Self::Z | Self::OpenDrainRelease => Drive::Release,
        }
    }
}

/// An accepted stimulus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ack {
    /// Virtual time the stimulus takes effect.
    pub t: i64,
    /// It takes effect later than now.
    pub scheduled: bool,
}

/// The board after a reset.
#[derive(Clone, Debug)]
pub struct ResetDone {
    pub t: i64,
    /// Every recorded signal as it is after the reset.
    pub signals: Vec<Observe>,
}

/// Pads that jumper wires join into one net.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WiredNet {
    pub net: String,
    pub pads: Vec<String>,
}

/// Where a schedule landed in virtual time.
#[derive(Clone, Debug)]
pub struct Submitted {
    /// Virtual time of offset 0, in nanoseconds.
    pub base_ns: i64,
    /// Virtual time at which the last step and every wave are done.
    pub end_ns: i64,
    /// The acknowledgement of each step, in schedule order.
    pub acks: Vec<Ack>,
}

/// What a request sent earlier still means when its reply arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Effect {
    None,
    Run,
    Edges,
}

/// One signal of a pad, for the events of its edges.
struct Lamp {
    id: String,
    /// It is on at a low level.
    active_low: bool,
}

pub struct Client {
    /// `None` only while the client is dropped.
    stream: Option<Stream>,
    decoder: LineDecoder,
    decoded: VecDeque<Result<Reply, ProtocolError>>,
    /// Read buffer. It is a field to keep the futures small.
    input: Vec<u8>,
    /// Bytes of requests that are not written yet.
    out: Vec<u8>,
    /// Requests without a reply, oldest first. A caller that gave up
    /// waiting leaves its request here, and its reply is still applied.
    outstanding: VecDeque<(u64, Effect)>,
    next_id: u64,
    max_send: usize,
    now: i64,
    /// The same time as the simulator wrote it, which can lie within a
    /// nanosecond.
    now_wire: String,
    pending: VecDeque<Observe>,
    event_seq: i64,
    address: Address,
    timeout: Duration,
    server: Option<Value>,
    inventory: Option<Inventory>,
    map_hash: Option<String>,
    max_events: usize,
    /// Pads whose edges are events of this session.
    watched: BTreeSet<String>,
    cursor: u64,
    lamps: BTreeMap<String, Lamp>,
    hold: bool,
    /// Pads this session drives, with the last time a drive is due.
    driven: BTreeMap<String, i64>,
    /// Faults this session set per pad, with the times they are due.
    faults: BTreeMap<String, Vec<(i64, FaultKind)>>,
}

impl Client {
    pub async fn connect(address: &Address) -> Result<Self, Error> {
        Self::connect_timeout(address, Duration::from_secs(5), Duration::from_secs(30)).await
    }

    /// `connect` bounds the wait for the socket to appear; `timeout` is
    /// the watchdog on a silent simulator. Both are host time and neither
    /// times a stimulus.
    pub async fn connect_timeout(
        address: &Address,
        connect: Duration,
        timeout: Duration,
    ) -> Result<Self, Error> {
        let deadline = tokio::time::Instant::now() + connect;
        let stream = loop {
            match address.connect().await {
                Ok(s) => break s,
                Err(e) if tokio::time::Instant::now() < deadline => {
                    debug!(error = %e, "waiting for the simulator's socket");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(e) => return Err(e.into()),
            }
        };
        Ok(Self {
            stream: Some(stream),
            decoder: LineDecoder::new(),
            decoded: VecDeque::new(),
            input: Vec::new(),
            out: Vec::new(),
            outstanding: VecDeque::new(),
            next_id: 0,
            max_send: MAX_LINE,
            now: 0,
            now_wire: "0".into(),
            pending: VecDeque::new(),
            event_seq: 0,
            address: address.clone(),
            timeout,
            server: None,
            inventory: None,
            map_hash: None,
            max_events: usize::MAX,
            watched: BTreeSet::new(),
            cursor: 0,
            lamps: BTreeMap::new(),
            hold: false,
            driven: BTreeMap::new(),
            faults: BTreeMap::new(),
        })
    }

    pub fn address(&self) -> &Address {
        &self.address
    }

    pub fn inventory(&self) -> Option<&Inventory> {
        self.inventory.as_ref()
    }

    pub fn ready(&self) -> Option<&Ready> {
        self.inventory.as_ref().map(|i| &i.ready)
    }

    /// Virtual time of the simulation, in whole nanoseconds. Only this
    /// client advances it.
    pub fn now(&self) -> i64 {
        self.now
    }

    /// The run state of the device, as `READY` names it.
    ///
    /// # Errors
    ///
    /// The connection.
    // Implements: SRS115
    pub async fn state(&mut self) -> Result<String, Error> {
        let status = self.call("READY", json!({})).await?;
        self.set_now(&status["time"])?;
        Ok(status["state"].as_str().unwrap_or("unknown").into())
    }

    pub fn is_lockstep(&self) -> bool {
        self.ready().is_some_and(Ready::is_lockstep)
    }

    /// Changes a waveform may have before it goes as one `WAVE`.
    pub fn max_deferred(&self) -> usize {
        self.ready()
            .map(|r| r.max_deferred as usize)
            .unwrap_or(crate::DEFAULT_MAX_DEFERRED)
    }

    /// Configuration hash this client expects. Every later [`hello`] that
    /// does not name its own `map_hash` uses this one, and fails with
    /// `map_mismatch` when the simulated board differs.
    ///
    /// [`hello`]: Client::hello
    pub fn set_map_hash(&mut self, map_hash: Option<String>) {
        self.map_hash = map_hash;
    }

    /// The hash set with [`Client::set_map_hash`].
    pub fn map_hash(&self) -> Option<&str> {
        self.map_hash.as_deref()
    }

    /// Start the session: identify the simulator and the board, and start
    /// recording the signals of `hello.watch`.
    ///
    /// # Errors
    ///
    /// Another client controls the simulation (`busy`), another protocol
    /// version, or another board or configuration than `hello` expects.
    // Implements: SRS134
    pub async fn hello(&mut self, mut hello: Hello) -> Result<&Inventory, Error> {
        if hello.map_hash.is_none() {
            hello.map_hash.clone_from(&self.map_hash);
        }
        let server = match self.server.clone() {
            Some(server) => server,
            None => {
                let params = json!({"versions": [VERSION], "client": "qemu-sil"});
                let server = self.call("HELLO", params).await?;
                if server["version"].as_u64() != Some(u64::from(VERSION)) {
                    return Err(ProtocolError::VersionMismatch {
                        got: server["version"].as_u64().unwrap_or(0),
                    }
                    .into());
                }
                if let Ok(max) = count_from_wire(&server["limits"]["max_line"]) {
                    self.max_send = usize::try_from(max).unwrap_or(usize::MAX);
                }
                self.server = Some(server.clone());
                server
            }
        };
        let describe = self.call("DESCRIBE", json!({})).await?;
        let parts = part_endpoints(&describe);
        let lit = if parts.is_empty() {
            Vec::new()
        } else {
            let seen = self.call("OBSERVE", json!({"endpoints": parts})).await?;
            seen["observations"].as_array().cloned().unwrap_or_default()
        };
        let leds: BTreeSet<String> = lit
            .iter()
            .filter(|o| o["led"].is_string())
            .filter_map(|o| o["endpoint"].as_str().map(str::to_string))
            .collect();
        let ready = Ready::from_session(&server, &describe, &leds, &hello)?;
        ready.check_identity(&hello).map_err(Error::Refused)?;
        if let Ok(max) = count_from_wire(&describe["config"]["limits"]["queued_events"]) {
            self.max_events = usize::try_from(max).unwrap_or(usize::MAX);
        }
        self.hold = ready.on_disconnect.as_deref() == Some("hold");
        let inventory = Inventory::from_ready(ready);
        self.lamps.clear();
        for o in &lit {
            let Some(name) = o["endpoint"].as_str().filter(|n| leds.contains(*n)) else {
                continue;
            };
            let part = name.split_once('.').map_or(name, |(_, n)| n);
            let id = format!("led:{part}");
            let pad = inventory.endpoint(&id)?;
            // A lamp that is dark at a high level or lit at a low one is
            // wired to the supply. A released pad does not tell; the
            // boards this simulator has wire their lamps to the supply.
            let active_low = !matches!(
                (o["state"].as_str(), o["led"].as_str()),
                (Some("high"), Some("on")) | (Some("low"), Some("off"))
            );
            self.lamps.insert(pad, Lamp { id, active_low });
        }
        self.watched = match &hello.watch {
            None => inventory
                .ready
                .pads
                .iter()
                .map(|p| format!("{}.{}", inventory.ready.device, p.pad))
                .collect(),
            Some(names) => names
                .iter()
                .map(|n| inventory.endpoint(n))
                .collect::<Result<_, _>>()?,
        };
        self.inventory = Some(inventory);
        let status = self.call("READY", json!({})).await?;
        self.set_now(&status["time"])?;
        self.start_recording(&server).await?;
        Ok(self.inventory.as_ref().expect("inventory was just set"))
    }

    /// Record the watched pads, from now on. Edges that an earlier client
    /// left unread are not events of this session.
    // Implements: SRS114
    async fn start_recording(&mut self, server: &Value) -> Result<(), Error> {
        if self.watched.is_empty() {
            return Ok(());
        }
        let mut cursor = self.cursor;
        if let Ok(previous) = count_from_wire(&server["previous"]["edge_cursor"]) {
            cursor = cursor.max(previous);
        }
        let after = ns_to_wire(self.now.saturating_add(1))?;
        loop {
            let params = json!({"cursor": cursor.to_string(), "from": after});
            let batch = self.call("EDGE_BATCH", params).await?;
            cursor = count_from_wire(&batch["next"])?;
            if batch["more"].as_bool() != Some(true) {
                break;
            }
        }
        self.cursor = cursor;
        let pads: Vec<&String> = self.watched.iter().collect();
        self.call("CAPTURE", json!({"endpoints": pads})).await?;
        Ok(())
    }

    /// Record the edges of `name` as well, from now on.
    ///
    /// # Errors
    ///
    /// A name that leads to no pad; the connection.
    pub async fn watch(&mut self, name: &str) -> Result<(), Error> {
        let pad = self.endpoint(name)?;
        if self.watched.is_empty() {
            self.watched.insert(pad);
            let server = self.server.clone().unwrap_or_default();
            return self.start_recording(&server).await;
        }
        if self.watched.insert(pad.clone()) {
            self.call("CAPTURE", json!({"endpoints": [pad]})).await?;
        }
        Ok(())
    }

    pub async fn discover(&mut self) -> Result<&Inventory, Error> {
        if self.inventory.is_none() {
            self.hello(Hello::default()).await?;
        }
        Ok(self.inventory.as_ref().expect("hello sets the inventory"))
    }

    fn known(&self) -> Result<&Inventory, Error> {
        self.inventory
            .as_ref()
            .ok_or_else(|| Error::Message("say HELLO before resolving pins".into()))
    }

    pub fn resolve(&self, name: &str) -> Result<Resolved, Error> {
        Ok(self.known()?.resolve(name)?)
    }

    fn endpoint(&self, name: &str) -> Result<String, Error> {
        Ok(self.known()?.endpoint(name)?)
    }

    /// A name that can be driven at the board boundary.
    pub fn resolve_drivable(&self, name: &str) -> Result<Resolved, Error> {
        let resolved = self.resolve(name)?;
        if !resolved.drivable {
            return Err(Error::Message(format!(
                "{} is not driven at the board boundary",
                resolved.id
            )));
        }
        Ok(resolved)
    }

    fn check_analog(&self, uv: Microvolts) -> Result<(), Error> {
        let max = self.known()?.ready.io_uv();
        if uv.get() < 0 || uv.get() > max {
            return Err(Error::Message(format!(
                "{} uV is outside 0 to {max} uV, the I/O supply",
                uv.get()
            )));
        }
        Ok(())
    }

    /// What a raw value of a part does to its pad: a button takes 1
    /// (pressed, high) or 0 (released), a potentiometer 0 to 4095.
    fn part_drive(&self, id: &str, value: i64) -> Result<Drive, Error> {
        let inv = self.known()?;
        let kind = inv
            .ready
            .parts
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.kind.as_str());
        match (kind, value) {
            (Some("button"), 0) => Ok(Drive::Release),
            (Some("button"), 1) => Ok(Drive::Strong(1)),
            (Some("pot"), 0..=POT_FULL_SCALE) => Ok(Drive::Analog(Microvolts(
                value * inv.ready.io_uv() / POT_FULL_SCALE,
            ))),
            (Some("button"), _) => Err(Error::Message(format!("{id} takes 0 or 1, not {value}"))),
            (Some("pot"), _) => Err(Error::Message(format!(
                "{id} takes 0 to {POT_FULL_SCALE}, not {value}"
            ))),
            _ => Err(Error::Message(format!(
                "{id} is no button or potentiometer and takes no raw value"
            ))),
        }
    }

    fn set_now(&mut self, time: &Value) -> Result<(), Error> {
        self.now = ns_from_wire(time)?;
        self.now_wire = count_from_wire(time)?.to_string();
        Ok(())
    }

    /// Time field of a stimulus, and its acknowledgement.
    fn at(&self, t: Option<i64>) -> Result<(Option<String>, Ack), Error> {
        let at = t.map(ns_to_wire).transpose()?;
        let t = t.unwrap_or(self.now);
        // The simulation may stand within a nanosecond. Its own time is
        // then "now", not the past.
        let at = at.filter(|_| t != self.now);
        Ok((
            at,
            Ack {
                t,
                scheduled: t > self.now,
            },
        ))
    }

    pub async fn drive(&mut self, id: &str, drive: Drive, t: Option<i64>) -> Result<Ack, Error> {
        let drive = match drive {
            Drive::Raw(value) => self.part_drive(id, value)?,
            other => other,
        };
        if let Drive::Analog(uv) = drive {
            self.check_analog(uv)?;
        }
        let pad = self.endpoint(id)?;
        let (at, ack) = self.at(t)?;
        let mut params = json!({"source": SOURCE, "endpoint": pad});
        if let Some(at) = at {
            params["at"] = at.into();
        }
        let op = match drive.to_wire()? {
            Some(wire) => {
                params["drive"] = wire;
                "DRIVE"
            }
            None => "RELEASE",
        };
        self.call(op, params).await?;
        self.note_drive(&pad, ack.t, op == "RELEASE");
        Ok(ack)
    }

    /// A release at or after the last drive ends the session's claim.
    fn note_drive(&mut self, pad: &str, t: i64, release: bool) {
        let last = self.driven.get(pad).copied();
        if release && t <= self.now && last.is_none_or(|l| l <= t) {
            self.driven.remove(pad);
        } else {
            self.driven
                .insert(pad.to_string(), last.map_or(t, |l| l.max(t)));
        }
    }

    pub async fn set_digital(
        &mut self,
        name: &str,
        state: DigitalState,
        t: Option<i64>,
    ) -> Result<Ack, Error> {
        let resolved = self.resolve_drivable(name)?;
        self.drive(&resolved.id, state.to_drive(), t).await
    }

    pub async fn set_many(
        &mut self,
        pairs: &[(String, DigitalState)],
        t: Option<i64>,
    ) -> Result<Vec<Ack>, Error> {
        let mut out = Vec::with_capacity(pairs.len());
        for (name, state) in pairs {
            out.push(self.set_digital(name, *state, t).await?);
        }
        Ok(out)
    }

    pub async fn release(&mut self, name: &str, t: Option<i64>) -> Result<Ack, Error> {
        self.set_digital(name, DigitalState::Z, t).await
    }

    pub async fn set_voltage(
        &mut self,
        name: &str,
        uv: Microvolts,
        t: Option<i64>,
    ) -> Result<Ack, Error> {
        let resolved = self.resolve_drivable(name)?;
        self.drive(&resolved.id, Drive::Analog(uv), t).await
    }

    pub async fn sample(&mut self, name: &str) -> Result<Observe, Error> {
        let resolved = self.resolve(name)?;
        let pad = self.endpoint(name)?;
        let endpoint = match resolved.id.strip_prefix("led:") {
            Some(part) => format!("{}.{part}", self.known()?.ready.device),
            None => pad.clone(),
        };
        let seen = self
            .call("OBSERVE", json!({"endpoints": [endpoint]}))
            .await?;
        let t = ns_from_wire(&seen["time"])?;
        let one = &seen["observations"][0];
        let mut o = self.observation(&pad, t, one)?;
        if let Some(light) = one["led"].as_str() {
            o.value = light.to_string();
        }
        o.id = resolved.id;
        o.net = resolved.net;
        Ok(o)
    }

    /// The level of a pad as these tools spell it.
    fn observation(&mut self, pad: &str, t: i64, raw: &Value) -> Result<Observe, Error> {
        let contention = raw["contention"].as_bool().unwrap_or(false);
        let uv = match &raw["microvolts"] {
            Value::Null => None,
            v => Some(Microvolts(
                v.as_str().and_then(|s| s.parse().ok()).ok_or_else(|| {
                    ProtocolError::Invalid(format!("{v} is not a voltage in microvolts"))
                })?,
            )),
        };
        let value = match raw["state"].as_str() {
            _ if contention => "conflict",
            Some("low") => "low",
            Some("high") => "high",
            Some("high_z") => "float",
            Some("unknown") if uv.is_some() => "between",
            Some("unknown") => "unknown",
            _ => {
                return Err(ProtocolError::Invalid(format!("{pad} has no known state")).into());
            }
        };
        let name = pad.split_once('.').map_or(pad, |(_, p)| p);
        let net = self
            .known()?
            .ready
            .pads
            .iter()
            .find(|p| p.pad == name)
            .map(|p| p.net.clone());
        let fault = self.faults.get(pad).and_then(|list| {
            let (_, kind) = list.iter().rev().find(|(at, _)| *at <= t)?;
            (*kind != FaultKind::None).then(|| kind.wire().to_string())
        });
        let seq = self.event_seq;
        self.event_seq += 1;
        Ok(Observe {
            seq,
            t,
            id: format!("net:{}", net.as_deref().unwrap_or(name)),
            value: value.into(),
            net,
            pad: Some(name.to_string()),
            uv,
            direction: raw["pad_drive"]["state"]
                .as_str()
                .map(|s| if s == "released" { "in" } else { "out" }.to_string()),
            function: None,
            cause: None,
            contention,
            fault,
            adc: Vec::new(),
        })
    }

    /// Apply or clear a fault of one signal.
    ///
    /// # Errors
    ///
    /// A kind the simulator does not have; the connection.
    // Implements: SRS118
    pub async fn fault(
        &mut self,
        name: &str,
        kind: FaultKind,
        mv: Option<i64>,
        t: Option<i64>,
    ) -> Result<Ack, Error> {
        let pad = self.endpoint(name)?;
        let fault = kind.to_wire(&pad)?;
        if let Some(mv) = mv {
            return Err(Error::Message(format!(
                "a {} fault takes no voltage, not {mv} mV",
                kind.wire()
            )));
        }
        let (at, ack) = self.at(t)?;
        let mut params = json!({"name": format!("{SOURCE}:{pad}"), "fault": fault});
        if let Some(at) = at {
            params["at"] = at.into();
        }
        self.call("FAULT", params).await?;
        let list = self.faults.entry(pad).or_default();
        let place = list.partition_point(|(at, _)| *at <= ack.t);
        list.insert(place, (ack.t, kind));
        Ok(ack)
    }

    /// Schedule a waveform. Its points are computed here and sent in as
    /// many requests as the simulator's limit asks for.
    // Implements: SRS113
    pub async fn wave(&mut self, name: &str, wave: &Wave, t: Option<i64>) -> Result<Ack, Error> {
        let id = self.resolve_drivable(name)?.id;
        let pad = self.endpoint(&id)?;
        wave.validate()?;
        let needed = qsi_signal::expanded_len(wave);
        if needed > self.max_events as u128 {
            return Err(Error::QueueCapacity {
                needed,
                max: self.max_events,
            });
        }
        let (_, ack) = self.at(t)?;
        let points = qsi_signal::expand_wave(wave).map_err(|e| Error::Message(e.to_string()))?;
        let mut wire = Vec::with_capacity(points.len());
        for p in &points {
            if let Drive::Analog(uv) = p.drive {
                self.check_analog(uv)?;
            }
            let at = ack
                .t
                .checked_add(p.t_offset_ns)
                .ok_or_else(|| Error::Message("the wave ends out of range".into()))?;
            // A point always has a time. One that is due now takes the time
            // of the simulator, which its own nanosecond can lie before.
            let (at, _) = self.at(Some(at))?;
            wire.push(json!({
                "at": at.unwrap_or_else(|| self.now_wire.clone()),
                "drive": p.drive.to_wire()?.unwrap_or_else(|| json!({"state": "released"})),
            }));
        }
        let max = self.known()?.ready.max_points.max(1);
        let end = ack.t.saturating_add(wave.end_ns().unwrap_or(0));
        for chunk in wire.chunks(max) {
            // Noted first: a chunk that fails may leave points behind.
            self.note_drive(&pad, end, false);
            let tracks = json!([{"endpoint": pad, "points": chunk}]);
            self.call("WAVE", json!({"source": SOURCE, "tracks": tracks}))
                .await?;
        }
        Ok(ack)
    }

    /// Release what this session drives, clear its faults and reset the
    /// device. Virtual time goes on.
    pub async fn reset_plant(&mut self) -> Result<ResetDone, Error> {
        self.let_go().await?;
        self.call("RESET", json!({})).await?;
        let pads: Vec<String> = self.watched.iter().cloned().collect();
        let mut signals = Vec::new();
        if !pads.is_empty() {
            let seen = self.call("OBSERVE", json!({"endpoints": pads})).await?;
            let t = ns_from_wire(&seen["time"])?;
            for (pad, raw) in pads
                .iter()
                .zip(seen["observations"].as_array().into_iter().flatten())
            {
                let o = self.observation(pad, t, raw)?;
                signals.extend(self.lamp_event(pad, &o));
                signals.push(o);
            }
        }
        Ok(ResetDone {
            t: self.now,
            signals,
        })
    }

    /// Join the pads of `from` and `to` with a wire. The wire has no
    /// direction, and it stays when the session ends.
    ///
    /// # Errors
    ///
    /// A delay: the simulator joins pads into one net and has no delay
    /// line. A name that leads to no pad; the connection.
    // Implements: SRS116
    pub async fn wire_add(
        &mut self,
        from: &str,
        to: &str,
        delay_ns: Option<i64>,
    ) -> Result<WiredNet, Error> {
        if let Some(delay) = delay_ns.filter(|d| *d != 0) {
            return Err(Error::Message(format!(
                "e200-sim joins wires into one net and cannot delay by {delay} ns"
            )));
        }
        let ends = [self.endpoint(from)?, self.endpoint(to)?];
        if ends[0] == ends[1] {
            return Err(Error::Message(format!("{from} and {to} are the same pad")));
        }
        let short = |e: &str| e.split_once('.').map_or(e, |(_, p)| p).to_string();
        let old = self.wire_list().await?;
        let net = old
            .iter()
            .find(|n| ends.iter().any(|e| n.pads.contains(&short(e))))
            .map_or_else(
                || format!("wire:{}-{}", short(&ends[0]), short(&ends[1])),
                |n| n.net.clone(),
            );
        self.call("CONNECT", json!({"net": net, "endpoints": ends}))
            .await?;
        let all = self.wire_list().await?;
        all.into_iter()
            .find(|n| n.net == net)
            .ok_or_else(|| Error::Message(format!("the simulator does not list the new net {net}")))
    }

    /// The nets that wires make now.
    // Implements: SRS116
    pub async fn wire_list(&mut self) -> Result<Vec<WiredNet>, Error> {
        let describe = self.call("DESCRIBE", json!({})).await?;
        let device = self.known()?.ready.device.clone();
        let mut nets: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for e in describe["endpoints"].as_array().into_iter().flatten() {
            let (Some(net), Some(name), Some(pad)) =
                (e["net"].as_str(), e["name"].as_str(), e["pad"].as_str())
            else {
                continue;
            };
            if name == format!("{device}.{pad}") {
                nets.entry(net.into()).or_default().push(pad.into());
            }
        }
        Ok(nets
            .into_iter()
            .filter(|(_, pads)| pads.len() > 1)
            .map(|(net, pads)| WiredNet { net, pads })
            .collect())
    }

    /// Take the pad of `to` off the net it shares with `from`.
    // Implements: SRS116
    pub async fn wire_rm(&mut self, from: &str, to: &str) -> Result<(), Error> {
        let pads = [self.endpoint(from)?, self.endpoint(to)?];
        let joined = self.wire_list().await?.iter().any(|n| {
            pads.iter().all(|e| {
                n.pads
                    .iter()
                    .any(|p| e.split_once('.').is_some_and(|(_, q)| q == p))
            })
        });
        if !joined {
            return Err(Error::Message(format!("no wire joins {from} and {to}")));
        }
        self.call("DISCONNECT", json!({"endpoint": pads[1]}))
            .await?;
        Ok(())
    }

    /// Send every step of `schedule` with its virtual time. Offset 0 is
    /// now, where the simulation stands: the same schedule at the same
    /// time sends the same requests.
    pub async fn submit(&mut self, schedule: &Schedule) -> Result<Submitted, Error> {
        let needed = schedule.deferred_len();
        if needed > self.max_events {
            return Err(Error::QueueCapacity {
                needed: needed as u128,
                max: self.max_events,
            });
        }
        let base_ns = self.now;
        let end_ns = base_ns
            .checked_add(schedule.end_ns())
            .ok_or_else(|| Error::Message("schedule end out of range".into()))?;
        let mut acks = Vec::with_capacity(schedule.steps().len());
        for step in schedule.steps() {
            let t = Some(Schedule::time_of(step, base_ns)?);
            acks.push(match &step.action {
                Action::Drive(drive) => self.drive(&step.id, drive.clone(), t).await?,
                Action::Fault { kind, mv } => self.fault(&step.id, *kind, *mv, t).await?,
                Action::Wave(wave) => self.wave(&step.id, wave, t).await?,
            });
        }
        Ok(Submitted {
            base_ns,
            end_ns,
            acks,
        })
    }

    fn quantum(&self) -> i64 {
        self.ready()
            .map(|r| r.quantum_ns)
            .unwrap_or(crate::inventory::DEFAULT_QUANTUM_NS)
            .max(1)
    }

    /// Advance to virtual time `t`, one quantum at a time, so that the
    /// edges of each stay few. Returns at once when `t` has passed.
    // Implements: SRS117
    pub async fn wait_until(&mut self, t: i64) -> Result<(), Error> {
        while self.now < t {
            let next = self.now.saturating_add(self.quantum()).min(t);
            self.step(Some(next)).await?;
        }
        Ok(())
    }

    /// Advance once, to `until` or by one quantum, and read the edges on
    /// the way. Returns the virtual time reached.
    ///
    /// # Errors
    ///
    /// [`Error::Stopped`] when the simulation stopped earlier, for example
    /// at a register the model does not have. The edges up to there are
    /// pending.
    // Implements: SRS114
    // Implements: SRS126
    // Implements: SRS129
    pub async fn step(&mut self, until: Option<i64>) -> Result<i64, Error> {
        let until = until.unwrap_or_else(|| self.now.saturating_add(self.quantum()));
        if until < self.now {
            return Err(Error::Refused(WireError::local(
                ErrorCode::TimeInPast,
                format!("{until} ns is before now, {} ns", self.now),
            )));
        }
        let run = if until == self.now {
            // Within the same nanosecond there is nothing to run.
            Ok(json!({"stop": {"reason": "time_reached"}}))
        } else {
            let params = json!({"until": ns_to_wire(until)?});
            let id = self.enqueue("RUN_UNTIL", params, Effect::Run)?;
            self.reply_to(id).await
        };
        let edges = if self.watched.is_empty() {
            Ok(())
        } else {
            self.read_edges().await
        };
        let run = run?;
        edges?;
        let stop = &run["stop"];
        if stop["reason"].as_str() != Some("time_reached") {
            return Err(Error::Stopped {
                t: self.now,
                reason: stop_text(stop),
            });
        }
        Ok(self.now)
    }

    async fn read_edges(&mut self) -> Result<(), Error> {
        loop {
            let params = json!({"cursor": self.cursor.to_string()});
            let id = self.enqueue("EDGE_BATCH", params, Effect::Edges)?;
            let batch = self.reply_to(id).await?;
            let lost = count_from_wire(&batch["lost"])?;
            if lost > 0 {
                return Err(Error::EdgesLost { lost });
            }
            if batch["more"].as_bool() != Some(true) {
                return Ok(());
            }
        }
    }

    /// The next edge of a watched signal. Advances the simulation by one
    /// quantum at a time until there is one. The caller may give up
    /// waiting at any point; nothing is lost.
    pub async fn next_event(&mut self) -> Result<Observe, Error> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Ok(event);
            }
            self.step(None).await?;
        }
    }

    pub fn drain_pending(&mut self) -> Vec<Observe> {
        self.pending.drain(..).collect()
    }

    /// The light of the lamp on `pad`, when it has one.
    fn lamp_event(&mut self, pad: &str, o: &Observe) -> Option<Observe> {
        let lamp = self.lamps.get(pad)?;
        let lit = if lamp.active_low { "low" } else { "high" };
        let mut light = o.clone();
        light.id.clone_from(&lamp.id);
        light.value = if o.value == lit { "on" } else { "off" }.into();
        light.seq = self.event_seq;
        self.event_seq += 1;
        Some(light)
    }

    /// Update the session from a reply, also when nobody waits for it.
    fn apply(&mut self, effect: Effect, result: &Value) -> Result<(), Error> {
        match effect {
            Effect::None => {}
            Effect::Run => self.set_now(&result["time"])?,
            Effect::Edges => {
                self.cursor = count_from_wire(&result["next"])?;
                for edge in result["edges"].as_array().into_iter().flatten() {
                    let pad = edge["endpoint"].as_str().unwrap_or_default().to_string();
                    if !self.watched.contains(&pad) {
                        continue;
                    }
                    let t = ns_from_wire(&edge["time"])?;
                    let o = self.observation(&pad, t, edge)?;
                    let light = self.lamp_event(&pad, &o);
                    self.pending.push_back(o);
                    self.pending.extend(light);
                }
            }
        }
        Ok(())
    }

    async fn call(&mut self, op: &str, params: Value) -> Result<Value, Error> {
        let id = self.enqueue(op, params, Effect::None)?;
        self.reply_to(id).await
    }

    fn enqueue(&mut self, op: &str, params: Value, effect: Effect) -> Result<u64, Error> {
        let id = self.next_id;
        let line = request_line(id, op, params, self.max_send)?;
        self.next_id += 1;
        debug!(%line, "sil out");
        self.out.extend_from_slice(line.as_bytes());
        self.out.push(b'\n');
        self.outstanding.push_back((id, effect));
        Ok(id)
    }

    /// Wait for the reply to request `id`. Replies to earlier requests
    /// that nobody waits for any more are applied on the way.
    // Implements: SRS133
    async fn reply_to(&mut self, id: u64) -> Result<Value, Error> {
        loop {
            let reply = self.recv().await?;
            if let Some((got, result)) = self.accept(reply)? {
                if got == id {
                    return result.map_err(Error::Refused);
                }
                if let Err(e) = result {
                    warn!(error = %e, "an abandoned request failed");
                }
            }
        }
    }

    /// Match a reply with its request.
    #[allow(clippy::type_complexity)]
    fn accept(&mut self, reply: Reply) -> Result<Option<(u64, Result<Value, WireError>)>, Error> {
        let Some(name) = reply.id else {
            // The simulator could not read a request, or takes no client.
            return Err(match reply.result {
                Err(e) => Error::Refused(e),
                Ok(_) => ProtocolError::Invalid("a reply names no request".into()).into(),
            });
        };
        let (id, effect) = match self.outstanding.front() {
            Some((id, effect)) if id.to_string() == name => (*id, *effect),
            _ => return Err(ProtocolError::UnknownId { id: name }.into()),
        };
        self.outstanding.pop_front();
        match &reply.result {
            Ok(result) => self.apply(effect, result)?,
            Err(e) => {
                if let (Effect::Run, Some(t)) = (effect, e.t) {
                    self.now = t;
                    self.now_wire = ns_to_wire(t)?;
                }
            }
        }
        Ok(Some((id, reply.result)))
    }

    /// Every await here is safe to abandon: written bytes leave `out`,
    /// and read bytes are in the decoder.
    async fn recv(&mut self) -> Result<Reply, Error> {
        let deadline = tokio::time::Instant::now() + self.timeout;
        while !self.out.is_empty() {
            let stream = self.stream.as_mut().ok_or(Error::Closed)?;
            let n = match tokio::time::timeout_at(deadline, stream.write(&self.out)).await {
                Err(_) => return Err(Error::Timeout),
                Ok(Ok(0)) => return Err(Error::Closed),
                Ok(Ok(n)) => n,
                Ok(Err(e)) if is_hang_up(&e) => {
                    // The reason, such as `busy`, may be there to read.
                    self.out.clear();
                    break;
                }
                Ok(Err(e)) => return Err(e.into()),
            };
            self.out.drain(..n);
        }
        loop {
            if let Some(result) = self.decoded.pop_front() {
                return Ok(result?);
            }
            let stream = self.stream.as_mut().ok_or(Error::Closed)?;
            self.input.clear();
            self.input.reserve(READ_SIZE);
            let n = tokio::time::timeout_at(deadline, stream.read_buf(&mut self.input))
                .await
                .map_err(|_| Error::Timeout)??;
            if n == 0 {
                self.decoder.finish()?;
                return Err(Error::Closed);
            }
            let replies = self.decoder.push(&self.input);
            self.decoded.extend(replies);
        }
    }

    /// The requests that undo this session's drives and faults. A drive
    /// that is still to come is released at its time as well.
    // Implements: SRS120
    fn let_go_requests(&mut self) -> Vec<(&'static str, Value)> {
        let mut out = Vec::new();
        for (pad, list) in std::mem::take(&mut self.faults) {
            let last = list.last().map_or(0, |(at, _)| *at);
            let name = format!("{SOURCE}:{pad}");
            let clear = json!({"name": name, "fault": {"kind": "clear"}});
            out.extend(self.now_and_at("FAULT", clear, last));
        }
        for (pad, last) in std::mem::take(&mut self.driven) {
            let release = json!({"source": SOURCE, "endpoint": pad});
            out.extend(self.now_and_at("RELEASE", release, last));
        }
        out
    }

    fn now_and_at(&self, op: &'static str, params: Value, last: i64) -> Vec<(&'static str, Value)> {
        let mut out = vec![(op, params.clone())];
        if last > self.now {
            if let Ok(at) = ns_to_wire(last) {
                let mut later = params;
                later["at"] = at.into();
                out.push((op, later));
            }
        }
        out
    }

    async fn let_go(&mut self) -> Result<(), Error> {
        for (op, params) in self.let_go_requests() {
            self.call(op, params).await?;
        }
        Ok(())
    }

    /// End the session. Without `hold` this releases every signal it
    /// drives and clears every fault it set. Dropping the client does the
    /// same, but cannot report an error.
    ///
    /// # Errors
    ///
    /// The connection or a refusal.
    pub async fn close(mut self) -> Result<(), Error> {
        if self.hold {
            return Ok(());
        }
        self.let_go().await
    }
}

impl Drop for Client {
    // Implements: SRS120
    fn drop(&mut self) {
        if self.hold || (self.driven.is_empty() && self.faults.is_empty()) {
            return;
        }
        for (op, params) in self.let_go_requests() {
            if let Err(e) = self.enqueue(op, params, Effect::None) {
                warn!(error = %e, "a signal stays driven");
            }
        }
        // Requests without a reply are discarded when the connection
        // closes, so this waits for the replies.
        let Some(stream) = self.stream.take() else {
            return;
        };
        if let Err(e) = self.finish(stream) {
            warn!(error = %e, "the session ended before its signals were released");
        }
    }
}

impl Client {
    fn finish(&mut self, stream: Stream) -> Result<(), Error> {
        let mut stream = stream.into_blocking(RELEASE_TIMEOUT)?;
        let deadline = std::time::Instant::now() + RELEASE_TIMEOUT;
        stream.write_all(&std::mem::take(&mut self.out))?;
        let mut buf = vec![0u8; READ_SIZE];
        loop {
            while let Some(reply) = self.decoded.pop_front() {
                if let Some((_, Err(e))) = self.accept(reply?)? {
                    warn!(error = %e, "a release was refused");
                }
            }
            if self.outstanding.is_empty() {
                return Ok(());
            }
            if std::time::Instant::now() >= deadline {
                return Err(Error::Timeout);
            }
            let n = stream.read(&mut buf)?;
            if n == 0 {
                return Err(Error::Closed);
            }
            let replies = self.decoder.push(&buf[..n]);
            self.decoded.extend(replies);
        }
    }
}

/// A write that failed because the peer left. TCP reports it in other
/// words than a Unix socket.
fn is_hang_up(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset};
    matches!(e.kind(), BrokenPipe | ConnectionAborted | ConnectionReset)
}

/// The `stop` of a run in one line: its reason, then its other members.
fn stop_text(stop: &Value) -> String {
    let mut text = stop["reason"].as_str().unwrap_or("no reason").to_string();
    for (name, value) in stop.as_object().into_iter().flatten() {
        match value {
            _ if name == "reason" => {}
            Value::String(s) if name == "message" => text.push_str(&format!(": {s}")),
            Value::String(s) => text.push_str(&format!(", {name} {s}")),
            other => text.push_str(&format!(", {name} {other}")),
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    // Verifies: SRS126
    // Verifies: STD126
    #[test]
    fn a_stop_is_told_with_its_details() {
        assert_eq!(
            stop_text(&json!({"reason": "unsupported", "message": "register 0x40"})),
            "unsupported: register 0x40"
        );
        assert_eq!(
            stop_text(&json!({"reason": "breakpoint", "pc": 16})),
            "breakpoint, pc 16"
        );
        assert_eq!(stop_text(&Value::Null), "no reason");
    }
}
