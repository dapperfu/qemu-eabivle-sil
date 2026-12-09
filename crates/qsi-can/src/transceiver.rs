// e200 fork only. Not an upstream QEMU file.

//! The two-pad side of the encoder. It stands where a CAN transceiver and
//! the rest of the bus would: it takes the controller's TX pad waveform,
//! puts it on a virtual bus together with one soft [`Node`], and yields the
//! level for the controller's RX pad.
//!
//! The bus is wired-AND: it is dominant while the TX pad or the node is
//! dominant. The RX pad follows the bus after the loop delay the caller
//! adds to every edge time returned here.

use crate::node::{Node, NodeConfig, NodeEvent};
use crate::waveform::{Edge, Waveform};
use crate::CanFrame;

#[derive(Clone, Debug)]
pub struct Transceiver {
    node: Node,
    tx_pad: Waveform,
    node_out: Waveform,
    /// The controller reads its own TX level back on RX, as on hardware.
    echo: bool,
    rx_level: bool,
    horizon: i64,
    stale_edges: u64,
}

impl Transceiver {
    /// `tx_level` is the TX pad level at virtual time `start`.
    pub fn new(cfg: NodeConfig, echo: bool, tx_level: bool, start: i64) -> Self {
        Self {
            node: Node::new(cfg, start),
            tx_pad: Waveform::new(tx_level),
            node_out: Waveform::new(true),
            echo,
            rx_level: !echo || tx_level,
            horizon: start,
            stale_edges: 0,
        }
    }

    /// RX pad level after the edges returned so far.
    pub fn rx_level(&self) -> bool {
        self.rx_level
    }

    /// TX pad edges that arrived for a time already simulated, and were
    /// applied at the horizon instead.
    pub fn stale_edges(&self) -> u64 {
        self.stale_edges
    }

    /// Frames the host side has queued and the bus has not yet carried.
    pub fn backlog(&self) -> usize {
        self.node.backlog()
    }

    /// A level observed on the controller's TX pad at virtual time `t`.
    pub fn tx_edge(&mut self, t: i64, level: bool) {
        let at = if t <= self.horizon {
            if level != self.tx_pad.last_level() {
                self.stale_edges += 1;
            }
            self.horizon + 1
        } else {
            t
        };
        self.tx_pad.push(at, level);
    }

    /// Queue a frame from the host side for the controller to receive.
    pub fn send(&mut self, frame: CanFrame) -> bool {
        self.node.send(frame)
    }

    /// Simulate the bus to virtual time `until`, which every TX pad edge up
    /// to then must have reached through [`Self::tx_edge`]. RX pad edges
    /// are appended to `rx` in bus time, each later than the previous
    /// `until`; the caller adds its loop delay.
    // Implements: SRS061
    pub fn advance(&mut self, until: i64, rx: &mut Vec<Edge>, events: &mut Vec<NodeEvent>) {
        if until <= self.horizon {
            return;
        }
        let mut node_edges = Vec::new();
        self.node
            .advance(&self.tx_pad, until, &mut node_edges, events);
        for edge in &node_edges {
            self.node_out.push(edge.t, edge.level);
        }
        let mut times: Vec<i64> = node_edges.iter().map(|e| e.t).collect();
        if self.echo {
            times.extend(self.tx_pad.times_in(self.horizon, until));
        }
        times.sort_unstable();
        times.dedup();
        for t in times {
            let level = (!self.echo || self.tx_pad.level_at(t)) && self.node_out.level_at(t);
            if level != self.rx_level {
                self.rx_level = level;
                rx.push(Edge { t, level });
            }
        }
        self.horizon = until;
        let keep = until - 4 * self.node.config().timing.bit_ns;
        self.tx_pad.prune(keep);
        self.node_out.prune(keep);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::{BusError, Timing};

    /// A controller behind the two pads: a second soft node whose output is
    /// the TX pad and whose bus view is the RX pad.
    struct Bench {
        xcvr: Transceiver,
        mcu: Node,
        rx_pad: Waveform,
        now: i64,
        quantum: i64,
        delay: i64,
        host: Vec<NodeEvent>,
        target: Vec<NodeEvent>,
        rx_edges: Vec<Edge>,
    }

    impl Bench {
        fn new(host: NodeConfig, target: NodeConfig, echo: bool) -> Self {
            let quantum = host.timing.bit_ns / 8;
            Self {
                xcvr: Transceiver::new(host, echo, true, 0),
                mcu: Node::new(target, 0),
                rx_pad: Waveform::new(true),
                now: 0,
                quantum,
                delay: 2 * quantum,
                host: Vec::new(),
                target: Vec::new(),
                rx_edges: Vec::new(),
            }
        }

        fn run_bits(&mut self, bits: i64) {
            let end = self.now + bits * self.xcvr.node.config().timing.bit_ns;
            while self.now < end {
                self.now += self.quantum;
                let mut tx = Vec::new();
                self.mcu
                    .advance(&self.rx_pad, self.now, &mut tx, &mut self.target);
                for edge in tx {
                    self.xcvr.tx_edge(edge.t, edge.level);
                }
                let mut rx = Vec::new();
                self.xcvr.advance(self.now, &mut rx, &mut self.host);
                for edge in rx {
                    assert!(edge.t + self.delay > self.now, "RX edge is in the past");
                    self.rx_pad.push(edge.t + self.delay, edge.level);
                    self.rx_edges.push(edge);
                }
            }
        }
    }

    fn config() -> NodeConfig {
        NodeConfig::new(Timing::new(500_000, 750).unwrap())
    }

    fn received(events: &[NodeEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                NodeEvent::Received { frame, .. } => Some(frame.to_string()),
                _ => None,
            })
            .collect()
    }

    fn transmitted(events: &[NodeEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                NodeEvent::Transmitted { frame, .. } => Some(frame.to_string()),
                _ => None,
            })
            .collect()
    }

    fn errors(events: &[NodeEvent]) -> Vec<BusError> {
        events
            .iter()
            .filter_map(|e| match e {
                NodeEvent::Error { kind, .. } => Some(*kind),
                _ => None,
            })
            .collect()
    }

    const FRAMES: [&str; 5] = [
        "123#DEADBEEF",
        "000#0000000000000000",
        "7FF#FFFFFFFFFFFFFFFF",
        "18FF0001#0102030405060708",
        "321#R4",
    ];

    // Verifies: SRS061
    #[test]
    fn host_frames_reach_the_controller_on_the_rx_pad() {
        let mut bench = Bench::new(config(), config(), true);
        bench.run_bits(20);
        for text in FRAMES {
            assert!(bench.xcvr.send(CanFrame::parse(text).unwrap()));
        }
        bench.run_bits(5 * 170);
        assert_eq!(received(&bench.target), FRAMES);
        assert_eq!(transmitted(&bench.host), FRAMES);
        assert_eq!(errors(&bench.host), []);
        assert_eq!(errors(&bench.target), []);
        assert_eq!(bench.xcvr.backlog(), 0);
    }

    // Verifies: SRS061
    #[test]
    fn controller_frames_on_the_tx_pad_reach_the_host_and_are_acknowledged() {
        let mut bench = Bench::new(config(), config(), true);
        bench.run_bits(20);
        for text in FRAMES {
            bench.mcu.send(CanFrame::parse(text).unwrap());
        }
        bench.run_bits(5 * 170);
        assert_eq!(received(&bench.host), FRAMES);
        assert_eq!(transmitted(&bench.target), FRAMES);
        assert_eq!(errors(&bench.host), []);
        assert_eq!(errors(&bench.target), []);
    }

    // Verifies: SRS062
    // Verifies: STD062
    #[test]
    fn both_directions_arbitrate_and_the_lower_identifier_goes_first() {
        let mut bench = Bench::new(config(), config(), true);
        bench.run_bits(20);
        bench.xcvr.send(CanFrame::parse("200#11").unwrap());
        bench.mcu.send(CanFrame::parse("100#22").unwrap());
        bench.run_bits(400);
        assert_eq!(received(&bench.host), ["100#22"]);
        assert_eq!(received(&bench.target), ["200#11"]);
        let first_done = |events: &[NodeEvent]| {
            events.iter().find_map(|e| match e {
                NodeEvent::Transmitted { t, .. } => Some(*t),
                _ => None,
            })
        };
        assert!(first_done(&bench.target) < first_done(&bench.host));
        assert_eq!(errors(&bench.host), []);
        assert_eq!(errors(&bench.target), []);
    }

    // Verifies: SRS062
    // Verifies: STD062
    #[test]
    fn without_an_acknowledging_node_the_controller_sees_an_ack_error() {
        let mut host = config();
        host.ack = false;
        host.error_flags = false;
        let mut target = config();
        target.max_attempts = 2;
        let mut bench = Bench::new(host, target, true);
        bench.run_bits(20);
        bench.mcu.send(CanFrame::parse("123#01").unwrap());
        bench.run_bits(400);
        assert_eq!(errors(&bench.target), [BusError::Ack, BusError::Ack]);
        assert!(bench
            .target
            .iter()
            .any(|e| matches!(e, NodeEvent::Dropped { .. })));
        assert_eq!(transmitted(&bench.target), Vec::<String>::new());
    }

    #[test]
    fn listen_only_decodes_without_driving_the_rx_pad() {
        let mut host = config();
        host.listen_only = true;
        host.ack = false;
        let mut target = config();
        target.require_ack = false;
        let mut bench = Bench::new(host, target, false);
        assert!(!bench.xcvr.send(CanFrame::parse("123#01").unwrap()));
        bench.run_bits(20);
        bench.mcu.send(CanFrame::parse("123#C0FFEE").unwrap());
        bench.run_bits(200);
        assert_eq!(received(&bench.host), ["123#C0FFEE"]);
        assert_eq!(bench.rx_edges, []);
    }

    #[test]
    fn the_rx_pad_carries_the_exact_wire_bits_of_a_host_frame() {
        let mut target = config();
        target.listen_only = true;
        target.ack = false;
        let mut host = config();
        host.require_ack = false;
        let mut bench = Bench::new(host, target, true);
        bench.run_bits(20);
        let frame = CanFrame::parse("555#A5").unwrap();
        bench.xcvr.send(frame);
        bench.run_bits(200);
        let bit = config().timing.bit_ns;
        let start = bench.rx_edges[0].t;
        let mut pad = Waveform::new(true);
        for edge in &bench.rx_edges {
            pad.push(edge.t, edge.level);
        }
        let wire = crate::bits::wire_bits(&frame);
        let sampled: Vec<bool> = (0..wire.len() as i64)
            .map(|i| pad.level_at(start + i * bit + bit / 2))
            .collect();
        assert_eq!(sampled, wire);
        assert_eq!(received(&bench.target), ["555#A5"]);
    }
}
