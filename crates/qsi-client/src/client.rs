// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

//! Client for protocol version 2, on TCP or a Unix socket ([`Address`]).
//!
//! Every stimulus is placed in QEMU's virtual time. Host timers bound
//! only how long the client waits for the socket (a watchdog); they never
//! decide when anything happens on the board.

use crate::address::{Address, ReadHalf, WriteHalf};
use crate::inventory::{Inventory, Ready, ReadyError, ResolveError, Resolved};
use qsi_protocol::{
    hello_line, reset_line, sample_line, wire_line, Continue, Drive, FaultKind, Frame, Hello,
    LineDecoder, MessageKind, Observe, ProtocolError, Schedule, SeqTracker, Wave, WireError,
};
use serde_json::Value;
use std::collections::VecDeque;
use std::time::Duration;
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::debug;

/// `E200_SIL_MAX_DEFERRED` (`include/hw/misc/e200_sil.h:32` in QEMU at
/// 76697269af), used only before READY has reported `max_deferred`.
pub const DEFAULT_MAX_DEFERRED: usize = 4096;

#[derive(Debug, Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
    #[error("{0}")]
    Message(String),
    #[error("QEMU closed the harness connection")]
    Closed,
    #[error("timed out waiting for the harness")]
    Timeout,
    #[error(transparent)]
    Resolve(#[from] ResolveError),
    #[error(transparent)]
    Ready(#[from] ReadyError),
    /// QEMU answered ERROR; the request had no effect.
    #[error("QEMU refused the request: {0}")]
    Refused(WireError),
    /// A schedule needs more deferred-queue entries than READY offers.
    #[error("the schedule needs {needed} deferred requests; the bridge queue holds {max}")]
    QueueCapacity { needed: usize, max: usize },
}

impl Error {
    /// The bridge's error code when QEMU refused the request.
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

/// What QEMU reported, one item per message. An `EDGE_BATCH` arrives as
/// the messages it carries, each with its own seq and virtual time.
#[derive(Clone, Debug)]
pub enum Event {
    Observe(Observe),
    Sync {
        seq: i64,
        t: i64,
        boundary: i64,
        events: u64,
        stopped: Option<String>,
    },
    Diag {
        seq: i64,
        t: i64,
        code: String,
        message: String,
        raw: Value,
    },
    ResetDone {
        seq: i64,
        t: i64,
        cause: String,
        signals: Vec<Observe>,
    },
    /// An ERROR that answers no request this client is waiting for.
    Refusal(WireError),
    /// ACKs for no pending request, READY, and message types this client
    /// does not know.
    Other(Frame),
}

/// Where a schedule landed in virtual time.
#[derive(Clone, Debug)]
pub struct Submitted {
    /// Virtual time of offset 0, in nanoseconds.
    pub base_ns: i64,
    /// Virtual time at which the last step and every wave are done.
    pub end_ns: i64,
    /// The ACK of each step, in schedule order.
    pub acks: Vec<Frame>,
}

pub struct Client {
    write: WriteHalf,
    read: ReadHalf,
    decoder: LineDecoder,
    decoded: VecDeque<Result<Frame, ProtocolError>>,
    seqs: SeqTracker,
    seq: i64,
    latest_t: Option<i64>,
    pending: VecDeque<Event>,
    address: Address,
    timeout: Duration,
    inventory: Option<Inventory>,
    sync: Option<Event>,
    map_hash: Option<String>,
}

impl Client {
    pub async fn connect(address: &Address) -> Result<Self, Error> {
        Self::connect_timeout(address, Duration::from_secs(5), Duration::from_secs(30)).await
    }

    /// `connect` bounds the wait for the socket to appear; `timeout` is
    /// the watchdog on a silent harness. Both are host time and neither
    /// times a stimulus.
    pub async fn connect_timeout(
        address: &Address,
        connect: Duration,
        timeout: Duration,
    ) -> Result<Self, Error> {
        let deadline = tokio::time::Instant::now() + connect;
        let (read, write) = loop {
            match address.connect().await {
                Ok(s) => break s,
                Err(e) if tokio::time::Instant::now() < deadline => {
                    debug!(error = %e, "waiting for harness socket");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(e) => return Err(e.into()),
            }
        };
        Ok(Self {
            write,
            read,
            decoder: LineDecoder::new(),
            decoded: VecDeque::new(),
            seqs: SeqTracker::new(),
            seq: 0,
            latest_t: None,
            pending: VecDeque::new(),
            address: address.clone(),
            timeout,
            inventory: None,
            sync: None,
            map_hash: None,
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

    pub fn last_sync(&self) -> Option<&Event> {
        self.sync.as_ref()
    }

    /// Virtual time of the last SYNC: where a stopped lockstep machine is.
    pub fn sync_t(&self) -> Option<i64> {
        match &self.sync {
            Some(Event::Sync { t, .. }) => Some(*t),
            _ => None,
        }
    }

    /// The latest virtual time QEMU stamped on any message received.
    pub fn latest_t(&self) -> Option<i64> {
        self.latest_t
    }

    pub fn is_lockstep(&self) -> bool {
        self.ready().is_some_and(Ready::is_lockstep)
    }

    /// Entries of the bridge's deferred queue, from READY.
    pub fn max_deferred(&self) -> usize {
        self.ready()
            .map(|r| r.max_deferred as usize)
            .unwrap_or(DEFAULT_MAX_DEFERRED)
    }

    /// Netlist hash this client expects. Every later HELLO that does not
    /// name its own `map_hash` carries this one, so a machine started
    /// with `sil-strict=on` accepts the session and any machine refuses
    /// it with `map_mismatch` when the board's netlist differs.
    pub fn set_map_hash(&mut self, map_hash: Option<String>) {
        self.map_hash = map_hash;
    }

    /// The netlist hash set with [`Client::set_map_hash`].
    pub fn map_hash(&self) -> Option<&str> {
        self.map_hash.as_deref()
    }

    // Implements: SRS027
    pub async fn hello(&mut self, mut hello: Hello) -> Result<&Inventory, Error> {
        if hello.map_hash.is_none() {
            hello.map_hash.clone_from(&self.map_hash);
        }
        let seq = self.next_seq();
        let reply = self.request_raw(&hello_line(seq, &hello)?).await?;
        if reply.kind != "READY" {
            return Err(Error::Message(format!(
                "expected READY, got {}",
                reply.kind
            )));
        }
        let ready = Ready::from_value(&reply.raw)?;
        let lockstep = ready.is_lockstep();
        self.inventory = Some(Inventory::from_ready(ready));
        if lockstep {
            let sync = self.wait_sync().await?;
            self.sync = Some(sync);
        }
        Ok(self.inventory.as_ref().expect("inventory was just set"))
    }

    pub async fn discover(&mut self) -> Result<&Inventory, Error> {
        if self.inventory.is_none() {
            self.hello(Hello::default()).await?;
        }
        Ok(self.inventory.as_ref().expect("HELLO sets the inventory"))
    }

    pub fn resolve(&self, name: &str) -> Result<Resolved, Error> {
        let inv = self
            .inventory
            .as_ref()
            .ok_or_else(|| Error::Message("say HELLO before resolving pins".into()))?;
        Ok(inv.resolve(name)?)
    }

    /// A name that QEMU accepts in `DRIVE` and `WAVE`.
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

    pub async fn drive(&mut self, id: &str, drive: Drive, t: Option<i64>) -> Result<Frame, Error> {
        let seq = self.next_seq();
        self.request_raw(&drive.line(seq, id, t)?).await
    }

    pub async fn set_digital(
        &mut self,
        name: &str,
        state: DigitalState,
        t: Option<i64>,
    ) -> Result<Frame, Error> {
        let resolved = self.resolve_drivable(name)?;
        self.drive(&resolved.id, state.to_drive(), t).await
    }

    pub async fn set_many(
        &mut self,
        pairs: &[(String, DigitalState)],
        t: Option<i64>,
    ) -> Result<Vec<Frame>, Error> {
        let mut out = Vec::with_capacity(pairs.len());
        for (name, state) in pairs {
            out.push(self.set_digital(name, *state, t).await?);
        }
        Ok(out)
    }

    pub async fn release(&mut self, name: &str, t: Option<i64>) -> Result<Frame, Error> {
        self.set_digital(name, DigitalState::Z, t).await
    }

    pub async fn set_voltage(
        &mut self,
        name: &str,
        uv: qsi_protocol::Microvolts,
        t: Option<i64>,
    ) -> Result<Frame, Error> {
        let resolved = self.resolve_drivable(name)?;
        if let Some(ready) = self.ready() {
            let max = ready.io_uv();
            if uv.get() < 0 || uv.get() > max {
                return Err(Error::Message(format!(
                    "{} uV is outside 0 to {max} uV, the I/O supply",
                    uv.get()
                )));
            }
        }
        self.drive(&resolved.id, Drive::Analog(uv), t).await
    }

    pub async fn sample(&mut self, name: &str) -> Result<Observe, Error> {
        let resolved = self.resolve(name)?;
        let seq = self.next_seq();
        let reply = self
            .request_raw(&sample_line(seq, &resolved.id, None)?)
            .await?;
        if reply.kind != "SAMPLE_RESULT" {
            return Err(Error::Message(format!(
                "expected SAMPLE_RESULT, got {}",
                reply.kind
            )));
        }
        reply
            .observe()
            .ok_or_else(|| Error::Message("SAMPLE_RESULT has no value".into()))
    }

    pub async fn fault(
        &mut self,
        name: &str,
        kind: FaultKind,
        mv: Option<i64>,
        t: Option<i64>,
    ) -> Result<Frame, Error> {
        let resolved = self.resolve(name)?;
        let seq = self.next_seq();
        self.request_raw(&kind.line(seq, &resolved.id, mv, t)?)
            .await
    }

    pub async fn wave(&mut self, name: &str, wave: &Wave, t: Option<i64>) -> Result<Frame, Error> {
        let resolved = self.resolve_drivable(name)?;
        wave.validate()?;
        let seq = self.next_seq();
        self.request_raw(&wave.line(seq, &resolved.id, t)?).await
    }

    pub async fn reset_plant(&mut self) -> Result<Frame, Error> {
        let seq = self.next_seq();
        self.request_raw(&reset_line(seq)?).await
    }

    /// Install a jumper that copies `from` onto `to` in virtual time.
    // Implements: SRS097
    pub async fn wire_add(
        &mut self,
        from: &str,
        to: &str,
        delay_ns: Option<i64>,
    ) -> Result<Frame, Error> {
        let from = self.resolve(from)?.id;
        let to = self.resolve(to)?.id;
        let seq = self.next_seq();
        self.request_raw(&wire_line(seq, "add", Some(&from), Some(&to), delay_ns)?)
            .await
    }

    /// List the jumpers the bridge currently holds.
    // Implements: SRS097
    pub async fn wire_list(&mut self) -> Result<Frame, Error> {
        let seq = self.next_seq();
        self.request_raw(&wire_line(seq, "list", None, None, None)?)
            .await
    }

    /// Remove the jumper from `from` to `to`.
    // Implements: SRS097
    pub async fn wire_rm(&mut self, from: &str, to: &str) -> Result<Frame, Error> {
        let from = self.resolve(from)?.id;
        let to = self.resolve(to)?.id;
        let seq = self.next_seq();
        self.request_raw(&wire_line(seq, "rm", Some(&from), Some(&to), None)?)
            .await
    }

    /// QEMU's virtual time now, from an immediate SAMPLE of `probe` (a
    /// protocol id). In lockstep the machine is stopped and this is the
    /// last SYNC's time, with no request sent.
    pub async fn virtual_now(&mut self, probe: &str) -> Result<i64, Error> {
        if self.is_lockstep() {
            if let Some(t) = self.sync_t() {
                return Ok(t);
            }
        }
        let seq = self.next_seq();
        let reply = self.request_raw(&sample_line(seq, probe, None)?).await?;
        reply
            .t
            .ok_or_else(|| Error::Message("SAMPLE_RESULT has no virtual time".into()))
    }

    /// Send every step of `schedule` with its virtual time.
    ///
    /// In lockstep the base is the last SYNC, where the machine stands,
    /// and every step goes with `t = base + offset`: the same schedule at
    /// the same SYNC sends the same bytes. In free mode the machine runs
    /// on while requests travel, so a step at offset 0 goes as "now" and
    /// the ACK's `t` (stamped by `sil_msg()` as the request takes effect,
    /// `hw/misc/e200_sil.c:152-161` at 76697269af) becomes the base;
    /// without one, an immediate SAMPLE fixes the base. A later step whose
    /// time has already passed is refused by QEMU with `late`, never
    /// moved. A schedule that needs more deferred-queue entries than
    /// READY's `max_deferred` is refused before anything is sent.
    pub async fn submit(&mut self, schedule: &Schedule) -> Result<Submitted, Error> {
        let needed = schedule.deferred_len();
        let max = self.max_deferred();
        if needed > max {
            return Err(Error::QueueCapacity { needed, max });
        }
        let Some(first) = schedule.steps().first() else {
            let base = match self.sync_t() {
                Some(t) if self.is_lockstep() => t,
                _ => self.latest_t.unwrap_or(0),
            };
            return Ok(Submitted {
                base_ns: base,
                end_ns: base.saturating_add(schedule.end_ns()),
                acks: Vec::new(),
            });
        };
        let lockstep = self.is_lockstep();
        let mut base = if lockstep || first.offset_ns > 0 {
            Some(self.virtual_now(&first.id).await?)
        } else {
            None
        };
        let mut acks = Vec::with_capacity(schedule.steps().len());
        for step in schedule.steps() {
            let t = match base {
                Some(b) if lockstep || step.offset_ns > 0 => Some(Schedule::time_of(step, b)?),
                _ => None,
            };
            let seq = self.next_seq();
            let ack = match self.request_raw(&step.line(seq, t)?).await {
                Ok(ack) => ack,
                Err(Error::Refused(err))
                    if !lockstep && err.code == qsi_protocol::ErrorCode::Late =>
                {
                    // Free mode: apply now rather than fail a schedule
                    // whose stamp the running machine already passed.
                    let seq = self.next_seq();
                    self.request_raw(&step.line(seq, None)?).await?
                }
                Err(e) => return Err(e),
            };
            if base.is_none() {
                base =
                    Some(ack.t.ok_or_else(|| {
                        Error::Message(format!("{} has no virtual time", ack.kind))
                    })?);
            }
            acks.push(ack);
        }
        let base_ns = base.expect("the first step fixes the base");
        Ok(Submitted {
            base_ns,
            end_ns: base_ns
                .checked_add(schedule.end_ns())
                .ok_or_else(|| Error::Message("schedule end out of range".into()))?,
            acks,
        })
    }

    /// Return once QEMU's virtual time has reached `t`.
    ///
    /// Lockstep: CONTINUE quantum by quantum (`until` capped at `t`), so
    /// each quantum's EDGE_BATCH stays small. Free: a SAMPLE of `probe`
    /// timed at `t`; QEMU answers it from its virtual clock when `t`
    /// comes (`sil_op_timed()` defers it without an ACK,
    /// `e200_sil.c:769-806`), or with `late` if `t` has passed. Events
    /// that arrive meanwhile are kept for [`Client::drain_pending`]. The
    /// host-time watchdog is the client timeout plus the virtual time
    /// still to go; it only catches a harness that stopped answering.
    pub async fn wait_until(&mut self, t: i64, probe: &str) -> Result<(), Error> {
        if self.is_lockstep() {
            let quantum = self.ready().map(|r| r.quantum_ns).unwrap_or(1_000_000);
            while let Some(now) = self.sync_t() {
                if now >= t {
                    break;
                }
                self.step(Some(now.saturating_add(quantum).min(t))).await?;
            }
            return Ok(());
        }
        if self.latest_t.is_some_and(|now| now >= t) {
            return Ok(());
        }
        let ahead = t.saturating_sub(self.latest_t.unwrap_or(0)).max(0);
        let watchdog = self
            .timeout
            .saturating_add(Duration::from_nanos(u64::try_from(ahead).unwrap_or(0)));
        let seq = self.next_seq();
        self.send_raw(&sample_line(seq, probe, Some(t))?).await?;
        loop {
            let frame = self.recv_within(watchdog).await?;
            if frame.request_id == Some(seq) {
                if let Some(err) = WireError::from_frame(&frame) {
                    if err.code == qsi_protocol::ErrorCode::Late {
                        return Ok(());
                    }
                    return Err(Error::Refused(err));
                }
                return Ok(());
            }
            self.check_ref(&frame)?;
            self.keep(&frame)?;
        }
    }

    pub async fn step(&mut self, until: Option<i64>) -> Result<Event, Error> {
        let sync_seq = match &self.sync {
            Some(Event::Sync { seq, .. }) => *seq,
            _ => return Err(Error::Message("no SYNC to CONTINUE".into())),
        };
        let seq = self.next_seq();
        let line = Continue { sync_seq, until }.line(seq)?;
        self.send_raw(&line).await?;
        let sync = self.wait_sync().await?;
        self.sync = Some(sync.clone());
        Ok(sync)
    }

    pub async fn wait_sync(&mut self) -> Result<Event, Error> {
        loop {
            let frame = self.recv().await?;
            if let Some(err) = WireError::from_frame(&frame) {
                return Err(Error::Refused(err));
            }
            if frame.message_kind() == MessageKind::Sync {
                return Ok(sync_event(&frame));
            }
            self.check_ref(&frame)?;
            self.keep(&frame)?;
        }
    }

    /// Next harness event. Lost or repeated messages are errors.
    pub async fn next_event(&mut self) -> Result<Event, Error> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Ok(event);
            }
            let frame = self.recv().await?;
            self.check_ref(&frame)?;
            self.keep(&frame)?;
        }
    }

    /// Take in what the peer has sent, without waiting for more, and keep
    /// the events for [`Client::drain_pending`].
    ///
    /// A free-running machine sends on its own, and QEMU stops the guest
    /// when nobody empties the connection. Call this regularly while there
    /// is no request to wait for.
    pub async fn receive(&mut self) -> Result<(), Error> {
        loop {
            match self.recv_within(Duration::ZERO).await {
                Ok(frame) => self.keep(&frame)?,
                Err(Error::Timeout) => return Ok(()),
                Err(e) => return Err(e),
            }
        }
    }

    pub fn drain_pending(&mut self) -> Vec<Event> {
        self.pending.drain(..).collect()
    }

    fn keep(&mut self, frame: &Frame) -> Result<(), Error> {
        self.pending.extend(classify(frame)?);
        Ok(())
    }

    /// A `ref` must name a request this connection sent.
    fn check_ref(&self, frame: &Frame) -> Result<(), Error> {
        match frame.request_id {
            Some(r) if r >= self.seq => Err(ProtocolError::UnknownRef { request: r }.into()),
            _ => Ok(()),
        }
    }

    async fn request_raw(&mut self, line: &str) -> Result<Frame, Error> {
        let seq = self.seq - 1;
        self.send_raw(line).await?;
        loop {
            let frame = self.recv().await?;
            self.check_ref(&frame)?;
            let error = WireError::from_frame(&frame);
            // ERROR with ref null: QEMU could not read the line just sent.
            if frame.request_id == Some(seq) || (error.is_some() && frame.request_id.is_none()) {
                if let Some(err) = error {
                    return Err(Error::Refused(err));
                }
                return Ok(frame);
            }
            self.keep(&frame)?;
        }
    }

    async fn send_raw(&mut self, line: &str) -> Result<(), Error> {
        debug!(%line, "sil out");
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
        self.write.write_all(&bytes).await?;
        self.write.flush().await?;
        Ok(())
    }

    async fn recv(&mut self) -> Result<Frame, Error> {
        self.recv_within(self.timeout).await
    }

    async fn recv_within(&mut self, timeout: Duration) -> Result<Frame, Error> {
        loop {
            if let Some(result) = self.decoded.pop_front() {
                let frame = result?;
                debug!(kind = %frame.kind, seq = frame.seq, t = ?frame.t, "sil in");
                frame.check_version()?;
                self.seqs.accept(&frame)?;
                if let Some(t) = frame.t {
                    self.latest_t = Some(self.latest_t.map_or(t, |now| now.max(t)));
                }
                return Ok(frame);
            }
            let mut buf = [0u8; 8192];
            let n = tokio::time::timeout(timeout, self.read.read(&mut buf))
                .await
                .map_err(|_| Error::Timeout)??;
            if n == 0 {
                self.decoder.finish()?;
                return Err(Error::Closed);
            }
            let frames = self.decoder.push(&buf[..n]);
            self.decoded.extend(frames);
        }
    }

    fn next_seq(&mut self) -> i64 {
        let seq = self.seq;
        self.seq += 1;
        seq
    }
}

fn sync_event(frame: &Frame) -> Event {
    Event::Sync {
        seq: frame.seq,
        t: frame.t.unwrap_or(0),
        boundary: frame.i64("boundary").unwrap_or(0),
        events: frame.i64("events").unwrap_or(0).max(0) as u64,
        stopped: frame.str("stopped").map(str::to_string),
    }
}

/// The events one message carries. An `EDGE_BATCH` yields the OBSERVE
/// and DIAG messages in it, in order, each with its own seq and `t`.
// Implements: SRS029
fn classify(frame: &Frame) -> Result<Vec<Event>, ProtocolError> {
    if frame.message_kind() == MessageKind::EdgeBatch {
        let mut out = Vec::new();
        for edge in frame.batch_edges()? {
            out.extend(classify(&edge)?);
        }
        return Ok(out);
    }
    let t = frame.t.unwrap_or(0);
    let event = match frame.message_kind() {
        MessageKind::Observe | MessageKind::SampleResult => match frame.observe() {
            Some(obs) => Event::Observe(obs),
            None => {
                return Err(ProtocolError::Invalid(format!(
                    "{} {} has no id or value",
                    frame.kind, frame.seq
                )))
            }
        },
        MessageKind::Sync => sync_event(frame),
        MessageKind::Diag => Event::Diag {
            seq: frame.seq,
            t,
            code: frame.code().unwrap_or("").into(),
            message: frame.message().unwrap_or("").into(),
            raw: frame.raw.clone(),
        },
        MessageKind::ResetDone => {
            let signals = frame
                .raw
                .get("signals")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(|v| Observe::from_value(v, frame.seq, t))
                        .collect()
                })
                .unwrap_or_default();
            Event::ResetDone {
                seq: frame.seq,
                t,
                cause: frame.str("cause").unwrap_or("").into(),
                signals,
            }
        }
        MessageKind::Error => match WireError::from_frame(frame) {
            Some(err) => Event::Refusal(err),
            None => Event::Other(frame.clone()),
        },
        MessageKind::Ready
        | MessageKind::Ack
        | MessageKind::EdgeBatch
        | MessageKind::Unknown(_) => Event::Other(frame.clone()),
    };
    Ok(vec![event])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    // Verifies: SRS029
    // Verifies: STD029
    fn edge_batch_expands_to_events() {
        let frame = Frame::parse(
            r#"{"v":2,"type":"EDGE_BATCH","seq":9,"t":100,"edges":[
            {"v":2,"type":"OBSERVE","seq":5,"t":10,"id":"net:A","pad":"PA3","value":"high"},
            {"v":2,"type":"DIAG","seq":6,"t":40,"code":"contention","message":"m","ref":2},
            {"v":2,"type":"OBSERVE","seq":7,"t":40,"id":"net:B","value":"low"}]}"#,
        )
        .unwrap();
        let events = classify(&frame).unwrap();
        assert_eq!(events.len(), 3);
        match &events[0] {
            Event::Observe(o) => {
                assert_eq!((o.seq, o.t, o.pin_name()), (5, 10, "PA3"));
            }
            other => panic!("{other:?}"),
        }
        assert!(
            matches!(&events[1], Event::Diag { seq: 6, t: 40, code, .. } if code == "contention")
        );
        assert!(matches!(&events[2], Event::Observe(o) if o.id == "net:B" && o.t == 40));
    }

    #[test]
    fn unknown_messages_are_kept_and_bad_observes_refused() {
        let frame = Frame::parse(r#"{"v":2,"type":"BUS_RESULT","seq":1,"t":5}"#).unwrap();
        assert!(matches!(classify(&frame).unwrap()[0], Event::Other(_)));
        let frame = Frame::parse(r#"{"v":2,"type":"OBSERVE","seq":1,"t":5}"#).unwrap();
        assert!(classify(&frame).is_err());
        let frame = Frame::parse(
            r#"{"v":2,"type":"ERROR","seq":2,"t":5,"ref":null,"code":"timeout","message":"m"}"#,
        )
        .unwrap();
        assert!(matches!(&classify(&frame).unwrap()[0],
            Event::Refusal(e) if e.code == qsi_protocol::ErrorCode::Timeout));
    }
}
