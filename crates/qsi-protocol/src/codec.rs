// e200 fork only. Not an upstream QEMU file.

//! Byte stream to frames, without I/O.
//!
//! This mirrors QEMU's receive side, `json_lines_receive()` in
//! `hw/misc/e200_sil.c` (lines 103-133 at commit 76697269af): bytes are
//! collected up to the line feed; a line that does not fit in
//! [`MAX_LINE`] bytes with its line feed is dropped whole and reported
//! once, when its line feed arrives; a line of only blanks is skipped.
//! The client applies the same rules to what QEMU sends, so a frame split
//! across reads, an oversized frame and bytes that are not UTF-8 are each
//! reported as one error without losing the alignment of later lines.

use crate::frame::{Frame, ProtocolError, MAX_LINE};

/// Incremental JSON Lines decoder.
#[derive(Debug, Default)]
pub struct LineDecoder {
    line: Vec<u8>,
    /// Bytes of the current line beyond what [`MAX_LINE`] allows.
    overflow: usize,
}

impl LineDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed bytes; returns one result per completed line, in order.
    ///
    /// ```
    /// use qsi_protocol::LineDecoder;
    /// let mut d = LineDecoder::new();
    /// assert!(d.push(br#"{"v":2,"type":"SYNC","#).is_empty());
    /// let out = d.push(b"\"seq\":0,\"t\":5}\n");
    /// assert_eq!(out.len(), 1);
    /// assert_eq!(out[0].as_ref().unwrap().kind, "SYNC");
    /// assert!(d.is_idle());
    /// ```
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Result<Frame, ProtocolError>> {
        let mut out = Vec::new();
        for &b in bytes {
            if b != b'\n' {
                // QEMU keeps at most MAX_LINE - 1 bytes before the line feed.
                if self.overflow == 0 && self.line.len() < MAX_LINE - 1 {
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

    fn finish_line(&mut self) -> Option<Result<Frame, ProtocolError>> {
        let result = if self.overflow > 0 {
            Some(Err(ProtocolError::LineTooLong {
                len: self.line.len() + self.overflow + 1,
                max: MAX_LINE,
            }))
        } else if self.line.iter().all(|b| matches!(b, b' ' | b'\t' | b'\r')) {
            None
        } else {
            Some(match std::str::from_utf8(&self.line) {
                Ok(text) => Frame::parse(text),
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

    #[test]
    fn frame_split_byte_by_byte() {
        let line = br#"{"v":2,"type":"ACK","seq":3,"t":7,"ref":1}"#;
        let mut d = LineDecoder::new();
        for b in line.iter() {
            assert!(d.push(&[*b]).is_empty());
        }
        assert!(!d.is_idle());
        let out = d.push(b"\n");
        let frame = out.into_iter().next().unwrap().unwrap();
        assert_eq!((frame.kind.as_str(), frame.seq), ("ACK", 3));
        assert_eq!(frame.request_id, Some(1));
    }

    #[test]
    fn several_frames_in_one_read_and_blank_lines() {
        let mut d = LineDecoder::new();
        let out = d.push(
            b"{\"v\":2,\"type\":\"SYNC\",\"seq\":0,\"t\":1}\n \t\r\n{\"v\":2,\"type\":\"SYNC\",\"seq\":1,\"t\":2}\r\n",
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[1].as_ref().unwrap().seq, 1);
    }

    #[test]
    fn oversized_frame_is_one_error_and_the_next_line_survives() {
        let mut d = LineDecoder::new();
        let mut big = br#"{"v":2,"type":"OBSERVE","seq":0,"pad":""#.to_vec();
        big.extend(vec![b'x'; MAX_LINE]);
        big.extend_from_slice(b"\"}\n");
        // Deliver in chunks, as a socket would.
        let mut out = Vec::new();
        for chunk in big.chunks(4096) {
            out.extend(d.push(chunk));
        }
        assert_eq!(out.len(), 1);
        match &out[0] {
            Err(ProtocolError::LineTooLong { len, max }) => {
                assert_eq!(*max, MAX_LINE);
                assert_eq!(*len, big.len());
            }
            other => panic!("expected LineTooLong, got {other:?}"),
        }
        let next = d.push(b"{\"v\":2,\"type\":\"SYNC\",\"seq\":1,\"t\":3}\n");
        assert_eq!(next[0].as_ref().unwrap().kind, "SYNC");
    }

    #[test]
    fn exactly_max_line_with_its_line_feed_is_accepted() {
        let head = br#"{"v":2,"type":"DIAG","seq":0,"message":""#;
        let tail = br#""}"#;
        let pad = MAX_LINE - 1 - head.len() - tail.len();
        let mut line = head.to_vec();
        line.extend(vec![b'y'; pad]);
        line.extend_from_slice(tail);
        assert_eq!(line.len() + 1, MAX_LINE);
        let mut d = LineDecoder::new();
        let mut bytes = line.clone();
        bytes.push(b'\n');
        let out = d.push(&bytes);
        assert_eq!(out[0].as_ref().unwrap().kind, "DIAG");

        // One byte more is too long.
        let mut longer = line;
        longer.insert(head.len(), b'y');
        longer.push(b'\n');
        let out = d.push(&longer);
        assert!(matches!(out[0], Err(ProtocolError::LineTooLong { .. })));
    }

    #[test]
    fn invalid_utf8_is_reported_with_its_offset() {
        let mut d = LineDecoder::new();
        let out = d.push(b"{\"v\":2,\"type\":\"\xff\xfe\",\"seq\":0}\n");
        assert!(matches!(out[0], Err(ProtocolError::BadUtf8 { offset: 15 })));
        // Alignment is kept for the next frame.
        let out = d.push(b"{\"v\":2,\"type\":\"SYNC\",\"seq\":1}\n");
        assert!(out[0].is_ok());
    }

    #[test]
    fn malformed_json_and_non_objects() {
        let mut d = LineDecoder::new();
        let out = d.push(b"{\"v\":2,\n[1,2]\n\"text\"\n{\"type\":\"ACK\",\"seq\":0}\n");
        assert_eq!(out.len(), 4);
        assert!(matches!(out[0], Err(ProtocolError::BadJson(_))));
        assert!(matches!(out[1], Err(ProtocolError::Invalid(_))));
        assert!(matches!(out[2], Err(ProtocolError::Invalid(_))));
        assert!(matches!(out[3], Err(ProtocolError::Invalid(_))));
    }

    #[test]
    fn a_partial_frame_at_close_is_truncated() {
        let mut d = LineDecoder::new();
        assert!(d.finish().is_ok());
        assert!(d.push(br#"{"v":2,"type":"SY"#).is_empty());
        assert!(matches!(
            d.finish(),
            Err(ProtocolError::Truncated { len: 17 })
        ));
        assert!(d.is_idle());
    }
}
