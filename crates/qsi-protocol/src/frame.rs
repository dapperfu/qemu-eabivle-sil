// SPDX-License-Identifier: GPL-2.0-or-later

//! One JSON object per line, as e200-sim's SIL protocol version 1 frames
//! them (`docs/protocol.md` of e200-rs). The client sends requests and the
//! simulator answers each one; it sends nothing on its own.

use crate::error::WireError;
use crate::units::Microvolts;
use serde_json::{json, Value};
use thiserror::Error;

/// Protocol version this client speaks.
pub const VERSION: u32 = 1;
/// Longest line e200-sim accepts and sends by default, with its line
/// feed. `HELLO` reports the actual limit.
pub const MAX_LINE: usize = 16 * 1024 * 1024;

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
    /// A reply names a request that is not outstanding.
    #[error("a reply answers request {id:?}, which is not outstanding")]
    UnknownId { id: String },
    #[error("the simulator speaks protocol version {got}, this client speaks {VERSION}")]
    VersionMismatch { got: u64 },
}

/// The answer to one request.
#[derive(Clone, Debug)]
pub struct Reply {
    /// `id` of the request; `None` when the simulator could not read one,
    /// or refused the connection.
    pub id: Option<String>,
    pub result: Result<Value, WireError>,
}

impl Reply {
    /// Parse one line without its line feed.
    ///
    /// ```
    /// use qsi_protocol::Reply;
    /// let r = Reply::parse(r#"{"v":1,"id":"3","ok":true,"result":{"time":"5"}}"#).unwrap();
    /// assert_eq!(r.id.as_deref(), Some("3"));
    /// assert_eq!(r.result.unwrap()["time"], "5");
    /// ```
    // Implements: SRS110
    pub fn parse(line: &str) -> Result<Self, ProtocolError> {
        let mut raw: Value = serde_json::from_str(line)?;
        let bad = |what: &str| ProtocolError::Invalid(what.into());
        let obj = raw
            .as_object_mut()
            .ok_or_else(|| bad("the frame is not a JSON object"))?;
        let v = obj
            .get("v")
            .and_then(Value::as_u64)
            .ok_or_else(|| bad("v is not a protocol version"))?;
        if v != u64::from(VERSION) {
            return Err(ProtocolError::VersionMismatch { got: v });
        }
        let id = match obj.get("id") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => return Err(bad("id is not a string")),
        };
        let result = match obj.get("ok").and_then(Value::as_bool) {
            Some(true) => Ok(obj
                .remove("result")
                .ok_or_else(|| bad("a successful reply has no result"))?),
            Some(false) => Err(obj
                .get("error")
                .and_then(WireError::from_value)
                .ok_or_else(|| bad("a failed reply has no error code"))?),
            None => return Err(bad("the frame is not a reply: ok is not a boolean")),
        };
        Ok(Self { id, result })
    }
}

/// One request line, without its line feed.
///
/// ```
/// let line = qsi_protocol::request_line(7, "READY", serde_json::json!({}), 100).unwrap();
/// assert_eq!(line, r#"{"id":"7","op":"READY","params":{},"v":1}"#);
/// ```
// Implements: SRS109
pub fn request_line(
    id: u64,
    op: &str,
    params: Value,
    max_line: usize,
) -> Result<String, ProtocolError> {
    let line = serde_json::to_string(&json!({
        "v": VERSION, "id": id.to_string(), "op": op, "params": params,
    }))?;
    if line.len() + 1 > max_line {
        return Err(ProtocolError::LineTooLong {
            len: line.len() + 1,
            max: max_line,
        });
    }
    Ok(line)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorCode;

    // Verifies: SRS109
    // Verifies: STD109
    #[test]
    fn requests_have_the_version_1_envelope_and_a_limit() {
        let line = request_line(1, "RUN_UNTIL", json!({"until": "1000"}), MAX_LINE).unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["v"], 1);
        assert_eq!(v["id"], "1");
        assert_eq!(v["op"], "RUN_UNTIL");
        assert_eq!(v["params"]["until"], "1000");
        assert!(!line.contains('\n'));
        assert!(matches!(
            request_line(1, "RUN_UNTIL", json!({}), 10),
            Err(ProtocolError::LineTooLong { max: 10, .. })
        ));
    }

    // Verifies: SRS110
    // Verifies: STD110
    #[test]
    fn replies_are_checked() {
        let r = Reply::parse(
            r#"{"v":1,"id":"2","ok":false,"error":{"code":"time_in_past","message":"no","time":"5000"}}"#,
        )
        .unwrap();
        let e = r.result.unwrap_err();
        assert_eq!(e.code, ErrorCode::TimeInPast);
        assert_eq!(e.t, Some(5));
        let r =
            Reply::parse(r#"{"v":1,"id":null,"ok":false,"error":{"code":"busy","message":"m"}}"#);
        assert_eq!(r.unwrap().id, None);
        for line in [
            "[1]",
            r#"{"id":"1","ok":true,"result":{}}"#,
            r#"{"v":1,"id":1,"ok":true,"result":{}}"#,
            r#"{"v":1,"id":"1","ok":true}"#,
            r#"{"v":1,"id":"1","ok":false}"#,
            r#"{"v":1,"id":"1"}"#,
        ] {
            assert!(
                matches!(Reply::parse(line), Err(ProtocolError::Invalid(_))),
                "{line}"
            );
        }
        assert!(matches!(
            Reply::parse(r#"{"v":2,"type":"ACK","seq":1}"#),
            Err(ProtocolError::VersionMismatch { got: 2 })
        ));
        assert!(matches!(
            Reply::parse("{\"v\":1,"),
            Err(ProtocolError::BadJson(_))
        ));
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
}
