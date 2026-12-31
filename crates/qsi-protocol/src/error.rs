// SPDX-License-Identifier: GPL-2.0-or-later

//! The `error` of a failed reply as a typed value.
//!
//! The codes are those of "Errors" in `docs/protocol.md` of e200-rs, and
//! three that this client raises itself. A code this client does not know
//! is kept as [`ErrorCode::Other`], never dropped.

use serde_json::Value;
use std::fmt;

/// One `code` of an error.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    Malformed,
    InvalidRequest,
    TooLarge,
    UnsupportedVersion,
    HelloRequired,
    UnknownOperation,
    InvalidParams,
    UnknownName,
    InvalidState,
    /// A request time before the current virtual time.
    TimeInPast,
    LimitExceeded,
    Strict,
    Unavailable,
    SnapshotRejected,
    Busy,
    Internal,
    /// Found by this client: another board than the user expects.
    BoardMismatch,
    /// Found by this client: another configuration than the user expects.
    MapMismatch,
    /// Found by this client: the simulator has no such operation.
    Unsupported,
    /// A code that the protocol document does not list.
    Other(String),
}

impl ErrorCode {
    /// Map a wire `code` onto the enum. Unknown codes are kept verbatim.
    ///
    /// ```
    /// use qsi_protocol::ErrorCode;
    /// assert_eq!(ErrorCode::parse("time_in_past"), ErrorCode::TimeInPast);
    /// assert_eq!(ErrorCode::parse("new_code").as_str(), "new_code");
    /// ```
    pub fn parse(code: &str) -> Self {
        match code {
            "malformed" => Self::Malformed,
            "invalid_request" => Self::InvalidRequest,
            "too_large" => Self::TooLarge,
            "unsupported_version" => Self::UnsupportedVersion,
            "hello_required" => Self::HelloRequired,
            "unknown_operation" => Self::UnknownOperation,
            "invalid_params" => Self::InvalidParams,
            "unknown_name" => Self::UnknownName,
            "invalid_state" => Self::InvalidState,
            "time_in_past" => Self::TimeInPast,
            "limit_exceeded" => Self::LimitExceeded,
            "strict" => Self::Strict,
            "unavailable" => Self::Unavailable,
            "snapshot_rejected" => Self::SnapshotRejected,
            "busy" => Self::Busy,
            "internal" => Self::Internal,
            "board_mismatch" => Self::BoardMismatch,
            "map_mismatch" => Self::MapMismatch,
            "unsupported" => Self::Unsupported,
            other => Self::Other(other.to_string()),
        }
    }

    /// The wire spelling.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Malformed => "malformed",
            Self::InvalidRequest => "invalid_request",
            Self::TooLarge => "too_large",
            Self::UnsupportedVersion => "unsupported_version",
            Self::HelloRequired => "hello_required",
            Self::UnknownOperation => "unknown_operation",
            Self::InvalidParams => "invalid_params",
            Self::UnknownName => "unknown_name",
            Self::InvalidState => "invalid_state",
            Self::TimeInPast => "time_in_past",
            Self::LimitExceeded => "limit_exceeded",
            Self::Strict => "strict",
            Self::Unavailable => "unavailable",
            Self::SnapshotRejected => "snapshot_rejected",
            Self::Busy => "busy",
            Self::Internal => "internal",
            Self::BoardMismatch => "board_mismatch",
            Self::MapMismatch => "map_mismatch",
            Self::Unsupported => "unsupported",
            Self::Other(code) => code,
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The refusal of one request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireError {
    pub code: ErrorCode,
    pub message: String,
    /// Points of a `WAVE` that were scheduled before it failed.
    pub committed: Option<u64>,
    /// Virtual time a failed run reached, in nanoseconds.
    pub t: Option<i64>,
}

impl WireError {
    /// An error this client raises itself.
    pub fn local(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            committed: None,
            t: None,
        }
    }

    /// The typed form of an `error` object; `None` without a code.
    pub fn from_value(raw: &Value) -> Option<Self> {
        let dec = |name: &str| raw.get(name)?.as_str()?.parse::<u64>().ok();
        Some(Self {
            code: ErrorCode::parse(raw.get("code")?.as_str()?),
            message: raw
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            committed: dec("committed"),
            t: raw
                .get("time")
                .and_then(|t| crate::units::ns_from_wire(t).ok()),
        })
    }
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.code)?;
        if !self.message.is_empty() {
            write!(f, ": {}", self.message)?;
        }
        Ok(())
    }
}

impl std::error::Error for WireError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_code_round_trips() {
        for code in [
            "malformed",
            "invalid_request",
            "too_large",
            "unsupported_version",
            "hello_required",
            "unknown_operation",
            "invalid_params",
            "unknown_name",
            "invalid_state",
            "time_in_past",
            "limit_exceeded",
            "strict",
            "unavailable",
            "snapshot_rejected",
            "busy",
            "internal",
            "board_mismatch",
            "map_mismatch",
            "unsupported",
        ] {
            let parsed = ErrorCode::parse(code);
            assert!(!matches!(parsed, ErrorCode::Other(_)), "{code}");
            assert_eq!(parsed.as_str(), code);
        }
    }

    #[test]
    fn details_are_read_and_a_missing_code_is_not_an_error_object() {
        let e = WireError::from_value(&serde_json::json!(
            {"code": "limit_exceeded", "message": "m", "committed": "7", "time": "1999"}
        ))
        .unwrap();
        assert_eq!((e.committed, e.t), (Some(7), Some(1)));
        assert_eq!(e.to_string(), "limit_exceeded: m");
        assert!(WireError::from_value(&serde_json::json!({"message": "m"})).is_none());
    }
}
