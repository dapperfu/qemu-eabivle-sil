// e200 fork only. Not an upstream QEMU file.

//! The client against a simulated bridge on a local TCP port.
//!
//! `Bridge` below is a test peer, not a model of the board: it plays the
//! parts of `hw/misc/e200_sil.c` (QEMU commit 76697269af) that decide
//! what the client must do in virtual time.
//!
//! - Requests with a future `t` wait in a deferred queue, ordered by `t`
//!   then seq, and are ACKed `scheduled`; a timed SAMPLE gets no ACK and
//!   its SAMPLE_RESULT comes at `t` (`sil_op_timed()`, lines 769-806;
//!   `sil_defer()`, 486-514). A `t` equal to now is now, one before now is
//!   ERROR `late` (`sil_when()`, 520-546).
//! - In lockstep, CONTINUE runs to `until`, applying what is due, then
//!   sends the EDGE_BATCH (batch mode) and the SYNC (`sil_op_continue()`,
//!   `sil_send_sync()`, 885-907).
//! - In batch mode a board change makes its OBSERVE (taking a seq) and
//!   holds it, while ACKs go out at once (`sil_emit()`, 357-365), which
//!   leaves seq holes for the batch to fill.
//! - In free mode the virtual clock moves on its own; here it moves only
//!   when a timed SAMPLE asks for a time, by running to that time.

use qsi_client::{Action, Address, Client, Drive, Event, FaultKind, Hello, Listener, Schedule};
use qsi_signal::{plan_fault, plan_pulse, PulseTrain};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const T0: i64 = 7_000_000;
const QUANTUM: i64 = 1_000_000;

struct Deferred {
    t: i64,
    seq: i64,
    req: Value,
}

struct Bridge {
    out_seq: i64,
    now: i64,
    lockstep: bool,
    batch: bool,
    quantum: i64,
    max_deferred: usize,
    sync_seq: i64,
    deferred: Vec<Deferred>,
    batched: Vec<Value>,
}

impl Bridge {
    fn new(max_deferred: usize) -> Self {
        Self {
            out_seq: 0,
            now: T0,
            lockstep: false,
            batch: false,
            quantum: QUANTUM,
            max_deferred,
            sync_seq: -1,
            deferred: Vec::new(),
            batched: Vec::new(),
        }
    }

    fn msg(&mut self, kind: &str) -> serde_json::Map<String, Value> {
        let mut m = serde_json::Map::new();
        m.insert("v".into(), json!(2));
        m.insert("type".into(), json!(kind));
        m.insert("seq".into(), json!(self.out_seq));
        m.insert("t".into(), json!(self.now));
        self.out_seq += 1;
        m
    }

    fn reply(&mut self, kind: &str, seq: i64) -> serde_json::Map<String, Value> {
        let mut m = self.msg(kind);
        m.insert("ref".into(), json!(seq));
        m
    }

    fn error(&mut self, seq: i64, code: &str, out: &mut Vec<Value>) {
        let mut m = self.reply("ERROR", seq);
        m.insert("code".into(), json!(code));
        m.insert("message".into(), json!(code));
        m.insert("rejected".into(), json!(1));
        out.push(Value::Object(m));
    }

    fn emit(&mut self, m: serde_json::Map<String, Value>, out: &mut Vec<Value>) {
        if self.batch {
            self.batched.push(Value::Object(m));
        } else {
            out.push(Value::Object(m));
        }
    }

    /// The board change a request makes, as the OBSERVE of net PA3.
    fn apply(&mut self, req: &Value, out: &mut Vec<Value>) {
        let value = match req["type"].as_str().unwrap() {
            "DRIVE" => match (req["mode"].as_str(), req["value"].as_i64()) {
                (Some("release"), _) => "float",
                (_, Some(1)) => "high",
                _ => "low",
            },
            "FAULT" => match req["fault"].as_str().unwrap() {
                "none" => "float",
                "stuck_high" | "short_supply" => "high",
                _ => "low",
            },
            "WAVE" => "high",
            other => panic!("apply {other}"),
        };
        let mut m = self.msg("OBSERVE");
        m.insert("id".into(), json!("net:PA3"));
        m.insert("net".into(), json!("PA3"));
        m.insert("pad".into(), json!("PA3"));
        m.insert("conns".into(), json!(["J1-2"]));
        m.insert("value".into(), json!(value));
        m.insert("cause".into(), json!("harness"));
        if req["type"] == "FAULT" && req["fault"] != "none" {
            m.insert("fault".into(), req["fault"].clone());
        }
        self.emit(m, out);
        if req["type"] == "FAULT" && req["fault"] == "short_gnd" {
            // A change can make a DIAG too; it is batched like an OBSERVE.
            let mut d = self.msg("DIAG");
            d.insert("code".into(), json!("contention"));
            d.insert("message".into(), json!("drivers disagree"));
            d.insert("ref".into(), req["seq"].clone());
            self.emit(d, out);
        }
    }

    fn sample_result(&mut self, seq: i64, out: &mut Vec<Value>) {
        let mut m = self.reply("SAMPLE_RESULT", seq);
        m.insert("id".into(), json!("J1-2"));
        m.insert("net".into(), json!("PA3"));
        m.insert("value".into(), json!("low"));
        m.insert("adc".into(), json!([]));
        out.push(Value::Object(m));
    }

    /// Apply what is due up to `until`, in order of t then seq.
    fn run_to(&mut self, until: i64, out: &mut Vec<Value>) {
        self.deferred.sort_by_key(|d| (d.t, d.seq));
        while self.deferred.first().is_some_and(|d| d.t <= until) {
            let d = self.deferred.remove(0);
            self.now = d.t;
            if d.req["type"] == "SAMPLE" {
                self.sample_result(d.seq, out);
            } else {
                self.apply(&d.req, out);
            }
        }
        self.now = until;
    }

    fn sync(&mut self, out: &mut Vec<Value>) {
        if self.batch && !self.batched.is_empty() {
            let edges: Vec<Value> = std::mem::take(&mut self.batched);
            let mut m = self.msg("EDGE_BATCH");
            m.insert("edges".into(), Value::Array(edges));
            out.push(Value::Object(m));
        }
        let mut m = self.msg("SYNC");
        self.sync_seq = self.out_seq - 1;
        m.insert("boundary".into(), json!(0));
        m.insert("events".into(), json!(0));
        out.push(Value::Object(m));
    }

    fn ready(&mut self, seq: i64, out: &mut Vec<Value>) {
        let mut m = self.reply("READY", seq);
        let fields = json!({
            "session": "fake", "soc": "MPC5744P", "machine": "devkit-mpc5744p",
            "board": "DEVKIT-MPC5744P", "rev": "E1", "source": "test peer",
            "map_hash": "0000000000000000", "codec": "json-lines",
            "mode": if self.lockstep { "lockstep" } else { "free" },
            "quantum_ns": self.quantum, "strict": false,
            "observe": if self.batch { "batch" } else { "events" },
            "on_disconnect": "release",
            "timebase": {"unit": "ns", "clock": "virtual", "icount": true, "ns_per_insn": 16},
            "io_mv": 3300, "max_line": 65536, "max_deferred": self.max_deferred,
            "features": ["drive", "sample", "fault", "lockstep", "free", "edge_batch", "wave"],
            "unsupported": [],
            "conns": [{"id": "J1-2", "role": "signal", "net": "PA3"}],
            "nets": ["PA3", "PB3"],
            "parts": [],
            "pads": [{"pad": "PA3", "net": "PA3"}, {"pad": "PB3", "net": "PB3"}]
        });
        for (k, v) in fields.as_object().unwrap() {
            m.insert(k.clone(), v.clone());
        }
        out.push(Value::Object(m));
    }

    fn handle(&mut self, line: &str) -> Vec<Value> {
        let req: Value = serde_json::from_str(line).unwrap();
        let seq = req["seq"].as_i64().unwrap();
        let mut out = Vec::new();
        match req["type"].as_str().unwrap() {
            "HELLO" => {
                self.lockstep = req["mode"] == "lockstep";
                self.batch = req["observe"] == "batch";
                if let Some(q) = req["quantum_ns"].as_i64() {
                    self.quantum = q;
                }
                self.ready(seq, &mut out);
                if self.lockstep {
                    self.sync(&mut out);
                }
            }
            "CONTINUE" => {
                assert_eq!(req["ref"].as_i64(), Some(self.sync_seq), "CONTINUE ref");
                let until = req["until"].as_i64().unwrap_or(self.now + self.quantum);
                self.run_to(until, &mut out);
                self.sync(&mut out);
            }
            kind @ ("DRIVE" | "FAULT" | "WAVE" | "SAMPLE") => {
                let t = req["t"].as_i64();
                match t {
                    Some(t) if t < self.now => self.error(seq, "late", &mut out),
                    Some(t) if t > self.now => {
                        if kind == "SAMPLE" && !self.lockstep {
                            // Free mode: the machine runs on to that time.
                            self.deferred.push(Deferred {
                                t,
                                seq,
                                req: req.clone(),
                            });
                            self.run_to(t, &mut out);
                        } else if kind == "WAVE" {
                            self.deferred.push(Deferred {
                                t,
                                seq,
                                req: req.clone(),
                            });
                            let mut m = self.reply("ACK", seq);
                            m.insert("scheduled".into(), json!(true));
                            out.push(Value::Object(m));
                        } else if self.deferred.len() >= self.max_deferred {
                            self.error(seq, "queue_full", &mut out);
                        } else {
                            self.deferred.push(Deferred {
                                t,
                                seq,
                                req: req.clone(),
                            });
                            if kind != "SAMPLE" {
                                let mut m = self.reply("ACK", seq);
                                m.insert("scheduled".into(), json!(true));
                                out.push(Value::Object(m));
                            }
                        }
                    }
                    _ => {
                        if kind == "SAMPLE" {
                            self.sample_result(seq, &mut out);
                        } else {
                            self.apply(&req, &mut out);
                            out.push(Value::Object(self.reply("ACK", seq)));
                        }
                    }
                }
                if !self.lockstep {
                    // Free mode: a little virtual time passes per request.
                    self.now += 1_000;
                }
            }
            other => self.error(seq, &format!("unknown_type {other}"), &mut out),
        }
        out
    }
}

/// Serve one connection with `Bridge`; returns the address and the
/// lines the client sent.
async fn spawn_bridge(max_deferred: usize) -> (Address, Arc<Mutex<Vec<String>>>) {
    let listener = Listener::bind(&"tcp:127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let address = listener.address().unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let seen = log.clone();
    tokio::spawn(async move {
        let (read, mut write) = listener.accept().await.unwrap();
        let mut lines = BufReader::new(read).lines();
        let mut bridge = Bridge::new(max_deferred);
        while let Ok(Some(line)) = lines.next_line().await {
            seen.lock().unwrap().push(line.clone());
            for msg in bridge.handle(&line) {
                let mut text = serde_json::to_string(&msg).unwrap();
                text.push('\n');
                if write.write_all(text.as_bytes()).await.is_err() {
                    return;
                }
            }
        }
    });
    (address, log)
}

/// Serve one connection by answering each line with canned bytes.
async fn spawn_scripted(replies: Vec<Vec<u8>>) -> Address {
    let listener = Listener::bind(&"tcp:127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let address = listener.address().unwrap();
    tokio::spawn(async move {
        let (read, mut write) = listener.accept().await.unwrap();
        let mut lines = BufReader::new(read).lines();
        for reply in replies {
            if lines.next_line().await.ok().flatten().is_none() {
                return;
            }
            if write.write_all(&reply).await.is_err() {
                return;
            }
        }
        // Close after the script.
    });
    address
}

async fn connect(address: &Address) -> Client {
    Client::connect_timeout(address, Duration::from_secs(5), Duration::from_secs(10))
        .await
        .unwrap()
}

fn requests(log: &Arc<Mutex<Vec<String>>>) -> Vec<Value> {
    log.lock()
        .unwrap()
        .iter()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// A lockstep batch session: an immediate drive at the boundary, a pulse
/// train and a fault with a duration, all relative to the first SYNC.
async fn lockstep_session(address: &Address) -> (Vec<Event>, i64) {
    let mut client = connect(address).await;
    client
        .hello(Hello {
            observe: Some("batch".into()),
            ..Hello::lockstep(QUANTUM)
        })
        .await
        .unwrap();
    let id = client.resolve_drivable("J1-2").unwrap().id;
    let probe = id.clone();

    let mut now = Schedule::new();
    now.push(0, id.clone(), Action::Drive(Drive::Strong(0)))
        .unwrap();
    let train = PulseTrain {
        delay_ns: 100_000,
        width_ns: 50_000,
        period_ns: Some(300_000),
        count: 3,
    };
    let pulse = plan_pulse(&id, &train, client.max_deferred()).unwrap();
    let fault = plan_fault(&id, FaultKind::ShortGnd, None, 2_000_000, Some(500_000)).unwrap();

    let a = client.submit(&now).await.unwrap();
    let b = client.submit(&pulse).await.unwrap();
    let c = client.submit(&fault).await.unwrap();
    assert_eq!((a.base_ns, b.base_ns, c.base_ns), (T0, T0, T0));
    assert_eq!(b.end_ns, T0 + 100_000 + 2 * 300_000 + 50_000);
    assert_eq!(c.end_ns, T0 + 2_500_000);
    assert_eq!(b.acks.len(), 6);
    assert!(b.acks.iter().all(|f| f.bool("scheduled") == Some(true)));

    client.wait_until(c.end_ns, &probe).await.unwrap();
    assert_eq!(client.sync_t(), Some(T0 + 2_500_000));
    (client.drain_pending(), c.end_ns)
}

#[tokio::test]
async fn lockstep_schedules_carry_virtual_time_and_batches_expand() {
    let (address, log) = spawn_bridge(4096).await;
    let (events, end) = lockstep_session(&address).await;

    // What the bridge received: every stimulus has t = SYNC + offset.
    let reqs = requests(&log);
    let timed: Vec<(&str, Option<i64>, Option<&str>)> = reqs
        .iter()
        .filter(|r| r["type"] == "DRIVE" || r["type"] == "FAULT")
        .map(|r| {
            (
                r["type"].as_str().unwrap(),
                r["t"].as_i64(),
                r["fault"].as_str(),
            )
        })
        .collect();
    assert_eq!(
        timed,
        vec![
            ("DRIVE", Some(T0), None),
            ("DRIVE", Some(T0 + 100_000), None),
            ("DRIVE", Some(T0 + 150_000), None),
            ("DRIVE", Some(T0 + 400_000), None),
            ("DRIVE", Some(T0 + 450_000), None),
            ("DRIVE", Some(T0 + 700_000), None),
            ("DRIVE", Some(T0 + 750_000), None),
            ("FAULT", Some(T0 + 2_000_000), Some("short_gnd")),
            ("FAULT", Some(T0 + 2_500_000), Some("none")),
        ]
    );
    // CONTINUE quantum by quantum up to the end, never past it.
    let untils: Vec<i64> = reqs
        .iter()
        .filter(|r| r["type"] == "CONTINUE")
        .map(|r| r["until"].as_i64().unwrap())
        .collect();
    assert_eq!(untils, vec![T0 + 1_000_000, T0 + 2_000_000, end]);
    // No host-time request: nothing but HELLO, stimuli and CONTINUE.
    assert!(reqs
        .iter()
        .all(|r| ["HELLO", "DRIVE", "FAULT", "CONTINUE"].contains(&r["type"].as_str().unwrap())));

    // What the client reports: every batched edge, in order, with its own
    // time, seq and channel.
    let observed: Vec<(i64, &str, &str)> = events
        .iter()
        .filter_map(|e| match e {
            Event::Observe(o) => Some((o.t, o.pin_name(), o.value.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        observed,
        vec![
            (T0, "PA3", "low"),
            (T0 + 100_000, "PA3", "high"),
            (T0 + 150_000, "PA3", "low"),
            (T0 + 400_000, "PA3", "high"),
            (T0 + 450_000, "PA3", "low"),
            (T0 + 700_000, "PA3", "high"),
            (T0 + 750_000, "PA3", "low"),
            (T0 + 2_000_000, "PA3", "low"),
            (T0 + 2_500_000, "PA3", "float"),
        ]
    );
    let diags: Vec<i64> = events
        .iter()
        .filter_map(|e| match e {
            Event::Diag { t, code, .. } if code == "contention" => Some(*t),
            _ => None,
        })
        .collect();
    assert_eq!(diags, vec![T0 + 2_000_000]);
    let seqs: Vec<i64> = events
        .iter()
        .filter_map(|e| match e {
            Event::Observe(o) => Some(o.seq),
            Event::Diag { seq, .. } => Some(*seq),
            _ => None,
        })
        .collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");
}

#[tokio::test]
async fn same_schedule_same_request_stream() {
    let (p1, log1) = spawn_bridge(4096).await;
    let (p2, log2) = spawn_bridge(4096).await;
    let (e1, _) = lockstep_session(&p1).await;
    let (e2, _) = lockstep_session(&p2).await;
    let first = log1.lock().unwrap().clone();
    let second = log2.lock().unwrap().clone();
    assert!(first.len() > 10);
    assert_eq!(first, second, "identical schedules send identical bytes");
    let trace = |events: &[Event]| -> Vec<(i64, i64, String)> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Observe(o) => Some((o.seq, o.t, o.value.clone())),
                _ => None,
            })
            .collect()
    };
    assert_eq!(trace(&e1), trace(&e2));
}

#[tokio::test]
async fn compact_wave_when_the_queue_is_small() {
    let (address, log) = spawn_bridge(4).await;
    let mut client = connect(&address).await;
    client.hello(Hello::lockstep(QUANTUM)).await.unwrap();
    let id = client.resolve_drivable("J1-2").unwrap().id;
    let train = PulseTrain {
        delay_ns: 250_000,
        width_ns: 10_000,
        period_ns: Some(20_000),
        count: 3,
    };
    let plan = plan_pulse(&id, &train, client.max_deferred()).unwrap();
    let sub = client.submit(&plan).await.unwrap();
    assert_eq!(sub.end_ns, T0 + 250_000 + 60_000);
    let reqs = requests(&log);
    let wave = reqs.iter().find(|r| r["type"] == "WAVE").unwrap();
    assert_eq!(wave["t"].as_i64(), Some(T0 + 250_000));
    assert_eq!(
        (
            wave["shape"].as_str(),
            wave["period_ns"].as_i64(),
            wave["high_ns"].as_i64(),
            wave["count"].as_i64(),
            wave["release"].as_bool()
        ),
        (
            Some("square"),
            Some(20_000),
            Some(10_000),
            Some(3),
            Some(false)
        )
    );

    // Expanded drives that would not fit are refused before sending.
    let mut big = Schedule::new();
    for i in 1..=5 {
        big.push(i, id.clone(), Action::Drive(Drive::Strong(1)))
            .unwrap();
    }
    let before = log.lock().unwrap().len();
    match client.submit(&big).await {
        Err(qsi_client::Error::QueueCapacity { needed: 5, max: 4 }) => {}
        other => panic!("expected QueueCapacity, got {other:?}"),
    }
    assert_eq!(log.lock().unwrap().len(), before);
}

#[tokio::test]
async fn free_mode_bases_offsets_on_the_ack_time() {
    let (address, log) = spawn_bridge(4096).await;
    let mut client = connect(&address).await;
    client.hello(Hello::default()).await.unwrap();
    let id = client.resolve_drivable("J1-2").unwrap().id;
    let plan = plan_pulse(&id, &PulseTrain::single(0, 40_000), 4096).unwrap();
    let sub = client.submit(&plan).await.unwrap();
    // The first edge went as "now"; its ACK's t is the base.
    assert_eq!(sub.acks[0].t, Some(sub.base_ns));
    client.wait_until(sub.end_ns, &id).await.unwrap();

    let reqs = requests(&log);
    let drives: Vec<Option<i64>> = reqs
        .iter()
        .filter(|r| r["type"] == "DRIVE")
        .map(|r| r["t"].as_i64())
        .collect();
    assert_eq!(drives, vec![None, Some(sub.base_ns + 40_000)]);
    let probe = reqs.iter().find(|r| r["type"] == "SAMPLE").unwrap();
    assert_eq!(probe["t"].as_i64(), Some(sub.end_ns));
    let falls: Vec<i64> = client
        .drain_pending()
        .iter()
        .filter_map(|e| match e {
            Event::Observe(o) if o.value == "low" && o.seq > 0 => Some(o.t),
            _ => None,
        })
        .collect();
    assert!(falls.contains(&(sub.base_ns + 40_000)), "{falls:?}");

    // A delay makes the base the time of an immediate SAMPLE.
    let plan = plan_fault(&id, FaultKind::StuckHigh, None, 30_000, Some(10_000)).unwrap();
    let sub = client.submit(&plan).await.unwrap();
    let reqs = requests(&log);
    let faults: Vec<Option<i64>> = reqs
        .iter()
        .filter(|r| r["type"] == "FAULT")
        .map(|r| r["t"].as_i64())
        .collect();
    assert_eq!(
        faults,
        vec![Some(sub.base_ns + 30_000), Some(sub.base_ns + 40_000)]
    );
}

fn ready_line(seq: i64) -> Vec<u8> {
    let mut b = Bridge::new(4096);
    let mut out = Vec::new();
    b.out_seq = seq;
    b.ready(0, &mut out);
    let mut text = serde_json::to_vec(&out[0]).unwrap();
    text.push(b'\n');
    text
}

async fn hello_then(reply: &[u8]) -> qsi_client::Error {
    let address = spawn_scripted(vec![ready_line(0), reply.to_vec()]).await;
    let mut client = connect(&address).await;
    client.hello(Hello::default()).await.unwrap();
    client.sample("J1-2").await.unwrap_err()
}

#[tokio::test]
async fn malformed_traffic_is_reported() {
    use qsi_protocol::ProtocolError as P;

    let err = hello_then(b"{\"v\":2,\"type\":\"ACK\"\n").await;
    assert!(
        matches!(err, qsi_client::Error::Protocol(P::BadJson(_))),
        "{err}"
    );

    let err = hello_then(b"{\"v\":2,\"type\":\"\xff\",\"seq\":1}\n").await;
    assert!(
        matches!(err, qsi_client::Error::Protocol(P::BadUtf8 { .. })),
        "{err}"
    );

    let mut big = b"{\"v\":2,\"type\":\"OBSERVE\",\"seq\":1,\"id\":\"".to_vec();
    big.extend(vec![b'x'; 70_000]);
    big.extend_from_slice(b"\"}\n");
    let err = hello_then(&big).await;
    assert!(
        matches!(err, qsi_client::Error::Protocol(P::LineTooLong { .. })),
        "{err}"
    );

    let err = hello_then(b"{\"v\":2,\"type\":\"SAMPLE_RESULT\",\"seq\":1,\"ref\":9}\n").await;
    assert!(
        matches!(
            err,
            qsi_client::Error::Protocol(P::UnknownRef { request: 9 })
        ),
        "{err}"
    );

    let err = hello_then(b"{\"v\":2,\"type\":\"ACK\",\"seq\":1,\"ref\":\"1\"}\n").await;
    assert!(
        matches!(err, qsi_client::Error::Protocol(P::BadRef)),
        "{err}"
    );

    let err = hello_then(b"{\"v\":2,\"type\":\"SYNC\",\"seq\":3,\"t\":1}\n").await;
    assert!(
        matches!(
            err,
            qsi_client::Error::Protocol(P::SequenceGap {
                expected: 1,
                got: 3
            })
        ),
        "{err}"
    );

    let err = hello_then(b"{\"v\":3,\"type\":\"ACK\",\"seq\":1,\"ref\":1}\n").await;
    assert!(
        matches!(
            err,
            qsi_client::Error::Protocol(P::VersionMismatch { got: 3 })
        ),
        "{err}"
    );

    let err = hello_then(b"{\"v\":2,\"type\":\"SAMPLE_RE").await;
    assert!(
        matches!(err, qsi_client::Error::Protocol(P::Truncated { len: 24 })),
        "{err}"
    );

    let err = hello_then(
        b"{\"v\":2,\"type\":\"ERROR\",\"seq\":1,\"t\":3,\"ref\":null,\"code\":\"bad_json\",\"message\":\"no\",\"rejected\":1}\n",
    )
    .await;
    let refusal = err.refusal().expect("a refusal");
    assert_eq!(refusal.code, qsi_client::ErrorCode::BadJson);
    assert_eq!(refusal.rejected, Some(1));

    // An unknown message type is surfaced, not an error.
    let address = spawn_scripted(vec![
        ready_line(0),
        b"{\"v\":2,\"type\":\"BUS_RESULT\",\"seq\":1,\"t\":4}\n{\"v\":2,\"type\":\"SAMPLE_RESULT\",\"seq\":2,\"t\":5,\"ref\":1,\"id\":\"J1-2\",\"value\":\"low\"}\n".to_vec(),
    ])
    .await;
    let mut client = connect(&address).await;
    client.hello(Hello::default()).await.unwrap();
    assert_eq!(client.sample("J1-2").await.unwrap().value, "low");
    match client.drain_pending().as_slice() {
        [Event::Other(f)] => assert_eq!(f.kind, "BUS_RESULT"),
        other => panic!("{other:?}"),
    }
}

/// The expected netlist hash goes out in every HELLO that does not name
/// its own, so a strict machine accepts the session.
// Verifies: SRS027
#[tokio::test]
async fn expected_map_hash_goes_out_in_hello() {
    let (address, log) = spawn_bridge(4096).await;
    let mut client = connect(&address).await;
    client.set_map_hash(Some("5ba9b98e6deaec93".into()));
    assert_eq!(client.map_hash(), Some("5ba9b98e6deaec93"));
    client.hello(Hello::default()).await.unwrap();
    let hello = &requests(&log)[0];
    assert_eq!(hello["type"], "HELLO");
    assert_eq!(hello["map_hash"], "5ba9b98e6deaec93");

    let (address, log) = spawn_bridge(4096).await;
    let mut client = connect(&address).await;
    client.set_map_hash(Some("5ba9b98e6deaec93".into()));
    client
        .hello(Hello {
            map_hash: Some("0123456789abcdef".into()),
            ..Hello::default()
        })
        .await
        .unwrap();
    assert_eq!(requests(&log)[0]["map_hash"], "0123456789abcdef");

    let (address, log) = spawn_bridge(4096).await;
    let mut client = connect(&address).await;
    client.hello(Hello::default()).await.unwrap();
    assert!(requests(&log)[0].get("map_hash").is_none());
}

/// A free-running machine sends on its own. More than the sockets hold must
/// get through, or QEMU would block and the guest with it.
#[tokio::test]
async fn receive_empties_a_connection_nobody_asked_on() {
    const COUNT: usize = 100_000;
    let listener = Listener::bind(&"tcp:127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let address = listener.address().unwrap();
    let server = tokio::spawn(async move {
        let (read, mut write) = listener.accept().await.unwrap();
        for seq in 0..COUNT {
            let event = json!({"v": 2, "type": "OBSERVE", "seq": seq, "t": seq,
                               "id": "PA10", "net": "PA10", "value": "high"});
            write
                .write_all(format!("{event}\n").as_bytes())
                .await
                .unwrap();
        }
        (read, write)
    });
    let mut client = Client::connect(&address).await.unwrap();
    let mut got = 0;
    tokio::time::timeout(Duration::from_secs(30), async {
        while got < COUNT {
            client.receive().await.unwrap();
            got += client.drain_pending().len();
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{got} of {COUNT} events"));
    server.await.unwrap();
}
