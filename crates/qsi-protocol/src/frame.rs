// SPDX-License-Identifier: GPL-2.0-or-later
// e200 fork only. Not an upstream QEMU file.

//! One JSON object per line. QEMU's codec drops a line longer than
//! [`MAX_LINE`] bytes, including the line feed.

use crate::units::Microvolts;
use serde_json::{Map, Value};
use thiserror::Error;

pub const VERSION: u32 = 2;
pub const MAX_LINE: usize = 65536;

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("the frame is not a JSON object: {0}")]
    BadJson(#[from] serde_json::Error),
    #[error("a frame has at most {max} bytes, this one has {len}")]
    LineTooLong { len: usize, max: usize },
    /// The line is not UTF-8; `offset` is the length of its valid prefix.
    #[error("the frame is not UTF-8 after byte {offset}")]
    BadUtf8 { offset: usize },
    /// The stream ended inside a frame of `len` bytes.
    #[error("the stream ended inside a frame after {len} bytes")]
    Truncated { len: usize },
    #[error("{0}")]
    Invalid(String),
    /// `ref` is neither an integer from 0 nor null.
    #[error("ref is not a request seq or null")]
    BadRef,
    /// A reply names a request this connection never sent.
    #[error("a reply refers to request {request}, which was never sent")]
    UnknownRef { request: i64 },
    #[error("QEMU speaks protocol version {got}, this client speaks {VERSION}")]
    VersionMismatch { got: u32 },
    /// A message is missing between two that arrived.
    #[error("lost sequence: expected {expected}, got {got}")]
    SequenceGap { expected: i64, got: i64 },
    /// A seq arrived that was already received.
    #[error("sequence {seq} arrived twice or out of order")]
    SequenceRepeat { seq: i64 },
    /// A SYNC came while batched messages were still missing.
    #[error("SYNC {sync} came before batched messages {missing:?}")]
    BatchIncomplete { sync: i64, missing: Vec<i64> },
}

/// The message types QEMU sends (`docs/system/ppc/e200-sil.rst`,
/// "Messages of QEMU").
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MessageKind {
    Ready,
    ResetDone,
    Observe,
    EdgeBatch,
    Sync,
    SampleResult,
    Diag,
    Ack,
    Error,
    /// A type this client does not know. It is surfaced, not dropped.
    Unknown(String),
}

impl MessageKind {
    pub fn parse(kind: &str) -> Self {
        match kind {
            "READY" => Self::Ready,
            "RESET_DONE" => Self::ResetDone,
            "OBSERVE" => Self::Observe,
            "EDGE_BATCH" => Self::EdgeBatch,
            "SYNC" => Self::Sync,
            "SAMPLE_RESULT" => Self::SampleResult,
            "DIAG" => Self::Diag,
            "ACK" => Self::Ack,
            "ERROR" => Self::Error,
            other => Self::Unknown(other.to_string()),
        }
    }
}

/// Largest number of batched messages the tracker waits for at once. An
/// `EDGE_BATCH` fits in one [`MAX_LINE`] frame, so it cannot carry more.
const MAX_HOLES: i64 = MAX_LINE as i64;

/// Checks that every message QEMU numbered arrives exactly once.
///
/// QEMU numbers its messages from 0 as it makes them. In `events` mode it
/// sends them in that order. In `batch` mode (lockstep with
/// `observe=batch`) it makes OBSERVE and DIAG messages during the quantum
/// but holds them for the `EDGE_BATCH` before the next SYNC, while ACKs,
/// ERRORs and SAMPLE_RESULTs go out at once (`e200_sil.c:357-365`,
/// 885-897 at 76697269af). Their seqs leave holes that the batch fills.
/// The tracker accepts those holes only in batch mode, requires the
/// batch to fill them before the SYNC, and refuses gaps and repeats.
#[derive(Clone, Debug, Default)]
pub struct SeqTracker {
    next: i64,
    holes: std::collections::BTreeSet<i64>,
    batch: bool,
}

impl SeqTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the session runs with `observe=batch`.
    pub fn is_batch(&self) -> bool {
        self.batch
    }

    /// Seqs made by QEMU and not received yet, waiting for a batch.
    pub fn missing(&self) -> Vec<i64> {
        self.holes.iter().copied().collect()
    }

    /// Account for one received frame and the edges of an `EDGE_BATCH`.
    ///
    /// ```
    /// use qsi_protocol::{Frame, SeqTracker};
    /// let mut t = SeqTracker::new();
    /// for line in [r#"{"v":2,"type":"READY","seq":0,"observe":"batch"}"#,
    ///              r#"{"v":2,"type":"SYNC","seq":1,"t":0}"#,
    ///              r#"{"v":2,"type":"ACK","seq":3,"ref":0}"#,
    ///              r#"{"v":2,"type":"EDGE_BATCH","seq":4,"t":9,"edges":[
    ///                 {"v":2,"type":"OBSERVE","seq":2,"t":0,"id":"n","value":"high"}]}"#,
    ///              r#"{"v":2,"type":"SYNC","seq":5,"t":9}"#] {
    ///     t.accept(&Frame::parse(line).unwrap()).unwrap();
    /// }
    /// assert!(t.missing().is_empty());
    /// ```
    pub fn accept(&mut self, frame: &Frame) -> Result<(), ProtocolError> {
        if frame.kind == "EDGE_BATCH" {
            for edge in frame.batch_edges()? {
                self.edge(edge.seq)?;
            }
        }
        self.direct(frame.seq)?;
        match frame.kind.as_str() {
            "READY" => self.batch = frame.str("observe") == Some("batch"),
            "SYNC" if !self.holes.is_empty() => {
                return Err(ProtocolError::BatchIncomplete {
                    sync: frame.seq,
                    missing: self.missing(),
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn direct(&mut self, seq: i64) -> Result<(), ProtocolError> {
        if seq == self.next {
            self.next += 1;
            return Ok(());
        }
        if seq < self.next {
            return Err(ProtocolError::SequenceRepeat { seq });
        }
        let skipped = seq - self.next;
        if !self.batch || skipped + self.holes.len() as i64 > MAX_HOLES {
            return Err(ProtocolError::SequenceGap {
                expected: self.next,
                got: seq,
            });
        }
        self.holes.extend(self.next..seq);
        self.next = seq + 1;
        Ok(())
    }

    fn edge(&mut self, seq: i64) -> Result<(), ProtocolError> {
        if self.holes.remove(&seq) {
            return Ok(());
        }
        if seq == self.next {
            self.next += 1;
            return Ok(());
        }
        if seq < self.next {
            return Err(ProtocolError::SequenceRepeat { seq });
        }
        Err(ProtocolError::SequenceGap {
            expected: self.next,
            got: seq,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Frame {
    pub v: u32,
    pub kind: String,
    pub seq: i64,
    pub t: Option<i64>,
    /// `ref` of a reply. Absent and JSON null are both `None`.
    pub request_id: Option<i64>,
    pub raw: Value,
}

impl Frame {
    pub fn parse(line: &str) -> Result<Self, ProtocolError> {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.len() + 1 > MAX_LINE {
            return Err(ProtocolError::LineTooLong {
                len: trimmed.len() + 1,
                max: MAX_LINE,
            });
        }
        if trimmed.trim().is_empty() {
            return Err(ProtocolError::Invalid("empty frame".into()));
        }
        let raw: Value = serde_json::from_str(trimmed)?;
        Self::from_value(raw)
    }

    /// Check the envelope every message has (`v`, `type`, `seq`, and on
    /// QEMU's messages `t` and `ref`) and keep the object.
    ///
    /// `seq` counts from 0 (`sil_msg()`, `e200_sil.c:152-161` at
    /// 76697269af); `t` is the virtual time in nanoseconds; `ref` is an
    /// integer from 0 or JSON null (`sil_reply()`, lines 164-174). Any
    /// other type for these fields is a malformed frame, not a missing
    /// value.
    pub fn from_value(raw: Value) -> Result<Self, ProtocolError> {
        let obj = raw
            .as_object()
            .ok_or_else(|| ProtocolError::Invalid("the frame is not a JSON object".into()))?;
        let v = obj
            .get("v")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| ProtocolError::Invalid("v is not a protocol version".into()))?;
        let kind = obj
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::Invalid("the frame has no type".into()))?
            .to_string();
        let seq = obj
            .get("seq")
            .and_then(Value::as_i64)
            .filter(|seq| *seq >= 0)
            .ok_or_else(|| ProtocolError::Invalid("seq is not an integer from 0 up".into()))?;
        let t = match obj.get("t") {
            None | Some(Value::Null) => None,
            Some(value) => Some(value.as_i64().ok_or_else(|| {
                ProtocolError::Invalid("t is not an integer of nanoseconds".into())
            })?),
        };
        let request_id = match obj.get("ref") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_i64()
                    .filter(|r| *r >= 0)
                    .ok_or(ProtocolError::BadRef)?,
            ),
        };
        Ok(Frame {
            v,
            kind,
            seq,
            t,
            request_id,
            raw,
        })
    }

    /// `Err` unless the frame speaks [`VERSION`].
    pub fn check_version(&self) -> Result<(), ProtocolError> {
        if self.v == VERSION {
            Ok(())
        } else {
            Err(ProtocolError::VersionMismatch { got: self.v })
        }
    }

    /// What kind of message QEMU sent; unknown types are kept.
    pub fn message_kind(&self) -> MessageKind {
        MessageKind::parse(&self.kind)
    }

    /// The messages an `EDGE_BATCH` carries, in the order QEMU made them.
    ///
    /// In `observe=batch` mode QEMU queues every message it would have
    /// sent for a board change (`sil_emit()`, `e200_sil.c:357-365`:
    /// OBSERVE of nets and LEDs, and DIAG) and sends them in `edges` just
    /// before the SYNC (`sil_send_sync()`, lines 885-897). Each edge is a
    /// whole message with its own `seq` and `t`, stamped when it was made,
    /// so the edges' seqs are below the batch's and their times are not
    /// after it. Those properties are checked here; a batch that breaks
    /// them is malformed.
    ///
    /// ```
    /// use qsi_protocol::Frame;
    /// let batch = Frame::parse(r#"{"v":2,"type":"EDGE_BATCH","seq":5,"t":90,"edges":[
    ///   {"v":2,"type":"OBSERVE","seq":3,"t":40,"id":"net:A","value":"high"},
    ///   {"v":2,"type":"OBSERVE","seq":4,"t":80,"id":"net:A","value":"low"}]}"#).unwrap();
    /// let edges = batch.batch_edges().unwrap();
    /// assert_eq!(edges.iter().map(|e| (e.seq, e.t)).collect::<Vec<_>>(),
    ///            vec![(3, Some(40)), (4, Some(80))]);
    /// ```
    pub fn batch_edges(&self) -> Result<Vec<Frame>, ProtocolError> {
        if self.kind != "EDGE_BATCH" {
            return Err(ProtocolError::Invalid(format!(
                "{} is not an EDGE_BATCH",
                self.kind
            )));
        }
        let list = self
            .raw
            .get("edges")
            .and_then(Value::as_array)
            .ok_or_else(|| ProtocolError::Invalid("EDGE_BATCH has no edges list".into()))?;
        let mut out: Vec<Frame> = Vec::with_capacity(list.len());
        for (i, raw) in list.iter().enumerate() {
            let edge = Frame::from_value(raw.clone())
                .map_err(|e| ProtocolError::Invalid(format!("EDGE_BATCH edge {i}: {e}")))?;
            let t = edge
                .t
                .ok_or_else(|| ProtocolError::Invalid(format!("EDGE_BATCH edge {i} has no t")))?;
            if edge.seq >= self.seq {
                return Err(ProtocolError::Invalid(format!(
                    "EDGE_BATCH edge {i} has seq {} after the batch's {}",
                    edge.seq, self.seq
                )));
            }
            if let Some(prev) = out.last() {
                if edge.seq <= prev.seq {
                    return Err(ProtocolError::Invalid(format!(
                        "EDGE_BATCH edge {i} has seq {} after {}",
                        edge.seq, prev.seq
                    )));
                }
                if Some(t) < prev.t {
                    return Err(ProtocolError::Invalid(format!(
                        "EDGE_BATCH edge {i} goes back in time to {t}"
                    )));
                }
            }
            if let Some(batch_t) = self.t {
                if t > batch_t {
                    return Err(ProtocolError::Invalid(format!(
                        "EDGE_BATCH edge {i} at {t} is after the batch at {batch_t}"
                    )));
                }
            }
            out.push(edge);
        }
        Ok(out)
    }

    pub fn str(&self, key: &str) -> Option<&str> {
        self.raw.get(key).and_then(Value::as_str)
    }

    pub fn i64(&self, key: &str) -> Option<i64> {
        self.raw.get(key).and_then(Value::as_i64)
    }

    pub fn bool(&self, key: &str) -> Option<bool> {
        self.raw.get(key).and_then(Value::as_bool)
    }

    pub fn code(&self) -> Option<&str> {
        self.str("code")
    }

    pub fn message(&self) -> Option<&str> {
        self.str("message")
    }

    pub fn is_error(&self) -> bool {
        self.kind == "ERROR"
    }

    pub fn observe(&self) -> Option<Observe> {
        if self.kind != "OBSERVE" && self.kind != "SAMPLE_RESULT" {
            return None;
        }
        Observe::from_value(&self.raw, self.seq, self.t.unwrap_or(0))
    }
}

/// Sequence numbers carried by one wire message, in the order QEMU
/// assigned them. An `EDGE_BATCH` includes the seq of each edge before
/// the batch's own seq.
pub fn incoming_seqs(frame: &Frame) -> Vec<i64> {
    let mut seqs = Vec::new();
    if frame.kind == "EDGE_BATCH" {
        if let Some(edges) = frame.raw.get("edges").and_then(Value::as_array) {
            for edge in edges {
                if let Some(seq) = edge.get("seq").and_then(Value::as_i64) {
                    seqs.push(seq);
                }
            }
        }
    }
    seqs.push(frame.seq);
    seqs
}

/// `Ok` when `seqs` is empty or each value is one more than the previous.
pub fn check_contiguous(seqs: &[i64]) -> Result<(), (i64, i64)> {
    for pair in seqs.windows(2) {
        if pair[1] != pair[0] + 1 {
            return Err((pair[0], pair[1]));
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdcReading {
    pub input: String,
    pub code: u64,
    pub bits: u32,
    pub vref_uv: i64,
    pub undefined: bool,
}

impl AdcReading {
    /// Ideal code the board writes: `uv * 2^bits / vref`, saturating.
    pub fn ideal_code(uv: i64, bits: u32, vref_uv: i64) -> u64 {
        if bits >= 63 || uv <= 0 || vref_uv <= 0 {
            return 0;
        }
        let max = (1u64 << bits) - 1;
        let code = (uv as u128) * (1u128 << bits) / (vref_uv as u128);
        u64::try_from(code).unwrap_or(max).min(max)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observe {
    pub seq: i64,
    pub t: i64,
    pub id: String,
    pub value: String,
    pub net: Option<String>,
    pub pad: Option<String>,
    pub uv: Option<Microvolts>,
    pub direction: Option<String>,
    pub function: Option<String>,
    pub cause: Option<String>,
    pub contention: bool,
    pub fault: Option<String>,
    pub adc: Vec<AdcReading>,
}

impl Observe {
    pub fn from_value(raw: &Value, seq: i64, t: i64) -> Option<Self> {
        let id = raw.get("id")?.as_str()?.to_string();
        let value = raw.get("value")?.as_str()?.to_string();
        let adc = raw
            .get("adc")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|one| {
                        Some(AdcReading {
                            input: one.get("input")?.as_str()?.to_string(),
                            code: one.get("code")?.as_u64()?,
                            bits: one.get("bits")?.as_u64()? as u32,
                            vref_uv: one.get("vref_uv")?.as_i64()?,
                            undefined: one
                                .get("undefined")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(Observe {
            seq,
            t: raw.get("t").and_then(Value::as_i64).unwrap_or(t),
            id,
            value,
            net: raw.get("net").and_then(Value::as_str).map(str::to_string),
            pad: raw.get("pad").and_then(Value::as_str).map(str::to_string),
            uv: match raw.get("uv") {
                Some(Value::Number(n)) => n.as_i64().map(Microvolts),
                _ => None,
            },
            direction: raw
                .get("direction")
                .and_then(Value::as_str)
                .map(str::to_string),
            function: raw
                .get("function")
                .and_then(Value::as_str)
                .map(str::to_string),
            cause: raw.get("cause").and_then(Value::as_str).map(str::to_string),
            contention: raw
                .get("contention")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            fault: raw.get("fault").and_then(Value::as_str).map(str::to_string),
            adc,
        })
    }

    /// Name to show and to match a subscription: the pad when the net has one.
    pub fn pin_name(&self) -> &str {
        self.pad.as_deref().unwrap_or(self.id.as_str())
    }
}

pub fn encode_line(value: &Value) -> Result<String, ProtocolError> {
    if !value.is_object() {
        return Err(ProtocolError::Invalid("a request is a JSON object".into()));
    }
    let line = serde_json::to_string(value)?;
    if line.len() + 1 > MAX_LINE {
        return Err(ProtocolError::LineTooLong {
            len: line.len() + 1,
            max: MAX_LINE,
        });
    }
    Ok(line)
}

pub(crate) fn object(seq: i64, kind: &str) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("v".into(), Value::from(VERSION));
    map.insert("type".into(), Value::from(kind));
    map.insert("seq".into(), Value::from(seq));
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_null_ref() {
        let line =
            r#"{"v":2,"type":"ERROR","seq":3,"t":10,"ref":null,"code":"bad_json","message":"no"}"#;
        let frame = Frame::parse(line).unwrap();
        assert_eq!(frame.kind, "ERROR");
        assert_eq!(frame.request_id, None);
        assert_eq!(frame.code(), Some("bad_json"));
        assert!(frame.observe().is_none());
    }

    #[test]
    fn batch_seqs_fill_the_gap() {
        let line = r#"{"v":2,"type":"EDGE_BATCH","seq":3,"t":100,"edges":[
            {"v":2,"type":"OBSERVE","seq":1,"t":40,"id":"net:PA3","value":"high"},
            {"v":2,"type":"OBSERVE","seq":2,"t":80,"id":"net:PA3","value":"low"}
        ]}"#;
        let frame = Frame::parse(line).unwrap();
        let seqs = incoming_seqs(&frame);
        assert_eq!(seqs, vec![1, 2, 3]);
        assert!(check_contiguous(&seqs).is_ok());
        assert!(check_contiguous(&[0, 1, 3]).is_err());
    }

    #[test]
    fn ideal_adc_matches_the_board() {
        // 1.000 V into a 12-bit converter with a 3.3 V reference.
        let code = AdcReading::ideal_code(1_000_000, 12, 3_300_000);
        assert_eq!(code, 1_000_000 * 4096 / 3_300_000);
        assert!(code <= 4095);
        assert_eq!(AdcReading::ideal_code(5_000_000, 12, 3_300_000), 4095);
        assert_eq!(AdcReading::ideal_code(0, 12, 3_300_000), 0);
    }

    #[test]
    fn rejects_a_long_line() {
        let line = format!("{{\"v\":2,{}\n", "x".repeat(MAX_LINE));
        assert!(matches!(
            Frame::parse(&line),
            Err(ProtocolError::LineTooLong { .. })
        ));
    }

    #[test]
    fn invalid_refs_are_malformed() {
        for line in [
            r#"{"v":2,"type":"ACK","seq":1,"ref":"0"}"#,
            r#"{"v":2,"type":"ACK","seq":1,"ref":-1}"#,
            r#"{"v":2,"type":"ACK","seq":1,"ref":1.5}"#,
            r#"{"v":2,"type":"ACK","seq":1,"ref":[0]}"#,
        ] {
            assert!(
                matches!(Frame::parse(line), Err(ProtocolError::BadRef)),
                "{line}"
            );
        }
        let ok = Frame::parse(r#"{"v":2,"type":"ACK","seq":1,"ref":0}"#).unwrap();
        assert_eq!(ok.request_id, Some(0));
        let absent = Frame::parse(r#"{"v":2,"type":"SYNC","seq":1}"#).unwrap();
        assert_eq!(absent.request_id, None);
    }

    #[test]
    fn malformed_envelopes() {
        for line in [
            r#"{"type":"ACK","seq":1}"#,
            r#"{"v":"2","type":"ACK","seq":1}"#,
            r#"{"v":4294967298,"type":"ACK","seq":1}"#,
            r#"{"v":2,"seq":1}"#,
            r#"{"v":2,"type":7,"seq":1}"#,
            r#"{"v":2,"type":"ACK"}"#,
            r#"{"v":2,"type":"ACK","seq":-1}"#,
            r#"{"v":2,"type":"ACK","seq":1,"t":"now"}"#,
            r#"[]"#,
            "   ",
        ] {
            assert!(
                matches!(Frame::parse(line), Err(ProtocolError::Invalid(_))),
                "{line}"
            );
        }
        assert!(matches!(
            Frame::parse(r#"{"v":2,"type":"ACK","seq":1"#),
            Err(ProtocolError::BadJson(_))
        ));
    }

    #[test]
    fn version_and_unknown_messages() {
        let f = Frame::parse(r#"{"v":3,"type":"ACK","seq":1}"#).unwrap();
        assert!(matches!(
            f.check_version(),
            Err(ProtocolError::VersionMismatch { got: 3 })
        ));
        let f = Frame::parse(r#"{"v":2,"type":"BUS_RESULT","seq":1,"t":5}"#).unwrap();
        assert!(f.check_version().is_ok());
        assert_eq!(f.message_kind(), MessageKind::Unknown("BUS_RESULT".into()));
        assert_eq!(
            Frame::parse(r#"{"v":2,"type":"EDGE_BATCH","seq":1,"edges":[]}"#)
                .unwrap()
                .message_kind(),
            MessageKind::EdgeBatch
        );
    }

    #[test]
    fn batch_edges_keep_order_identity_and_diag() {
        let line = r#"{"v":2,"type":"EDGE_BATCH","seq":9,"t":100,"edges":[
            {"v":2,"type":"OBSERVE","seq":5,"t":10,"id":"net:A","pad":"PA3","value":"high"},
            {"v":2,"type":"OBSERVE","seq":6,"t":10,"id":"led:D7-red","value":"on"},
            {"v":2,"type":"DIAG","seq":7,"t":40,"code":"contention","ref":2},
            {"v":2,"type":"OBSERVE","seq":8,"t":100,"id":"net:B","value":"low"}
        ]}"#;
        let edges = Frame::parse(line).unwrap().batch_edges().unwrap();
        let summary: Vec<(i64, Option<i64>, &str)> = edges
            .iter()
            .map(|e| (e.seq, e.t, e.kind.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                (5, Some(10), "OBSERVE"),
                (6, Some(10), "OBSERVE"),
                (7, Some(40), "DIAG"),
                (8, Some(100), "OBSERVE"),
            ]
        );
        assert_eq!(edges[0].observe().unwrap().pin_name(), "PA3");
        assert_eq!(edges[1].observe().unwrap().id, "led:D7-red");
        assert_eq!(edges[2].request_id, Some(2));
    }

    #[test]
    fn malformed_batches() {
        let bad = [
            // no edges list
            r#"{"v":2,"type":"EDGE_BATCH","seq":3,"t":9}"#,
            // edge is not an object
            r#"{"v":2,"type":"EDGE_BATCH","seq":3,"t":9,"edges":[1]}"#,
            // edge without t
            r#"{"v":2,"type":"EDGE_BATCH","seq":3,"t":9,"edges":[{"v":2,"type":"OBSERVE","seq":1}]}"#,
            // edge seq not below the batch's
            r#"{"v":2,"type":"EDGE_BATCH","seq":3,"t":9,"edges":[{"v":2,"type":"OBSERVE","seq":3,"t":1}]}"#,
            // seqs out of order
            r#"{"v":2,"type":"EDGE_BATCH","seq":3,"t":9,"edges":[{"v":2,"type":"OBSERVE","seq":2,"t":1},{"v":2,"type":"OBSERVE","seq":1,"t":2}]}"#,
            // time goes backwards
            r#"{"v":2,"type":"EDGE_BATCH","seq":3,"t":9,"edges":[{"v":2,"type":"OBSERVE","seq":1,"t":5},{"v":2,"type":"OBSERVE","seq":2,"t":4}]}"#,
            // edge after the batch's time
            r#"{"v":2,"type":"EDGE_BATCH","seq":3,"t":9,"edges":[{"v":2,"type":"OBSERVE","seq":1,"t":10}]}"#,
        ];
        for line in bad {
            assert!(Frame::parse(line).unwrap().batch_edges().is_err(), "{line}");
        }
        let ack = Frame::parse(r#"{"v":2,"type":"ACK","seq":1}"#).unwrap();
        assert!(ack.batch_edges().is_err());
    }

    fn feed(tracker: &mut SeqTracker, line: &str) -> Result<(), ProtocolError> {
        tracker.accept(&Frame::parse(line).unwrap())
    }

    #[test]
    fn events_mode_refuses_gaps_and_repeats() {
        let mut t = SeqTracker::new();
        feed(
            &mut t,
            r#"{"v":2,"type":"READY","seq":0,"observe":"events"}"#,
        )
        .unwrap();
        feed(&mut t, r#"{"v":2,"type":"OBSERVE","seq":1}"#).unwrap();
        assert!(matches!(
            feed(&mut t, r#"{"v":2,"type":"OBSERVE","seq":3}"#),
            Err(ProtocolError::SequenceGap {
                expected: 2,
                got: 3
            })
        ));
        let mut t = SeqTracker::new();
        assert!(matches!(
            feed(&mut t, r#"{"v":2,"type":"ACK","seq":1}"#),
            Err(ProtocolError::SequenceGap {
                expected: 0,
                got: 1
            })
        ));
        let mut t = SeqTracker::new();
        feed(&mut t, r#"{"v":2,"type":"ACK","seq":0}"#).unwrap();
        assert!(matches!(
            feed(&mut t, r#"{"v":2,"type":"ACK","seq":0}"#),
            Err(ProtocolError::SequenceRepeat { seq: 0 })
        ));
        assert!(!t.is_batch());
    }

    #[test]
    fn batch_mode_holes_must_be_filled_before_sync() {
        let mut t = SeqTracker::new();
        feed(
            &mut t,
            r#"{"v":2,"type":"READY","seq":0,"observe":"batch"}"#,
        )
        .unwrap();
        assert!(t.is_batch());
        feed(&mut t, r#"{"v":2,"type":"SYNC","seq":1,"t":0}"#).unwrap();
        // A DRIVE at the boundary: its OBSERVE (2) is batched, the ACK (3)
        // goes out at once.
        feed(&mut t, r#"{"v":2,"type":"ACK","seq":3,"ref":1}"#).unwrap();
        assert_eq!(t.missing(), vec![2]);
        // A SYNC with the hole still open is a lost message.
        let mut early = t.clone();
        assert!(matches!(
            feed(&mut early, r#"{"v":2,"type":"SYNC","seq":4,"t":9}"#),
            Err(ProtocolError::BatchIncomplete { sync: 4, ref missing }) if missing == &vec![2]
        ));
        // The batch fills the hole and adds the edges made while running.
        feed(
            &mut t,
            r#"{"v":2,"type":"EDGE_BATCH","seq":6,"t":9,"edges":[
                {"v":2,"type":"OBSERVE","seq":2,"t":0},
                {"v":2,"type":"OBSERVE","seq":4,"t":5},
                {"v":2,"type":"OBSERVE","seq":5,"t":9}]}"#,
        )
        .unwrap();
        assert!(t.missing().is_empty());
        feed(&mut t, r#"{"v":2,"type":"SYNC","seq":7,"t":9}"#).unwrap();
        // An edge that was already delivered is a repeat.
        assert!(matches!(
            feed(
                &mut t,
                r#"{"v":2,"type":"EDGE_BATCH","seq":9,"t":9,"edges":[{"v":2,"type":"OBSERVE","seq":4,"t":9}]}"#,
            ),
            Err(ProtocolError::SequenceRepeat { seq: 4 })
        ));
    }

    #[test]
    fn batch_mode_bounds_the_holes() {
        let mut t = SeqTracker::new();
        feed(
            &mut t,
            r#"{"v":2,"type":"READY","seq":0,"observe":"batch"}"#,
        )
        .unwrap();
        assert!(matches!(
            feed(&mut t, r#"{"v":2,"type":"ACK","seq":100000000}"#),
            Err(ProtocolError::SequenceGap { .. })
        ));
    }
}
