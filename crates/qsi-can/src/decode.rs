// e200 fork only. Not an upstream QEMU file.

//! Offline decoding: frames from a recorded pad waveform, for example the
//! TX pad of a capture.

use crate::node::{Node, NodeConfig, NodeEvent, Timing};
use crate::waveform::Waveform;

/// Decode every frame on `pad` from `start` to `end`, as a listener that
/// never drives the bus. Errors are reported among the events.
// Implements: SRS064
pub fn decode_waveform(pad: &Waveform, timing: Timing, start: i64, end: i64) -> Vec<NodeEvent> {
    let mut cfg = NodeConfig::new(timing);
    cfg.listen_only = true;
    cfg.ack = false;
    cfg.require_ack = false;
    cfg.error_flags = false;
    let mut node = Node::new(cfg, start);
    let mut out = Vec::new();
    let mut events = Vec::new();
    node.advance(pad, end, &mut out, &mut events);
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bits::wire_bits;
    use crate::CanFrame;

    // Verifies: SRS064
    // Verifies: STD064
    #[test]
    fn decodes_frames_from_a_recorded_pad() {
        let timing = Timing::new(500_000, 750).unwrap();
        let mut pad = Waveform::new(true);
        let mut t = 20 * timing.bit_ns;
        let frames: Vec<CanFrame> = ["123#DEADBEEF", "18FF0001#01"]
            .iter()
            .map(|s| CanFrame::parse(s).unwrap())
            .collect();
        for frame in &frames {
            let mut bits = wire_bits(frame);
            bits[stuffed_ack(frame)] = false; /* another node's ACK */
            for level in bits {
                pad.push(t, level);
                t += timing.bit_ns;
            }
            t += 3 * timing.bit_ns;
        }
        let got: Vec<CanFrame> = decode_waveform(&pad, timing, 0, t)
            .into_iter()
            .filter_map(|e| match e {
                NodeEvent::Received { frame, .. } => Some(frame),
                _ => None,
            })
            .collect();
        assert_eq!(got, frames);
    }

    fn stuffed_ack(frame: &CanFrame) -> usize {
        crate::bits::stuffed_bits(frame).len() + 1
    }
}
