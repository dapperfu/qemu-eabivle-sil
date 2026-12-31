// SPDX-License-Identifier: GPL-2.0-or-later

//! Byte stream to replies, without I/O.
//!
//! Bytes are collected up to the line feed. A line that does not fit in
//! the limit with its line feed is dropped whole and reported once, when
//! its line feed arrives; a line of only blanks is skipped. A reply split
//! across reads, an oversized line and bytes that are not UTF-8 are each
//! reported as one error without losing the alignment of later lines.

use crate::frame::{ProtocolError, Reply, MAX_LINE};

/// Incremental JSON Lines decoder.
#[derive(Debug)]
pub struct LineDecoder {
    line: Vec<u8>,
    /// Bytes of the current line beyond what `max` allows.
    overflow: usize,
    max: usize,
}

impl Default for LineDecoder {
    fn default() -> Self {
        Self::with_limit(MAX_LINE)
    }
}

impl LineDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// A decoder for lines of at most `max` bytes with their line feed.
    pub fn with_limit(max: usize) -> Self {
        Self {
            line: Vec::new(),
            overflow: 0,
            max,
        }
    }

    /// Feed bytes; returns one result per completed line, in order.
    ///
    /// ```
    /// use qsi_protocol::LineDecoder;
    /// let mut d = LineDecoder::new();
    /// assert!(d.push(br#"{"v":1,"id":"1","#).is_empty());
    /// let out = d.push(b"\"ok\":true,\"result\":{}}\n");
    /// assert_eq!(out.len(), 1);
    /// assert_eq!(out[0].as_ref().unwrap().id.as_deref(), Some("1"));
    /// assert!(d.is_idle());
    /// ```
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Result<Reply, ProtocolError>> {
        let mut out = Vec::new();
        for &b in bytes {
            if b != b'\n' {
                // At most max - 1 bytes come before the line feed.
                if self.overflow == 0 && self.line.len() < self.max - 1 {
                    self.line.push(b);
                } else {
                    self.overflow += 1;
                }
                continue;
            }
            if let Some(result) = self.finish_line() {
                out.push(result);
            }
        }
        out
    }

    /// True when no partial line is buffered.
    pub fn is_idle(&self) -> bool {
        self.line.is_empty() && self.overflow == 0
    }

    /// The peer closed the stream: a buffered partial line is an error.
    pub fn finish(&mut self) -> Result<(), ProtocolError> {
        if self.is_idle() {
            return Ok(());
        }
        let len = self.line.len() + self.overflow;
        self.line.clear();
        self.overflow = 0;
        Err(ProtocolError::Truncated { len })
    }

    fn finish_line(&mut self) -> Option<Result<Reply, ProtocolError>> {
        let result = if self.overflow > 0 {
            Some(Err(ProtocolError::LineTooLong {
                len: self.line.len() + self.overflow + 1,
                max: self.max,
            }))
        } else if self.line.iter().all(|b| matches!(b, b' ' | b'\t' | b'\r')) {
            None
        } else {
            Some(match std::str::from_utf8(&self.line) {
                Ok(text) => Reply::parse(text),
                Err(e) => Err(ProtocolError::BadUtf8 {
                    offset: e.valid_up_to(),
                }),
            })
        };
        self.line.clear();
        self.overflow = 0;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK: &[u8] = b"{\"v\":1,\"id\":\"9\",\"ok\":true,\"result\":{}}\n";

    #[test]
    fn reply_split_byte_by_byte() {
        let mut d = LineDecoder::new();
        let (last, head) = OK.split_last().unwrap();
        for b in head {
            assert!(d.push(&[*b]).is_empty());
        }
        assert!(!d.is_idle());
        let out = d.push(&[*last]);
        assert_eq!(out[0].as_ref().unwrap().id.as_deref(), Some("9"));
    }

    #[test]
    fn several_replies_in_one_read_and_blank_lines() {
        let mut d = LineDecoder::new();
        let out = d.push(&[OK, b" \t\r\n", OK].concat());
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(Result::is_ok));
    }

    // Verifies: SRS110
    // Verifies: STD110
    #[test]
    fn oversized_line_is_one_error_and_the_next_line_survives() {
        let mut d = LineDecoder::with_limit(OK.len());
        let big = [vec![b'x'; 3 * OK.len()], b"\n".to_vec()].concat();
        let mut out = Vec::new();
        for chunk in big.chunks(7) {
            out.extend(d.push(chunk));
        }
        assert_eq!(out.len(), 1);
        assert!(matches!(
            out[0],
            Err(ProtocolError::LineTooLong { len, max }) if len == big.len() && max == OK.len()
        ));
        // Exactly the limit is accepted.
        assert!(d.push(OK)[0].is_ok());
    }

    #[test]
    fn invalid_utf8_is_reported_with_its_offset() {
        let mut d = LineDecoder::new();
        let out = d.push(b"{\"v\":1,\"id\":\"\xff\"}\n");
        assert!(matches!(out[0], Err(ProtocolError::BadUtf8 { offset: 13 })));
        assert!(d.push(OK)[0].is_ok());
    }

    #[test]
    fn a_partial_line_at_close_is_truncated() {
        let mut d = LineDecoder::new();
        assert!(d.finish().is_ok());
        assert!(d.push(b"{\"v\":1").is_empty());
        assert!(matches!(
            d.finish(),
            Err(ProtocolError::Truncated { len: 6 })
        ));
        assert!(d.is_idle());
    }
}
