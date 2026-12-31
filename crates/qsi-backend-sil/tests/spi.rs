//! Bit-banged SPI against the stand-in for e200-sim with a mode 0 shift-register
//! device peer on SCK/MOSI/MISO/CS0.

mod common;

use qsi_backend_sil::{SilBackend, SilConfig, SilSpi, SpiLines};
use qsi_fake_sim::FakeSim;
use qsi_hal::{
    BitOrder, BusError, ChipSelectPolarity, HalError, Hertz, LabBackend, Nanos, SignalName, SpiBus,
    SpiConfig, SpiDevice, SpiEvent, SpiFault, SpiMode, When,
};
use std::sync::{Arc, Mutex};

fn cfg() -> SpiConfig {
    SpiConfig {
        mode: SpiMode::Mode0,
        frequency: Hertz(1_000_000),
        bits: 8,
        order: BitOrder::MsbFirst,
        cs_polarity: ChipSelectPolarity::ActiveLow,
    }
}

async fn setup(with_miso: bool) -> (FakeSim, SilBackend, SilSpi, Arc<Mutex<Vec<u8>>>) {
    let got = Arc::new(Mutex::new(Vec::new()));
    let fake = common::spawn(vec![Box::new(common::SpiShift::new(0xA5, got.clone()))]);
    let mut lab = SilBackend::connect(SilConfig::lockstep(
        common::address(&fake),
        Nanos::from_ms(1),
    ))
    .await
    .unwrap();
    let r = |lab: &SilBackend, n: &str| lab.resolve(&SignalName::parse(n).unwrap()).unwrap();
    let sck = r(&lab, "net:SCK");
    let mosi = r(&lab, "net:MOSI");
    let miso = r(&lab, "net:MISO");
    let cs = vec![r(&lab, "net:CS0")];
    let owner = lab.owner("spi0");
    let bus = SilSpi::new(
        &mut lab,
        &owner,
        SpiLines {
            sck: &sck,
            mosi: &mosi,
            miso: with_miso.then_some(&miso),
            cs: &cs,
        },
    )
    .await
    .unwrap();
    (fake, lab, bus, got)
}

#[tokio::test]
async fn mode0_full_duplex_frame() {
    let (_fake, mut lab, mut bus, got) = setup(true).await;
    let t0 = lab.now();
    let r = bus.transfer(&mut lab, 0, &cfg(), &[0x3C]).await.unwrap();
    assert_eq!(r.rx, vec![0xA5]);
    assert_eq!(*got.lock().unwrap(), vec![0x3C]);
    // 1 MHz: CS asserted half a period (500 ns) after the transfer began.
    assert_eq!(r.start.as_ns() - t0.as_ns(), 500);
    let events = bus.observe(&mut lab);
    assert!(matches!(events[0], SpiEvent::Select { t } if t == r.start));
    assert!(
        matches!(
            events[1],
            SpiEvent::Frame {
                mosi: 0x3C,
                miso: Some(0xA5),
                ..
            }
        ),
        "{:?}",
        events[1]
    );
    assert!(matches!(events[2], SpiEvent::Deselect { partial_bits: 0, t } if t == r.end));
}

#[tokio::test]
async fn miso_stuck_low_fault_reaches_the_controller() {
    let (_fake, mut lab, mut bus, _got) = setup(true).await;
    bus.fault(&mut lab, SpiFault::MisoStuckLow, When::Now, None)
        .await
        .unwrap();
    let r = bus.transfer(&mut lab, 0, &cfg(), &[0xFF]).await.unwrap();
    assert_eq!(r.rx, vec![0x00]);
}

#[tokio::test]
async fn floating_miso_is_an_error_not_a_zero() {
    let (_fake, mut lab, mut bus, _got) = setup(true).await;
    // Active-high chip select: the device on CS0 (active low) is never
    // selected, so nothing drives MISO.
    let mut c = cfg();
    c.cs_polarity = ChipSelectPolarity::ActiveHigh;
    let err = bus.transfer(&mut lab, 0, &c, &[0x01]).await.unwrap_err();
    assert!(
        matches!(err, HalError::Bus(BusError::Undefined { ref value, .. }) if value == "float"),
        "{err}"
    );
}

#[tokio::test]
async fn without_miso_nothing_is_invented() {
    let (_fake, mut lab, mut bus, got) = setup(false).await;
    let r = bus
        .transfer(&mut lab, 0, &cfg(), &[0x81, 0x7E])
        .await
        .unwrap();
    assert!(r.rx.is_empty());
    assert_eq!(*got.lock().unwrap(), vec![0x81, 0x7E]);
}

#[tokio::test]
async fn bad_arguments_and_device_emulation() {
    let (_fake, mut lab, mut bus, _got) = setup(true).await;
    assert!(matches!(
        bus.transfer(&mut lab, 1, &cfg(), &[0]).await,
        Err(HalError::OutOfRange { .. })
    ));
    assert!(matches!(
        bus.transfer(&mut lab, 0, &cfg(), &[0x100]).await,
        Err(HalError::OutOfRange { .. })
    ));
    let dev = SpiDevice {
        chip_select: 0,
        config: cfg(),
        responses: vec![0x5A, 0xA5],
        latency: Nanos::ZERO,
    };
    // Verifies: SRS021
    // Verifies: STD021
    bus.attach_device(&mut lab, dev).await.unwrap();
    let got = bus
        .transfer(&mut lab, 0, &cfg(), &[0x00, 0x00])
        .await
        .unwrap();
    assert_eq!(got.rx, vec![0x5A, 0xA5]);
    assert!(bus
        .fault(&mut lab, SpiFault::WrongResponse, When::Now, None)
        .await
        .unwrap_err()
        .is_unsupported());
}
