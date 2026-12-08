// e200 fork only. Not an upstream QEMU file.

//! End-to-end logic-analyzer checks through the public API: synthetic
//! edge streams become OBSERVE events, go through a capture file and
//! back, and are decoded, triggered on and measured.

use qsi_capture::{
    decode_i2c, decode_spi, decode_uart, export_capture, find_triggers, read_capture, read_sigrok,
    uart_synth, CaptureEvent, CaptureMode, ExportOptions, I2cConfig, I2cSynth, LossKind,
    ProtocolTrigger, RingCapture, RingConfig, Signal, SpiConfig, SpiSynth, Trigger, UartConfig,
    UartEventKind,
};
use qsi_protocol::Observe;
use std::path::PathBuf;

fn tmp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("qsi-analyzer-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn event(t: i64, pin: &str, level: bool) -> CaptureEvent {
    CaptureEvent::from_observe(Observe {
        seq: 0,
        t,
        id: format!("net:{pin}"),
        value: if level { "high" } else { "low" }.into(),
        net: Some(pin.into()),
        pad: Some(pin.into()),
        uv: None,
        direction: None,
        function: None,
        cause: None,
        contention: false,
        fault: None,
        adc: vec![],
    })
}

fn to_events(pins: &[(&str, &Signal)]) -> Vec<CaptureEvent> {
    let mut ev = Vec::new();
    for (pin, s) in pins {
        ev.push(event(0, pin, s.initial.unwrap()));
        for e in &s.edges {
            ev.push(event(e.t, pin, e.level));
        }
    }
    ev.sort_by_key(|e| e.observe.t);
    for (i, e) in ev.iter_mut().enumerate() {
        e.observe.seq = i as i64;
    }
    ev
}

fn i2c_capture() -> Vec<CaptureEvent> {
    let mut s = I2cSynth::new(2_500);
    s.start();
    s.byte(0x68 << 1, true);
    s.byte(0x75, true);
    s.start();
    s.byte((0x68 << 1) | 1, true);
    s.byte(0x71, false);
    s.stop();
    s.start();
    s.byte(0x29 << 1, false); // nobody home
    s.stop();
    let (scl, sda) = s.signals();
    to_events(&[("SCL", &scl), ("SDA", &sda)])
}

#[test]
fn i2c_through_jsonl_and_vcd_files() {
    let ev = i2c_capture();
    let direct = decode_i2c(
        &Signal::from_events(&ev, "SCL"),
        &Signal::from_events(&ev, "SDA"),
        &I2cConfig::default(),
    )
    .unwrap();
    assert_eq!(direct.transactions.len(), 2);
    assert_eq!(direct.transactions[0].segments[1].data, vec![0x71]);
    assert!(!direct.transactions[1].segments[0].address_ack);

    for name in ["i2c.jsonl", "i2c.qsi", "i2c.vcd"] {
        let p = tmp(name);
        let r = export_capture(&p, &ev, &ExportOptions::default()).unwrap();
        assert!(r.is_lossless(), "{name}: {r}");
        let back = read_capture(&p).unwrap();
        let d = decode_i2c(
            &Signal::from_events(&back, "SCL"),
            &Signal::from_events(&back, "SDA"),
            &I2cConfig::default(),
        )
        .unwrap();
        assert_eq!(d.transactions, direct.transactions, "{name}");
    }
}

#[test]
fn spi_mode3_lsb_12bit_through_vcd() {
    let cfg = SpiConfig {
        mode: 3,
        bit_order: qsi_capture::BitOrder::LsbFirst,
        word_bits: 12,
        cs_active_low: true,
    };
    let mut s = SpiSynth::new(cfg, 500);
    s.select(true);
    s.word(0x9A5, 0x123);
    s.word(0x001, 0xFFF);
    s.select(false);
    let [sclk, mosi, miso, cs] = s.signals();
    let ev = to_events(&[
        ("SCK", &sclk),
        ("MOSI", &mosi),
        ("MISO", &miso),
        ("CS", &cs),
    ]);
    let p = tmp("spi.vcd");
    export_capture(&p, &ev, &ExportOptions::default()).unwrap();
    let back = read_capture(&p).unwrap();
    let sig = |n: &str| Signal::from_events(&back, n);
    let d = decode_spi(
        &sig("SCK"),
        Some(&sig("MOSI")),
        Some(&sig("MISO")),
        Some(&sig("CS")),
        &cfg,
    )
    .unwrap();
    assert_eq!(d.error_count(), 0);
    assert_eq!(d.transactions[0].mosi, vec![0x9A5, 0x001]);
    assert_eq!(d.transactions[0].miso, vec![0x123, 0xFFF]);
}

#[test]
fn uart_errors_in_one_stream() {
    let cfg = UartConfig::default();
    let clean = uart_synth(
        &cfg,
        &[(b'O' as u16, false, false), (b'K' as u16, false, true)],
    );
    // Add a 100 ns glitch well after the frames.
    let end = clean.edges.last().unwrap().t + 100_000;
    let mut edges: Vec<(i64, bool)> = clean.edges.iter().map(|e| (e.t, e.level)).collect();
    edges.push((end, false));
    edges.push((end + 100, true));
    let line = Signal::from_levels(true, &edges);
    let d = decode_uart(&line, &cfg).unwrap();
    let kinds: Vec<_> = d.events.iter().map(|e| e.kind.clone()).collect();
    assert_eq!(
        kinds,
        vec![
            UartEventKind::Frame {
                value: b'O' as u16,
                parity_error: false,
                framing_error: false
            },
            UartEventKind::Frame {
                value: b'K' as u16,
                parity_error: false,
                framing_error: true
            },
            UartEventKind::FalseStart,
        ]
    );
    assert_eq!(d.error_count(), 2);
}

#[test]
fn sigrok_sixteen_channels_from_export_capture() {
    let mut ev = Vec::new();
    for i in 0..16 {
        let pin = format!("D{i:02}");
        ev.push(event(0, &pin, i % 2 == 0));
        ev.push(event(1_000 * (i + 1), &pin, i % 2 != 0));
    }
    ev.sort_by_key(|e| e.observe.t);
    let p = tmp("sixteen.sr");
    let r = export_capture(&p, &ev, &ExportOptions::default()).unwrap();
    assert!(r.is_lossless(), "{r}");
    let s = read_sigrok(&p).unwrap();
    assert_eq!(s.unitsize, 2);
    assert_eq!(s.probes.len(), 16);
    for i in 0..16usize {
        let before = s.bit(i, i);
        let after = s.bit(i + 1, i);
        assert_eq!(before, i % 2 == 0, "D{i:02} before");
        assert_eq!(after, i % 2 != 0, "D{i:02} after");
    }
    // A coarser rate merges edges and says so.
    let r = export_capture(
        &tmp("coarse.sr"),
        &ev,
        &ExportOptions {
            sample_rate_hz: Some(100_000),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(r.count(LossKind::Resampled) > 0);
}

#[test]
fn ring_capture_on_i2c_nack_address_from_file() {
    let ev = i2c_capture();
    let p = tmp("ring.jsonl");
    export_capture(&p, &ev, &ExportOptions::default()).unwrap();
    let back = read_capture(&p).unwrap();
    let trig = Trigger::Protocol {
        protocol: ProtocolTrigger::I2cAddress {
            scl: "SCL".into(),
            sda: "SDA".into(),
            address: 0x29,
            read: Some(false),
            cfg: I2cConfig::default(),
        },
        history_events: 128,
    };
    let offline = find_triggers(&back, &trig).unwrap();
    assert_eq!(offline.len(), 1);
    let mut rc = RingCapture::new(
        trig,
        RingConfig {
            pre_ns: 50_000,
            post_ns: 20_000,
            max_events: 128,
            mode: CaptureMode::Single,
        },
    )
    .unwrap();
    let mut wins = Vec::new();
    for e in back {
        wins.extend(rc.push(e).unwrap());
    }
    wins.extend(rc.finish());
    assert_eq!(wins.len(), 1);
    assert_eq!(wins[0].trigger_ns, offline[0]);
    assert!(wins[0]
        .events
        .iter()
        .all(|e| e.observe.t >= wins[0].start_ns));
    assert!(wins[0].events.iter().all(|e| e.observe.t <= wins[0].end_ns));
}
