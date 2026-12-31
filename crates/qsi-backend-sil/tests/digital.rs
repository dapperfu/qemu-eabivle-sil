//! Simulated-peer tests of digital, analog, PWM, fault and capability
//! behaviour against the stand-in for e200-sim on a Unix socket.

mod common;

use qsi_backend_sil::{SilBackend, SilConfig};
use qsi_client::FaultKind;
use qsi_fake_sim::FakeSim;
use qsi_hal::{
    AnalogIo, Capability, DigitalDrive, DigitalIo, DigitalLevel, Direction, HalError, LabBackend,
    LogicValue, Microvolts, Nanos, PadName, PwmIo, PwmSignal, SignalName, SimTime, Transition,
    When,
};

async fn lockstep() -> (FakeSim, SilBackend) {
    let fake = common::spawn(Vec::new());
    let lab = SilBackend::connect(SilConfig::lockstep(
        common::address(&fake),
        Nanos::from_ms(1),
    ))
    .await
    .unwrap();
    (fake, lab)
}

fn name(text: &str) -> SignalName {
    SignalName::parse(text).unwrap()
}

#[tokio::test]
async fn drive_release_sample_through_an_alias() {
    let (fake, mut lab) = lockstep().await;
    let conn = lab.resolve(&name("conn:J1:2")).unwrap();
    let pad = lab.resolve(&name("pad:PA3")).unwrap();
    assert!(conn.same_net(&pad));

    let owner = lab.owner("gpio");
    let pin = lab.claim(&owner, &conn).unwrap();
    lab.drive(&pin, DigitalDrive::PushPull(DigitalLevel::High), When::Now)
        .await
        .unwrap();

    // Sampled through another name of the same net.
    let state = lab.sample(&pad).await.unwrap();
    assert_eq!(state.value, LogicValue::High);
    assert_eq!(state.voltage, None, "a digital level has no voltage");
    assert_eq!(state.pad, Some(PadName("PA3".into())));
    assert_eq!(state.direction, Some(Direction::In));
    assert_eq!(state.function, None, "the simulator does not report it");
    assert_eq!(
        state.connectors,
        vec!["J1-2".to_string(), "J1-4".to_string()]
    );
    assert!(state.owner.unwrap().starts_with("gpio"));
    assert_eq!(state.pull, None, "the simulator does not report pulls");

    lab.release(&pin, When::Now).await.unwrap();
    let state = lab.sample(&pad).await.unwrap();
    assert_eq!(state.value, LogicValue::Float);
    assert_eq!(state.voltage, None);
    let drives = fake.params("DRIVE");
    assert_eq!(drives.len(), 1);
    assert_eq!(drives[0]["endpoint"], "dut.PA3");
    assert_eq!(drives[0]["drive"]["state"], "high");
    assert_eq!(fake.params("RELEASE")[0]["endpoint"], "dut.PA3");
}

#[tokio::test]
async fn aliases_contend_and_release_on_drop() {
    let (fake, mut lab) = lockstep().await;
    let net = lab.resolve(&name("net:PA3")).unwrap();
    let conn = lab.resolve(&name("conn:J1-4")).unwrap();
    let a = lab.owner("a");
    let b = lab.owner("b");
    let pin = lab.claim(&a, &net).unwrap();
    assert!(matches!(
        lab.claim(&b, &conn),
        Err(HalError::Contended { .. })
    ));
    lab.drive(&pin, DigitalDrive::OpenDrainLow, When::Now)
        .await
        .unwrap();
    drop(pin);
    // The net is free again, and the next operation lets go of it.
    let pin_b = lab.claim(&b, &conn).unwrap();
    let state = lab.sample(&net).await.unwrap();
    assert_eq!(state.value, LogicValue::Float);
    drop(pin_b);
    let sent: Vec<String> = fake
        .requests()
        .iter()
        .filter_map(|r| r["op"].as_str())
        .filter(|op| ["DRIVE", "RELEASE"].contains(op))
        .map(str::to_string)
        .collect();
    assert_eq!(sent, vec!["DRIVE", "RELEASE"]);
}

#[tokio::test]
async fn foreign_pins_and_leds_are_refused() {
    let (_fake, mut lab) = lockstep().await;
    let (_fake2, lab2) = lockstep().await;
    let net = lab2.resolve(&name("net:PB3")).unwrap();
    let pin = lab2.claim(&lab2.owner("x"), &net).unwrap();
    assert!(matches!(
        lab.drive(&pin, DigitalDrive::Release, When::Now).await,
        Err(HalError::ForeignClaim { .. })
    ));
    let led = lab.resolve(&name("led:LED_RED")).unwrap();
    assert!(matches!(
        lab.claim(&lab.owner("x"), &led),
        Err(HalError::NotDrivable { .. })
    ));
}

#[tokio::test]
async fn scheduled_transitions_land_at_exact_virtual_times() {
    let (_fake, mut lab) = lockstep().await;
    let sig = lab.resolve(&name("net:PB3")).unwrap();
    let pin = lab.claim(&lab.owner("sched"), &sig).unwrap();
    let t0 = lab.now();
    let at = |ns: i64| t0.after(Nanos::from_ns(ns)).unwrap();
    lab.schedule(
        &pin,
        &[
            Transition {
                at: at(250),
                drive: DigitalDrive::PushPull(DigitalLevel::High),
            },
            Transition {
                at: at(700),
                drive: DigitalDrive::PushPull(DigitalLevel::Low),
            },
        ],
    )
    .await
    .unwrap();
    assert!(lab.take_edges(&sig).is_empty(), "nothing before the run");
    let now = lab.synchronize(Some(at(1_000))).await.unwrap();
    assert_eq!(now, at(1_000));
    let edges = lab.take_edges(&sig);
    let got: Vec<(i64, LogicValue)> = edges
        .iter()
        .map(|e| (e.t.as_ns() - t0.as_ns(), e.value.clone()))
        .collect();
    assert_eq!(got, vec![(250, LogicValue::High), (700, LogicValue::Low)]);

    // Out of order is refused before anything is sent.
    assert!(matches!(
        lab.schedule(
            &pin,
            &[
                Transition {
                    at: at(2_000),
                    drive: DigitalDrive::Release
                },
                Transition {
                    at: at(1_500),
                    drive: DigitalDrive::Release
                },
            ]
        )
        .await,
        Err(HalError::InvalidArgument(_))
    ));
    // A time in the past is refused.
    assert!(matches!(
        lab.drive(&pin, DigitalDrive::Release, When::At(SimTime::ZERO)).await,
        Err(HalError::Refused { code, .. }) if code == "time_in_past"
    ));
}

#[tokio::test]
async fn analog_drive_range_and_measure() {
    let (_fake, mut lab) = lockstep().await;
    let sig = lab.resolve(&name("net:PB3")).unwrap();
    let pin = lab.claim(&lab.owner("analog"), &sig).unwrap();
    lab.drive_voltage(&pin, Microvolts(1_650_000), When::Now)
        .await
        .unwrap();
    let m = lab.measure(&sig).await.unwrap();
    assert_eq!(m.voltage, Some(Microvolts(1_650_000)));
    assert_eq!(m.value, LogicValue::Between);
    assert!(matches!(
        lab.drive_voltage(&pin, Microvolts(5_000_000), When::Now)
            .await,
        Err(HalError::OutOfRange { .. })
    ));
}

#[tokio::test]
async fn pwm_generate_and_measure_in_virtual_time() {
    let (_fake, mut lab) = lockstep().await;
    let sig = lab.resolve(&name("net:PWM")).unwrap();
    let pin = lab.claim(&lab.owner("pwm"), &sig).unwrap();
    let pwm = PwmSignal {
        period: Nanos::from_us(10),
        high: Nanos::from_us(2),
        count: 5,
    };
    // Start from a defined low level so every period has a real rise.
    lab.drive(&pin, DigitalDrive::PushPull(DigitalLevel::Low), When::Now)
        .await
        .unwrap();
    let start = lab.now().after(Nanos::from_us(1)).unwrap();
    lab.generate(&pin, &pwm, true, When::At(start))
        .await
        .unwrap();
    let m = lab
        .measure_pwm(&sig, start.after(Nanos::from_us(60)).unwrap())
        .await
        .unwrap();
    assert_eq!(m.rising, 5);
    assert_eq!(m.period_ns, Some(10_000.0));
    assert!((m.duty.unwrap() - 0.2).abs() < 1e-9);
    assert!(lab
        .configure_peripheral(&sig, &pwm)
        .await
        .unwrap_err()
        .is_unsupported());
}

#[tokio::test]
async fn fault_for_releases_in_virtual_time() {
    let (_fake, mut lab) = lockstep().await;
    let sig = lab.resolve(&name("net:SDA")).unwrap();
    let t0 = lab.now();
    lab.fault_for(
        &sig,
        FaultKind::StuckLow,
        None,
        When::Now,
        Nanos::from_us(5),
    )
    .await
    .unwrap();
    assert_eq!(lab.sample(&sig).await.unwrap().value, LogicValue::Low);
    lab.synchronize(Some(t0.after(Nanos::from_us(10)).unwrap()))
        .await
        .unwrap();
    let edges = lab.take_edges(&sig);
    assert_eq!(edges.last().unwrap().t.as_ns() - t0.as_ns(), 5_000);
    assert_eq!(lab.sample(&sig).await.unwrap().value, LogicValue::High);
}

#[tokio::test]
async fn button_press_and_reset() {
    let (_fake, mut lab) = lockstep().await;
    let sw = lab.resolve(&name("part:SW1")).unwrap();
    let pin = lab.claim(&lab.owner("button"), &sw).unwrap();
    assert!(matches!(
        lab.drive(&pin, DigitalDrive::Weak(DigitalLevel::High), When::Now)
            .await,
        Err(HalError::NotDrivable { .. })
    ));
    lab.drive(&pin, DigitalDrive::PushPull(DigitalLevel::High), When::Now)
        .await
        .unwrap();
    assert_eq!(lab.sample(&sw).await.unwrap().value, LogicValue::High);
    lab.reset().await.unwrap();
    // Let go of: the resistor of the button pulls down.
    assert_eq!(lab.sample(&sw).await.unwrap().value, LogicValue::Low);
    assert!(lab
        .observe()
        .iter()
        .any(|o| matches!(o, qsi_hal::Observation::Reset { .. })));
}

#[tokio::test]
async fn free_session_gates_lockstep_only_operations() {
    let fake = common::spawn(Vec::new());
    let mut lab = SilBackend::connect(SilConfig::free(common::address(&fake)))
        .await
        .unwrap();
    let caps = lab.capabilities().clone();
    assert!(caps.supports(Capability::DigitalDrive));
    for cap in [
        Capability::Lockstep,
        Capability::I2cBitBang,
        Capability::PwmMeasure,
    ] {
        assert!(!caps.supports(cap), "{cap}");
    }
    let err = lab.synchronize(None).await.unwrap_err();
    assert!(err.is_unsupported(), "{err}");
    let sig = lab.resolve(&name("net:PA3")).unwrap();
    assert!(lab
        .fault_for(
            &sig,
            FaultKind::StuckLow,
            None,
            When::Now,
            Nanos::from_us(1)
        )
        .await
        .is_err());
}
