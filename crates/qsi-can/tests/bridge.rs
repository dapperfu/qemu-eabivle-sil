//! The duplexer against a stand-in for e200-sim: a session
//! with a CAN controller behind two pads. The controller is a soft node,
//! so this checks the encoder and the protocol traffic, not FlexCAN.

use qsi_can::{
    run_bridge, BridgeConfig, CanFrame, Direction, FramePort, Node, NodeConfig, NodeEvent, Timing,
    Waveform,
};
use qsi_client::{Client, Hello};
use qsi_fake_sim::{Config, Drives, FakeSim, Idle, Levels, Model, Pad};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

struct Port {
    inbound: VecDeque<CanFrame>,
    sent: Vec<CanFrame>,
}

impl FramePort for Port {
    fn try_recv(&mut self) -> Result<Option<CanFrame>, String> {
        Ok(self.inbound.pop_front())
    }

    fn send(&mut self, frame: &CanFrame) -> Result<(), String> {
        self.sent.push(*frame);
        Ok(())
    }
}

/// The controller behind PB0 (TX) and PB1 (RX).
struct Controller {
    node: Node,
    rx: Waveform,
    now: i64,
    to_send: Vec<CanFrame>,
    seen: Arc<Mutex<Vec<NodeEvent>>>,
    tx: bool,
}

impl Controller {
    fn new(timing: Timing, to_send: Vec<CanFrame>) -> (Self, Arc<Mutex<Vec<NodeEvent>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let controller = Self {
            node: Node::new(NodeConfig::new(timing), 0),
            rx: Waveform::new(true),
            now: 0,
            to_send,
            seen: seen.clone(),
            tx: true,
        };
        (controller, seen)
    }
}

/// Virtual time at which the firmware queues its frames.
const SEND_AT: i64 = 40_000;

impl Model for Controller {
    fn react(&mut self, now: i64, levels: &Levels) -> Drives {
        self.now = now;
        self.rx.push(now, levels["PB1"].logic != Some(false));
        if now >= SEND_AT {
            for frame in self.to_send.drain(..) {
                self.node.send(frame);
            }
        }
        let mut edges = Vec::new();
        let mut seen = self.seen.lock().unwrap();
        self.node.advance(&self.rx, now, &mut edges, &mut seen);
        if let Some(edge) = edges.last() {
            assert_eq!(edge.t, now, "the model acts at every edge of its node");
            self.tx = edge.level;
        }
        vec![("PB0".into(), Some(self.tx))]
    }

    /// The next edge if the bus stays as it is. A change of RX comes with
    /// a call of `react`, after which this is asked again.
    fn next(&self) -> Option<i64> {
        if self.now < SEND_AT {
            return Some(SEND_AT);
        }
        let ahead = self.now + 4_000;
        let mut edges = Vec::new();
        self.node
            .clone()
            .advance(&self.rx, ahead, &mut edges, &mut Vec::new());
        Some(edges.first().map_or(ahead, |e| e.t))
    }
}

fn machine(controller: Controller) -> FakeSim {
    FakeSim::spawn(
        Config::new(vec![
            Pad::new("PB0", Idle::High),
            Pad::new("PB1", Idle::High),
        ])
        .model(controller),
    )
}

fn frames(texts: &[&str]) -> Vec<CanFrame> {
    texts.iter().map(|t| CanFrame::parse(t).unwrap()).collect()
}

// Verifies: SRS112
// Verifies: STD061
#[tokio::test]
async fn frames_cross_both_ways_between_the_host_port_and_the_pads() {
    let timing = Timing::new(500_000, 750).unwrap();
    let quantum = timing.bit_ns / 8;
    let from_controller = frames(&["100#C0FFEE", "1ABCDEF0#0102030405060708"]);
    let from_host = frames(&["123#DEADBEEF", "7FF#", "200#R3"]);
    let (controller, seen) = Controller::new(timing, from_controller.clone());
    let sim = machine(controller);

    let mut client = Client::connect(&sim.address().parse().unwrap())
        .await
        .unwrap();
    client.hello(Hello::lockstep(quantum)).await.unwrap();
    let mut port = Port {
        inbound: from_host.iter().copied().collect(),
        sent: Vec::new(),
    };
    let cfg = BridgeConfig {
        tx_pin: "PB0".into(),
        rx_pin: "PB1".into(),
        node: NodeConfig::new(timing),
        echo: true,
        loop_delay_ns: 2 * quantum,
        duration_ns: Some(900 * timing.bit_ns),
    };
    let mut logged = Vec::new();
    let stats = run_bridge(&mut client, &mut port, &cfg, &mut |dir, frame, t| {
        logged.push((dir, *frame, t))
    })
    .await
    .unwrap();
    drop(client);
    for op in ["DRIVE", "RELEASE"] {
        for params in sim.params(op) {
            assert_eq!(params["endpoint"], "dut.PB1", "only the RX pad is driven");
        }
    }
    let events = seen.lock().unwrap();

    let mut got: Vec<CanFrame> = events
        .iter()
        .filter_map(|e| match e {
            NodeEvent::Received { frame, .. } => Some(*frame),
            _ => None,
        })
        .collect();
    got.sort_by_key(|f| f.id.raw());
    let mut want = from_host.clone();
    want.sort_by_key(|f| f.id.raw());
    assert_eq!(got, want, "controller received the host frames");
    assert_eq!(
        port.sent, from_controller,
        "host received the controller frames"
    );
    assert!(
        !events.iter().any(|e| matches!(e, NodeEvent::Error { .. })),
        "controller saw bus errors: {events:?}"
    );
    assert_eq!(stats.to_target, 3);
    assert_eq!(stats.to_host, 2);
    assert_eq!(stats.bus_errors, 0);
    assert_eq!(stats.late_edges, 0);
    assert_eq!(stats.unreadable_tx, 0);
    assert_eq!(stats.virtual_ns, 900 * timing.bit_ns);
    /* The log names every crossing, in virtual-time order. */
    assert_eq!(logged.len(), 5);
    assert!(logged.windows(2).all(|w| w[0].2 <= w[1].2));
    let to_target = logged.iter().filter(|l| l.0 == Direction::ToTarget).count();
    assert_eq!(to_target, 3);
}

// Verifies: SRS063
// Verifies: STD063
#[tokio::test]
async fn a_loop_delay_shorter_than_the_quantum_is_refused() {
    let timing = Timing::new(500_000, 750).unwrap();
    let sim = machine(Controller::new(timing, Vec::new()).0);
    let mut client = Client::connect(&sim.address().parse().unwrap())
        .await
        .unwrap();
    client.hello(Hello::lockstep(500)).await.unwrap();
    let mut port = Port {
        inbound: VecDeque::new(),
        sent: Vec::new(),
    };
    let cfg = BridgeConfig {
        tx_pin: "PB0".into(),
        rx_pin: "PB1".into(),
        node: NodeConfig::new(timing),
        echo: true,
        loop_delay_ns: 250,
        duration_ns: Some(1000),
    };
    let err = run_bridge(&mut client, &mut port, &cfg, &mut |_, _, _| {})
        .await
        .unwrap_err();
    assert!(err
        .to_string()
        .contains("shorter than the lockstep quantum"));
}
