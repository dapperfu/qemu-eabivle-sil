// e200 fork only. Not an upstream QEMU file.

//! The duplexer against a stand-in for QEMU: a lockstep harness socket
//! with a CAN controller behind two pads. The controller is a soft node,
//! so this checks the encoder and the protocol traffic, not FlexCAN.

use qsi_can::{
    run_bridge, BridgeConfig, CanFrame, Direction, FramePort, Node, NodeConfig, NodeEvent, Timing,
    Waveform,
};
use qsi_client::{Client, Hello};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::PathBuf;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

const TX: &str = "net:PB0";
const RX: &str = "net:PB1";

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

fn ready(seq: i64, reference: i64, quantum: i64) -> Value {
    json!({
        "v": 2, "type": "READY", "seq": seq, "ref": reference, "t": 0,
        "session": "s", "soc": "MPC5744P", "machine": "devkit-mpc5744p",
        "board": "DEVKIT-MPC5744P", "rev": "E1", "source": "schematic",
        "map_hash": "abcd", "codec": "json-lines", "mode": "lockstep",
        "quantum_ns": quantum, "strict": true, "observe": "events",
        "timebase": {"unit": "ns", "clock": "virtual", "icount": true},
        "io_mv": 3300, "max_line": 65536, "max_deferred": 4096,
        "features": ["drive", "sample", "lockstep"],
        "nets": ["PB0", "PB1"],
        "pads": [
            {"pad": "PB0", "net": "PB0", "lqfp": 76, "ball": "A1"},
            {"pad": "PB1", "net": "PB1", "lqfp": 77, "ball": "A2"}
        ]
    })
}

/// Serve one harness session. Returns what the controller saw.
async fn machine(
    listener: UnixListener,
    mut controller: Node,
    to_send: Vec<CanFrame>,
) -> Vec<NodeEvent> {
    let (stream, _) = listener.accept().await.unwrap();
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    let mut rx_pad = Waveform::new(true);
    let mut tx_level = true;
    let mut events = Vec::new();
    let mut now = 0i64;
    let mut seq = 0i64;
    let mut queued = false;

    while let Ok(Some(line)) = lines.next_line().await {
        let msg: Value = serde_json::from_str(&line).unwrap();
        let reference = msg["seq"].as_i64().unwrap();
        let mut replies = Vec::new();
        match msg["type"].as_str().unwrap() {
            "HELLO" => {
                replies.push(ready(0, reference, msg["quantum_ns"].as_i64().unwrap()));
                replies.push(json!({"v": 2, "type": "SYNC", "t": now, "boundary": now,
                                    "events": 0}));
            }
            "SAMPLE" => replies.push(json!({
                "v": 2, "type": "SAMPLE_RESULT", "ref": reference, "t": now,
                "id": msg["id"], "value": if tx_level { "high" } else { "low" }
            })),
            "DRIVE" => {
                assert_eq!(msg["id"], RX, "only the RX pad is driven");
                let t = msg["t"].as_i64().unwrap_or(now);
                assert!(msg.get("t").is_none() || t > now, "timed DRIVE in the past");
                if let Some(value) = msg["value"].as_i64() {
                    rx_pad.push(t, value != 0);
                }
                replies.push(json!({"v": 2, "type": "ACK", "ref": reference, "t": now}));
            }
            "CONTINUE" => {
                let until = msg["until"].as_i64().unwrap();
                if !queued && until > 40_000 {
                    for frame in &to_send {
                        controller.send(*frame);
                    }
                    queued = true;
                }
                let mut edges = Vec::new();
                controller.advance(&rx_pad, until, &mut edges, &mut events);
                for edge in &edges {
                    tx_level = edge.level;
                    replies.push(json!({
                        "v": 2, "type": "OBSERVE", "t": edge.t, "id": TX, "net": "PB0",
                        "pad": "PB0", "value": if edge.level { "high" } else { "low" }
                    }));
                }
                now = until;
                replies.push(json!({"v": 2, "type": "SYNC", "t": now, "boundary": now,
                                    "events": edges.len()}));
            }
            other => panic!("unexpected {other}"),
        }
        for mut reply in replies {
            reply["seq"] = json!(seq);
            seq += 1;
            write
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        }
    }
    events
}

fn socket_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("qsi-can-{name}-{}.sock", std::process::id()))
}

fn frames(texts: &[&str]) -> Vec<CanFrame> {
    texts.iter().map(|t| CanFrame::parse(t).unwrap()).collect()
}

// Verifies: SRS061
// Verifies: STD061
#[tokio::test]
async fn frames_cross_both_ways_between_the_host_port_and_the_pads() {
    let timing = Timing::new(500_000, 750).unwrap();
    let quantum = timing.bit_ns / 8;
    let path = socket_path("duplex");
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let from_controller = frames(&["100#C0FFEE", "1ABCDEF0#0102030405060708"]);
    let from_host = frames(&["123#DEADBEEF", "7FF#", "200#R3"]);
    let server = tokio::spawn(machine(
        listener,
        Node::new(NodeConfig::new(timing), 0),
        from_controller.clone(),
    ));

    let mut client = Client::connect(&path).await.unwrap();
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
    let events = server.await.unwrap();
    let _ = std::fs::remove_file(&path);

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
    let path = socket_path("refuse");
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let server = tokio::spawn(machine(
        listener,
        Node::new(NodeConfig::new(timing), 0),
        Vec::new(),
    ));
    let mut client = Client::connect(&path).await.unwrap();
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
    drop(client);
    server.await.unwrap();
    let _ = std::fs::remove_file(&path);
}
