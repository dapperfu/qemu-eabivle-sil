// SPDX-License-Identifier: GPL-2.0-or-later

//! The client against a stand-in for e200-sim on a Unix socket.

use qsi_client::{
    Action, Client, DigitalState, Drive, Error, ErrorCode, FaultKind, Hello, Microvolts, Observe,
    Schedule, Wave, WaveShape,
};
use qsi_fake_sim::{Config, Drives, FakeSim, Idle, Levels, Model, Pad};
use qsi_signal::{plan_fault, plan_pulse, PulseTrain};
use serde_json::{json, Value};
use std::time::Duration;

const QUANTUM: i64 = 1_000_000;

fn board() -> Config {
    let mut config = Config::new(vec![
        Pad::new("PA3", Idle::Float).name("J1-2").name("MCU-92"),
        Pad::new("PA4", Idle::Low).name("J1-4"),
        Pad::new("PC11", Idle::High).led("LED_RED"),
        Pad::new("PF12", Idle::Low).name("SW1"),
        Pad::new("PE12", Idle::Analog(1_650_000)).name("RV1"),
    ]);
    config.open = vec![("J2-1".into(), "not supported: jumper J178".into())];
    config
}

async fn connect(sim: &FakeSim) -> Client {
    Client::connect_timeout(
        &sim.address().parse().unwrap(),
        Duration::from_secs(5),
        Duration::from_secs(10),
    )
    .await
    .unwrap()
}

async fn session(sim: &FakeSim, hello: Hello) -> Client {
    let mut client = connect(sim).await;
    client.hello(hello).await.unwrap();
    client
}

fn levels(events: &[Observe]) -> Vec<(i64, &str, &str)> {
    events
        .iter()
        .map(|o| (o.t, o.id.as_str(), o.value.as_str()))
        .collect()
}

/// An immediate drive, a pulse train and a fault with a duration.
async fn lockstep_session(sim: &FakeSim) -> (Vec<Observe>, i64) {
    let mut client = session(sim, Hello::lockstep(QUANTUM)).await;
    let id = client.resolve_drivable("J1-2").unwrap().id;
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
    let fault = plan_fault(&id, FaultKind::StuckHigh, None, 2_000_000, Some(500_000)).unwrap();
    let a = client.submit(&now).await.unwrap();
    let b = client.submit(&pulse).await.unwrap();
    let c = client.submit(&fault).await.unwrap();
    assert_eq!((a.base_ns, b.base_ns, c.base_ns), (0, 0, 0));
    assert_eq!(b.end_ns, 750_000);
    assert_eq!(b.acks.len(), 6);
    assert!(b.acks.iter().all(|a| a.scheduled));
    assert!(!a.acks[0].scheduled);
    client.wait_until(c.end_ns).await.unwrap();
    assert_eq!(client.now(), 2_500_000);
    (client.drain_pending(), c.end_ns)
}

// Verifies: SRS114
// Verifies: STD114
// Verifies: SRS129
// Verifies: STD129
#[tokio::test]
async fn schedules_carry_virtual_time_and_edges_come_back() {
    let sim = FakeSim::spawn(board());
    let (events, _) = lockstep_session(&sim).await;
    let at: Vec<Value> = sim
        .params("DRIVE")
        .iter()
        .map(|p| p["at"].clone())
        .collect();
    assert_eq!(
        at,
        vec![
            Value::Null,
            json!("100000000"),
            json!("150000000"),
            json!("400000000"),
            json!("450000000"),
            json!("700000000"),
            json!("750000000"),
        ]
    );
    let until: Vec<Value> = sim
        .params("RUN_UNTIL")
        .iter()
        .map(|p| p["until"].clone())
        .collect();
    assert_eq!(until, ["1000000000", "2000000000", "2500000000"]);
    let id = "net:PA3";
    assert_eq!(
        levels(&events),
        vec![
            (0, id, "low"),
            (100_000, id, "high"),
            (150_000, id, "low"),
            (400_000, id, "high"),
            (450_000, id, "low"),
            (700_000, id, "high"),
            (750_000, id, "low"),
            (2_000_000, id, "high"),
            (2_500_000, id, "low"),
        ]
    );
    assert_eq!(events[7].fault.as_deref(), Some("stuck_high"));
    assert_eq!(events[8].fault, None);
    assert!(events.iter().all(|e| e.pin_name() == "PA3"));
    assert!(events.windows(2).all(|w| w[0].seq < w[1].seq));
}

// Verifies: SRS124
// Verifies: STD124
#[tokio::test]
async fn the_same_schedule_gives_the_same_requests_and_edges() {
    let (one, two) = (FakeSim::spawn(board()), FakeSim::spawn(board()));
    let (first, _) = lockstep_session(&one).await;
    let (second, _) = lockstep_session(&two).await;
    assert!(one.lines().len() > 10);
    assert_eq!(one.lines(), two.lines());
    assert_eq!(first, second);
}

// Verifies: SRS113
// Verifies: STD113
#[tokio::test]
async fn a_wave_is_sent_as_points_within_the_limit() {
    let mut config = board();
    config.max_points = 4;
    config.queued_events = 100;
    let sim = FakeSim::spawn(config);
    let mut client = session(&sim, Hello::lockstep(QUANTUM)).await;
    let wave = |count| Wave {
        shape: WaveShape::Square {
            period_ns: 20_000,
            high_ns: 5_000,
            count,
        },
        release: true,
    };
    client.wave("PA3", &wave(3), Some(10_000)).await.unwrap();
    let sizes: Vec<usize> = sim
        .params("WAVE")
        .iter()
        .map(|p| p["tracks"][0]["points"].as_array().unwrap().len())
        .collect();
    assert_eq!(sizes, [4, 3]);
    client.wait_until(100_000).await.unwrap();
    let events = client.drain_pending();
    let times: Vec<i64> = events.iter().map(|e| e.t).collect();
    assert_eq!(
        times,
        [10_000, 15_000, 30_000, 35_000, 50_000, 55_000, 70_000]
    );
    assert_eq!(events[6].value, "float");

    // Every point has a time, also one that is due now.
    client.wave("PA3", &wave(1), None).await.unwrap();
    let last = sim.params("WAVE").pop().unwrap();
    assert_eq!(last["tracks"][0]["points"][0]["at"], "100000000");

    let before = sim.lines().len();
    let err = client.wave("PA3", &wave(200), None).await.unwrap_err();
    assert!(
        matches!(err, Error::QueueCapacity { needed, max: 100 } if needed > 100),
        "{err}"
    );
    let ramp = Wave {
        shape: WaveShape::Ramp {
            from_uv: 0,
            to_uv: 5_000_000,
            duration_ns: 100,
            step_ns: 50,
        },
        release: false,
    };
    let err = client.wave("PA3", &ramp, None).await.unwrap_err();
    assert!(err.to_string().contains("I/O supply"), "{err}");
    assert_eq!(sim.lines().len(), before, "refused before sending");
}

// Verifies: SRS134
// Verifies: STD134
#[tokio::test]
async fn another_board_or_configuration_is_refused() {
    let sim = FakeSim::spawn(board());
    let mut client = session(&sim, Hello::default()).await;
    let hash = client.ready().unwrap().map_hash.clone();
    client.set_map_hash(Some(hash.to_uppercase()));
    client.hello(Hello::default()).await.unwrap();
    client.set_map_hash(Some("0123456789abcdef".into()));
    let err = client.hello(Hello::default()).await.unwrap_err();
    assert_eq!(err.refusal().unwrap().code, ErrorCode::MapMismatch);
    let own = Hello {
        map_hash: Some(hash),
        rev: Some("Z9".into()),
        ..Hello::default()
    };
    let err = client.hello(own).await.unwrap_err();
    assert_eq!(err.refusal().unwrap().code, ErrorCode::BoardMismatch);
    drop(client);

    let v2 = b"{\"v\":1,\"id\":\"0\",\"ok\":false,\"error\":{\"code\":\"unsupported_version\",\"message\":\"m\"}}\n";
    let sim = FakeSim::scripted(vec![v2.to_vec()]);
    let mut client = connect(&sim).await;
    let err = client.hello(Hello::default()).await.unwrap_err();
    assert_eq!(err.refusal().unwrap().code, ErrorCode::UnsupportedVersion);
}

// Verifies: SRS120
// Verifies: STD120
#[tokio::test]
async fn a_session_lets_go_unless_it_holds() {
    let sim = FakeSim::spawn(board());
    {
        let mut client = session(&sim, Hello::default()).await;
        client
            .set_digital("PA4", DigitalState::High, None)
            .await
            .unwrap();
        // Still to come when the session ends.
        client
            .set_digital("PA3", DigitalState::High, Some(5_000))
            .await
            .unwrap();
        client
            .fault("PF12", FaultKind::StuckHigh, None, None)
            .await
            .unwrap();
        assert_eq!(client.sample("PF12").await.unwrap().value, "high");
    }
    let mut client = session(&sim, Hello::default()).await;
    client.wait_until(10_000).await.unwrap();
    assert_eq!(client.sample("PA4").await.unwrap().value, "low");
    assert_eq!(client.sample("PA3").await.unwrap().value, "float");
    assert_eq!(client.sample("PF12").await.unwrap().value, "low");
    client.close().await.unwrap();

    let hold = Hello {
        on_disconnect: Some("hold".into()),
        ..Hello::default()
    };
    let mut client = session(&sim, hold).await;
    client
        .set_digital("PA4", DigitalState::High, None)
        .await
        .unwrap();
    drop(client);
    let mut client = session(&sim, Hello::default()).await;
    assert_eq!(client.sample("PA4").await.unwrap().value, "high");
    client.release("PA4", None).await.unwrap();
    assert_eq!(client.sample("PA4").await.unwrap().value, "low");
}

// Verifies: SRS116
// Verifies: STD116
#[tokio::test]
async fn wires_join_pads_without_a_delay() {
    let sim = FakeSim::spawn(board());
    let mut client = session(&sim, Hello::default()).await;
    assert!(client.wire_list().await.unwrap().is_empty());
    let err = client.wire_add("PA4", "J1-2", Some(10)).await.unwrap_err();
    assert!(err.to_string().contains("delay"), "{err}");
    let net = client.wire_add("PA4", "J1-2", Some(0)).await.unwrap();
    assert_eq!(net.pads, ["PA3", "PA4"]);
    assert_eq!(client.wire_list().await.unwrap(), [net]);
    client
        .set_digital("PA4", DigitalState::High, None)
        .await
        .unwrap();
    assert_eq!(client.sample("J1-2").await.unwrap().value, "high");
    client.wire_rm("PA4", "J1-2").await.unwrap();
    assert_eq!(client.sample("J1-2").await.unwrap().value, "float");
    assert!(client.wire_rm("PA4", "J1-2").await.is_err());
}

/// Toggles its lamp every 300 us.
struct Blink {
    next: i64,
    on: bool,
}

impl Model for Blink {
    fn react(&mut self, now: i64, _: &Levels) -> Drives {
        if now >= self.next {
            self.on = !self.on;
            self.next += 300_000;
        }
        vec![("PC11".into(), Some(!self.on))]
    }

    fn next(&self) -> Option<i64> {
        Some(self.next)
    }
}

fn blinking() -> Config {
    board().model(Blink {
        next: 300_000,
        on: false,
    })
}

// Verifies: SRS114
// Verifies: STD114
#[tokio::test]
async fn lamps_are_signals_and_only_watched_edges_are_events() {
    let sim = FakeSim::spawn(blinking());
    let mut client = session(&sim, Hello::default()).await;
    client.wait_until(700_000).await.unwrap();
    assert_eq!(
        levels(&client.drain_pending()),
        vec![
            (300_000, "net:LED_RED", "low"),
            (300_000, "led:LED_RED", "on"),
            (600_000, "net:LED_RED", "high"),
            (600_000, "led:LED_RED", "off"),
        ]
    );
    assert_eq!(client.sample("led:LED_RED").await.unwrap().value, "off");
    drop(client);

    // The pads of the last session are still captured; its edges and
    // those of signals this one does not watch are not events.
    let watch = |names: &[&str]| Hello {
        watch: Some(names.iter().map(|n| n.to_string()).collect()),
        ..Hello::default()
    };
    let mut client = session(&sim, watch(&["PA4"])).await;
    client
        .set_digital("PA4", DigitalState::High, None)
        .await
        .unwrap();
    client.wait_until(1_000_000).await.unwrap();
    assert_eq!(
        levels(&client.drain_pending()),
        vec![(700_000, "net:PA4", "high")]
    );
    client.watch("LED_RED").await.unwrap();
    client.wait_until(1_200_000).await.unwrap();
    assert_eq!(client.drain_pending().len(), 2);
    drop(client);

    let mut client = session(&sim, watch(&[])).await;
    client.wait_until(2_000_000).await.unwrap();
    assert!(client.drain_pending().is_empty());
}

#[tokio::test]
async fn giving_up_on_an_event_loses_nothing() {
    let sim = FakeSim::spawn(blinking());
    let mut client = session(&sim, Hello::lockstep(50_000)).await;
    let mut times = Vec::new();
    while times.len() < 40 {
        // Most waits end in the middle of a request.
        let wait = Duration::from_micros(30);
        if let Ok(event) = tokio::time::timeout(wait, client.next_event()).await {
            times.push(event.unwrap());
        }
    }
    let lamp: Vec<i64> = times
        .iter()
        .filter(|e| e.id == "led:LED_RED")
        .map(|e| e.t)
        .collect();
    let want: Vec<i64> = (1..=20).map(|n| n * 300_000).collect();
    assert_eq!(lamp, want);
}

// Verifies: SRS126
// Verifies: STD126
#[tokio::test]
async fn an_early_stop_is_an_error_with_its_reason() {
    let mut config = blinking();
    let stop = json!({"reason": "unsupported", "message": "STOP0 at 0xFFFB8000"});
    config.stop_at = Some((400_000, stop));
    let sim = FakeSim::spawn(config);
    let mut client = session(&sim, Hello::lockstep(QUANTUM)).await;
    match client.wait_until(5_000_000).await.unwrap_err() {
        Error::Stopped { t: 400_000, reason } => assert!(reason.contains("STOP0"), "{reason}"),
        other => panic!("{other}"),
    }
    assert_eq!(client.now(), 400_000);
    assert_eq!(client.drain_pending().len(), 2, "edges before the stop");
}

// Verifies: SRS114
// Verifies: STD114
#[tokio::test]
async fn lost_edges_are_an_error() {
    let mut config = blinking();
    config.lose = 3;
    let sim = FakeSim::spawn(config);
    let mut client = session(&sim, Hello::lockstep(QUANTUM)).await;
    let err = client.step(None).await.unwrap_err();
    assert!(matches!(err, Error::EdgesLost { lost: 3 }), "{err}");
}

#[tokio::test]
async fn parts_take_their_own_values() {
    let sim = FakeSim::spawn(board());
    let mut client = session(&sim, Hello::default()).await;
    client.drive("part:SW1", Drive::Raw(1), None).await.unwrap();
    assert_eq!(client.sample("SW1").await.unwrap().value, "high");
    client.drive("part:SW1", Drive::Raw(0), None).await.unwrap();
    assert_eq!(client.sample("SW1").await.unwrap().value, "low");
    assert!(client.drive("part:SW1", Drive::Raw(2), None).await.is_err());
    client
        .drive("part:RV1", Drive::Raw(4095), None)
        .await
        .unwrap();
    let pot = client.sample("RV1").await.unwrap();
    assert_eq!(
        (pot.value.as_str(), pot.uv),
        ("high", Some(Microvolts(3_300_000)))
    );
    client.release("RV1", None).await.unwrap();
    assert_eq!(client.sample("RV1").await.unwrap().value, "between");
    assert!(client.drive("PA3", Drive::Raw(1), None).await.is_err());
    let err = client.set_voltage("PA3", Microvolts(4_000_000), None).await;
    assert!(err.unwrap_err().to_string().contains("I/O supply"));
}

#[tokio::test]
async fn reset_lets_go_and_reports_the_board() {
    let sim = FakeSim::spawn(board());
    let mut client = session(&sim, Hello::default()).await;
    client.wait_until(3_000).await.unwrap();
    client
        .set_digital("PA4", DigitalState::High, None)
        .await
        .unwrap();
    client
        .set_digital("PA3", DigitalState::High, Some(9_000))
        .await
        .unwrap();
    let done = client.reset_plant().await.unwrap();
    assert_eq!(done.t, 3_000);
    let pa4 = done.signals.iter().find(|o| o.id == "net:PA4").unwrap();
    assert_eq!(pa4.value, "low");
    client.wait_until(20_000).await.unwrap();
    assert_eq!(client.sample("PA3").await.unwrap().value, "float");
}

// Verifies: SRS118
// Verifies: STD118
#[tokio::test]
async fn faults_without_a_counterpart_are_refused_before_sending() {
    let sim = FakeSim::spawn(board());
    let mut client = session(&sim, Hello::default()).await;
    for kind in [FaultKind::Contention, FaultKind::AnalogOutOfRange] {
        assert!(client.fault("PA4", kind, None, None).await.is_err());
    }
    assert!(sim.params("FAULT").is_empty());
    client
        .set_digital("PA4", DigitalState::High, None)
        .await
        .unwrap();
    client
        .fault("PA4", FaultKind::Open, None, None)
        .await
        .unwrap();
    let o = client.sample("PA4").await.unwrap();
    assert_eq!(
        (o.value.as_str(), o.fault.as_deref()),
        ("low", Some("open"))
    );
    client
        .fault("PA4", FaultKind::None, None, None)
        .await
        .unwrap();
    assert_eq!(client.sample("PA4").await.unwrap().value, "high");
}

#[tokio::test]
async fn names_without_a_pad_say_why() {
    let sim = FakeSim::spawn(board());
    let mut client = session(&sim, Hello::default()).await;
    let err = client.sample("J2-1").await.unwrap_err().to_string();
    assert!(err.contains("J178"), "{err}");
    let err = client.step(Some(-5)).await.unwrap_err();
    assert_eq!(err.refusal().unwrap().code, ErrorCode::TimeInPast);
}

// Verifies: SRS132
// Verifies: STD132
// Verifies: SRS133
// Verifies: STD133
#[tokio::test]
async fn malformed_traffic_is_a_typed_error() {
    use qsi_protocol::ProtocolError as P;
    async fn first_reply(bytes: &[u8]) -> Error {
        let sim = FakeSim::scripted(vec![bytes.to_vec()]);
        let mut client = connect(&sim).await;
        client.hello(Hello::default()).await.unwrap_err()
    }
    let err = first_reply(b"{\"v\":1,\"id\":\"9\",\"ok\":true,\"result\":{}}\n").await;
    assert!(
        matches!(&err, Error::Protocol(P::UnknownId { id }) if id == "9"),
        "{err}"
    );
    let err = first_reply(b"{\"v\":2,\"type\":\"READY\",\"seq\":0}\n").await;
    assert!(
        matches!(err, Error::Protocol(P::VersionMismatch { got: 2 })),
        "{err}"
    );
    let err = first_reply(b"{\"v\":1,\"id\":\"0\",").await;
    assert!(
        matches!(err, Error::Protocol(P::Truncated { len: 16 })),
        "{err}"
    );
    let err = first_reply(b"{nonsense}\n").await;
    assert!(matches!(err, Error::Protocol(P::BadJson(_))), "{err}");
    let busy =
        b"{\"v\":1,\"id\":null,\"ok\":false,\"error\":{\"code\":\"busy\",\"message\":\"m\"}}\n";
    let err = first_reply(busy).await;
    assert_eq!(err.refusal().unwrap().code, ErrorCode::Busy);
}
