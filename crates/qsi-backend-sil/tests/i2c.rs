// e200 fork only. Not an upstream QEMU file.

//! Bit-banged I2C against a fake bridge with an open-drain I2C target
//! peer on the SDA/SCL nets (pull-ups on both).

mod common;

use qsi_backend_sil::{SilBackend, SilConfig, SilI2c};
use qsi_hal::{
    BusError, Capability, Fidelity, HalError, Hertz, I2cAddress, I2cBus, I2cEvent, I2cFault,
    I2cOperation, I2cTiming, I2cTransfer, LabBackend, Nanos, RegisterDevice, SignalName, SimTime,
    When,
};
use std::sync::{Arc, Mutex};

const ADDR: u8 = 0x48;

async fn setup() -> (common::Fake, SilBackend, SilI2c, Arc<Mutex<[u8; 256]>>) {
    let regs = Arc::new(Mutex::new([0u8; 256]));
    regs.lock().unwrap()[0x10] = 0xA7;
    regs.lock().unwrap()[0x11] = 0x3C;
    let fake = common::spawn(vec![Box::new(common::I2cTarget::new(ADDR, regs.clone()))]).await;
    let mut lab = SilBackend::connect(SilConfig::lockstep(&fake.address, Nanos::from_ms(1)))
        .await
        .unwrap();
    let sda = lab.resolve(&SignalName::parse("net:SDA").unwrap()).unwrap();
    let scl = lab.resolve(&SignalName::parse("pad:PD1").unwrap()).unwrap();
    let owner = lab.owner("i2c0");
    let timing = I2cTiming {
        frequency: Hertz(100_000),
        stretch_timeout: Nanos::from_us(100),
    };
    let bus = SilI2c::new(&mut lab, &owner, &sda, &scl, timing)
        .await
        .unwrap();
    (fake, lab, bus, regs)
}

fn addr(a: u8) -> I2cAddress {
    I2cAddress::seven_bit(a).unwrap()
}

#[tokio::test]
async fn start_address_ack_with_virtual_timestamps() {
    let (fake, mut lab, mut bus, regs) = setup().await;
    let t0 = lab.now();
    let result = bus
        .transfer(
            &mut lab,
            &I2cTransfer {
                address: addr(ADDR),
                operations: vec![I2cOperation::Write(vec![0x20, 0x5A])],
            },
        )
        .await
        .unwrap();
    // 100 kHz: half period 5 us, quarter 2.5 us. START is SDA low one
    // quarter after the transfer begins.
    assert_eq!(result.start.as_ns() - t0.as_ns(), 2_500);
    assert_eq!(regs.lock().unwrap()[0x20], 0x5A);

    let events = bus.observe(&mut lab);
    let rel = |t: SimTime| t.as_ns() - t0.as_ns();
    assert!(matches!(events[0], I2cEvent::Start { t } if rel(t) == 2_500));
    // First bit: SCL low at 5 us, SDA set at 7.5 us, SCL high at 10 us.
    assert!(
        matches!(events[1], I2cEvent::Byte { t, value: 0x90, ack: true } if rel(t) == 10_000),
        "{:?}",
        events[1]
    );
    assert!(matches!(
        events[2],
        I2cEvent::Byte {
            value: 0x20,
            ack: true,
            ..
        }
    ));
    assert!(matches!(
        events[3],
        I2cEvent::Byte {
            value: 0x5A,
            ack: true,
            ..
        }
    ));
    assert!(matches!(events[4], I2cEvent::Stop { t } if t == result.end));
    assert_eq!(events.len(), 5);
    drop(bus);
    drop(lab);
    // Every edge was a timed DRIVE: open-drain low or release, nothing
    // else, and never a host-timed immediate drive.
    let log = fake.finish().await;
    for d in log.iter().filter(|r| r["type"] == "DRIVE") {
        assert!(d["t"].is_i64(), "{d}");
        assert!(
            d["mode"] == "release" || (d["mode"] == "strong" && d["value"] == 0),
            "{d}"
        );
    }
}

#[tokio::test]
async fn write_then_read_with_repeated_start() {
    let (_fake, mut lab, mut bus, _regs) = setup().await;
    let result = bus
        .transfer(
            &mut lab,
            &I2cTransfer {
                address: addr(ADDR),
                operations: vec![I2cOperation::Write(vec![0x10]), I2cOperation::Read(2)],
            },
        )
        .await
        .unwrap();
    assert_eq!(result.reads, vec![vec![0xA7, 0x3C]]);
    let events = bus.observe(&mut lab);
    assert!(events
        .iter()
        .any(|e| matches!(e, I2cEvent::RepeatedStart { .. })));
    // The controller ACKs the first read byte and NACKs the last.
    let reads: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            I2cEvent::Byte { value, ack, .. } => Some((*value, *ack)),
            _ => None,
        })
        .collect();
    assert_eq!(
        reads,
        vec![
            (0x90, true),
            (0x10, true),
            (0x91, true),
            (0xA7, true),
            (0x3C, false)
        ]
    );
}

#[tokio::test]
async fn missing_device_is_nacked_and_the_bus_is_left_idle() {
    let (_fake, mut lab, mut bus, _regs) = setup().await;
    let err = bus
        .transfer(
            &mut lab,
            &I2cTransfer {
                address: addr(0x50),
                operations: vec![],
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        HalError::Bus(BusError::AddressNack { address: 0x50 })
    ));
    let events = bus.observe(&mut lab);
    assert!(matches!(events.last(), Some(I2cEvent::Stop { .. })));
    // The bus works again afterwards.
    bus.transfer(
        &mut lab,
        &I2cTransfer {
            address: addr(ADDR),
            operations: vec![],
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn stuck_sda_fault_couples_into_the_transfer() {
    let (_fake, mut lab, mut bus, _regs) = setup().await;
    let t = lab.now();
    bus.fault(
        &mut lab,
        I2cFault::SdaStuckLow,
        When::Now,
        Some(Nanos::from_us(50)),
    )
    .await
    .unwrap();
    let err = bus
        .transfer(
            &mut lab,
            &I2cTransfer {
                address: addr(ADDR),
                operations: vec![],
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, HalError::Bus(BusError::Busy { ref value, .. }) if value == "low"),
        "{err}"
    );
    // After the fault is released in virtual time the bus recovers.
    lab.synchronize(Some(t.after(Nanos::from_us(60)).unwrap()))
        .await
        .unwrap();
    bus.transfer(
        &mut lab,
        &I2cTransfer {
            address: addr(ADDR),
            operations: vec![],
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn host_register_device_serves_transfers() {
    // Verifies: SRS014
    // Verifies: STD014
    let (_fake, mut lab, mut bus, _regs) = setup().await;
    let mut regs = std::collections::BTreeMap::new();
    regs.insert(0, 0xAB);
    bus.attach_device(
        &mut lab,
        RegisterDevice {
            address: ADDR,
            register_width: 1,
            registers: regs,
            read_only: Default::default(),
            available_after: Nanos::ZERO,
        },
    )
    .await
    .unwrap();
    let result = bus
        .transfer(
            &mut lab,
            &I2cTransfer {
                address: addr(ADDR),
                operations: vec![I2cOperation::Write(vec![0]), I2cOperation::Read(1)],
            },
        )
        .await
        .unwrap();
    assert_eq!(result.reads, vec![vec![0xAB]]);
    let err = bus
        .fault(&mut lab, I2cFault::AddressNack, When::Now, None)
        .await
        .unwrap_err();
    assert!(err.is_unsupported());
    let f = bus.fidelity();
    assert!(f.reaches(Fidelity::EdgeResolved));
    assert!(f.reaches(Fidelity::FaultCoupled));
    assert!(f.reaches(Fidelity::Transaction));
    assert!(!f.reaches(Fidelity::RoutedTransaction));
}

#[tokio::test]
async fn bus_nets_are_owned() {
    let (_fake, lab, _bus, _regs) = setup().await;
    let sda = lab.resolve(&SignalName::parse("pad:PD0").unwrap()).unwrap();
    assert!(matches!(
        lab.claim(&lab.owner("intruder"), &sda),
        Err(HalError::Contended { .. })
    ));
}

#[tokio::test]
async fn free_running_session_refuses_bitbang() {
    let fake = common::spawn(Vec::new()).await;
    let mut lab = SilBackend::connect(SilConfig::free(&fake.address))
        .await
        .unwrap();
    let sda = lab.resolve(&SignalName::parse("net:SDA").unwrap()).unwrap();
    let scl = lab.resolve(&SignalName::parse("net:SCL").unwrap()).unwrap();
    let owner = lab.owner("i2c0");
    let err = SilI2c::new(&mut lab, &owner, &sda, &scl, I2cTiming::default())
        .await
        .err()
        .unwrap();
    assert!(matches!(
        err,
        HalError::Unsupported {
            capability: Capability::I2cBitBang,
            ..
        }
    ));
}
