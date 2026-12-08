// e200 fork only. Not an upstream QEMU file.

//! QEMU's `ERROR` message as a typed value.
//!
//! The codes are the ones `docs/system/ppc/e200-sil.rst` lists under
//! "ACK, ERROR" and that `hw/misc/e200_sil.c` sends through `sil_error()`
//! (QEMU commit 76697269af, `e200_sil.c:188-205`): every ERROR carries
//! `code`, `message`, `rejected` (the refusals of the connection so far)
//! and `ref` (the request's seq, or null for a line that had no usable
//! seq). A code this client does not know is kept as
//! [`ErrorCode::Other`], never dropped.

use crate::frame::Frame;
use std::fmt;

/// One `code` of an `ERROR` message.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    BadJson,
    LineTooLong,
    BadRequest,
    BadSeq,
    VersionMismatch,
    BoardMismatch,
    MapMismatch,
    NotReady,
    UnknownType,
    UnknownSignal,
    NotDrivable,
    BadValue,
    OutOfRange,
    /// A request `t` before QEMU's virtual time (`sil_when()`).
    Late,
    /// The deferred queue already holds `max_deferred` requests.
    QueueFull,
    Busy,
    WrongMode,
    BadRef,
    Unsupported,
    Timeout,
    /// A code that the protocol document does not list.
    Other(String),
}

impl ErrorCode {
    /// Map a wire `code` onto the enum. Unknown codes are kept verbatim.
    ///
    /// ```
    /// use qsi_protocol::ErrorCode;
    /// assert_eq!(ErrorCode::parse("queue_full"), ErrorCode::QueueFull);
    /// assert_eq!(ErrorCode::parse("new_code").as_str(), "new_code");
    /// ```
    pub fn parse(code: &str) -> Self {
        match code {
            "bad_json" => Self::BadJson,
            "line_too_long" => Self::LineTooLong,
            "bad_request" => Self::BadRequest,
            "bad_seq" => Self::BadSeq,
            "version_mismatch" => Self::VersionMismatch,
            "board_mismatch" => Self::BoardMismatch,
            "map_mismatch" => Self::MapMismatch,
            "not_ready" => Self::NotReady,
            "unknown_type" => Self::UnknownType,
            "unknown_signal" => Self::UnknownSignal,
            "not_drivable" => Self::NotDrivable,
            "bad_value" => Self::BadValue,
            "out_of_range" => Self::OutOfRange,
            "late" => Self::Late,
            "queue_full" => Self::QueueFull,
            "busy" => Self::Busy,
            "wrong_mode" => Self::WrongMode,
            "bad_ref" => Self::BadRef,
            "unsupported" => Self::Unsupported,
            "timeout" => Self::Timeout,
            other => Self::Other(other.to_string()),
        }
    }

    /// The wire spelling.
    pub fn as_str(&self) -> &str {
        match self {
            Self::BadJson => "bad_json",
            Self::LineTooLong => "line_too_long",
            Self::BadRequest => "bad_request",
            Self::BadSeq => "bad_seq",
            Self::VersionMismatch => "version_mismatch",
            Self::BoardMismatch => "board_mismatch",
            Self::MapMismatch => "map_mismatch",
            Self::NotReady => "not_ready",
            Self::UnknownType => "unknown_type",
            Self::UnknownSignal => "unknown_signal",
            Self::NotDrivable => "not_drivable",
            Self::BadValue => "bad_value",
            Self::OutOfRange => "out_of_range",
            Self::Late => "late",
            Self::QueueFull => "queue_full",
            Self::Busy => "busy",
            Self::WrongMode => "wrong_mode",
            Self::BadRef => "bad_ref",
            Self::Unsupported => "unsupported",
            Self::Timeout => "timeout",
            Self::Other(code) => code,
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An `ERROR` message: the refusal of one request, which had no effect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireError {
    pub code: ErrorCode,
    pub message: String,
    /// QEMU's count of refusals on this connection, when sent.
    pub rejected: Option<u64>,
    /// The seq of the refused request; `None` when QEMU could not read one.
    pub request: Option<i64>,
    /// Virtual time of the refusal, in nanoseconds.
    pub t: Option<i64>,
}

impl WireError {
    /// The typed error of an `ERROR` frame; `None` for any other frame.
    ///
    /// ```
    /// use qsi_protocol::{ErrorCode, Frame, WireError};
    /// let f = Frame::parse(r#"{"v":2,"type":"ERROR","seq":4,"t":9,"ref":3,
    ///     "code":"late","message":"t 1 is before now, 9","rejected":1}"#).unwrap();
    /// let e = WireError::from_frame(&f).unwrap();
    /// assert_eq!(e.code, ErrorCode::Late);
    /// assert_eq!(e.request, Some(3));
    /// ```
    pub fn from_frame(frame: &Frame) -> Option<Self> {
        if !frame.is_error() {
            return None;
        }
        Some(Self {
            code: ErrorCode::parse(frame.code().unwrap_or("")),
            message: frame.message().unwrap_or("").to_string(),
            rejected: frame.raw.get("rejected").and_then(|v| v.as_u64()),
            request: frame.request_id,
            t: frame.t,
        })
    }
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.request {
            Some(seq) => write!(f, "{} (request {seq}): {}", self.code, self.message),
            None => write!(f, "{}: {}", self.code, self.message),
        }
    }
}

impl std::error::Error for WireError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_documented_code_round_trips() {
        for code in [
            "bad_json",
            "line_too_long",
            "bad_request",
            "bad_seq",
            "version_mismatch",
            "board_mismatch",
            "map_mismatch",
            "not_ready",
            "unknown_type",
            "unknown_signal",
            "not_drivable",
            "bad_value",
            "out_of_range",
            "late",
            "queue_full",
            "busy",
            "wrong_mode",
            "bad_ref",
            "unsupported",
            "timeout",
        ] {
            let parsed = ErrorCode::parse(code);
            assert!(!matches!(parsed, ErrorCode::Other(_)), "{code}");
            assert_eq!(parsed.as_str(), code);
        }
    }

    #[test]
    fn null_ref_and_missing_fields() {
        let f = Frame::parse(
            r#"{"v":2,"type":"ERROR","seq":0,"t":5,"ref":null,"code":"bad_json","message":"no"}"#,
        )
        .unwrap();
        let e = WireError::from_frame(&f).unwrap();
        assert_eq!(e.code, ErrorCode::BadJson);
        assert_eq!(e.request, None);
        assert_eq!(e.rejected, None);
        assert_eq!(e.to_string(), "bad_json: no");

        let ack = Frame::parse(r#"{"v":2,"type":"ACK","seq":1,"ref":0}"#).unwrap();
        assert!(WireError::from_frame(&ack).is_none());
    }
}
