//! The board the backend tests run against: pads with an I2C and an SPI
//! bus on the shared stand-in for e200-sim. Optional peers (an I2C
//! target, an SPI device) react to levels the way parts on a board would.

// Each integration test binary uses a different subset of this module.
#![allow(dead_code)]

use qsi_fake_sim::{Config, Drives, FakeSim, Idle, Levels, Model, Pad};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// Pads and the signals on them.
const SIGNALS: [(&str, &str, Idle); 7] = [
    ("PD0", "SDA", Idle::High),
    ("PD1", "SCL", Idle::High),
    ("PE0", "SCK", Idle::Float),
    ("PE1", "MOSI", Idle::Float),
    ("PE2", "MISO", Idle::Float),
    ("PE3", "CS0", Idle::High),
    ("PF0", "PWM", Idle::Float),
];

/// Something on the board that drives signals in reaction to levels.
pub trait Peer: Send {
    /// Levels of every signal after a change; returns this peer's drives:
    /// `Some(level)` to drive, `None` to let go.
    fn react(&mut self, levels: &BTreeMap<String, Option<bool>>) -> Vec<(String, Option<bool>)>;
}

/// A peer on the pads of its signals.
struct OnPads(Box<dyn Peer>);

impl Model for OnPads {
    fn react(&mut self, _now: i64, levels: &Levels) -> Drives {
        let named = SIGNALS
            .iter()
            .map(|(pad, signal, _)| (signal.to_string(), levels[*pad].logic))
            .collect();
        let pad = |signal: &str| SIGNALS.iter().find(|s| s.1 == signal).unwrap().0;
        let drives = self.0.react(&named).into_iter();
        drives.map(|(s, level)| (pad(&s).into(), level)).collect()
    }
}

pub fn address(sim: &FakeSim) -> qsi_client::Address {
    sim.address().parse().unwrap()
}

pub fn spawn(peers: Vec<Box<dyn Peer>>) -> FakeSim {
    let mut pads = vec![
        Pad::new("PA3", Idle::Float).name("J1-2").name("J1-4"),
        Pad::new("PB3", Idle::Float),
        Pad::new("PC11", Idle::High).led("LED_RED"),
        Pad::new("PF12", Idle::Low).name("SW1"),
    ];
    pads.extend(SIGNALS.map(|(pad, signal, idle)| Pad::new(pad, idle).name(signal)));
    let mut config = Config::new(pads);
    for peer in peers {
        config = config.model(OnPads(peer));
    }
    FakeSim::spawn(config)
}

/// An open-drain I2C target with 256 byte registers: the first byte of
/// a write sets the register pointer, later bytes are stored from it; a
/// read returns bytes from the pointer. No clock stretching.
pub struct I2cTarget {
    pub address: u8,
    pub regs: Arc<Mutex<[u8; 256]>>,
    ptr: u8,
    pointer_next: bool,
    sda: Option<bool>,
    scl: Option<bool>,
    phase: Phase,
    drive_low: bool,
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Idle,
    Recv { addr: bool, bits: u8, count: u8 },
    AckOut { read: bool },
    Send { byte: u8, bit: u8 },
    WaitAck { ack: Option<bool> },
    Ignore,
}

impl I2cTarget {
    pub fn new(address: u8, regs: Arc<Mutex<[u8; 256]>>) -> Self {
        Self {
            address,
            regs,
            ptr: 0,
            pointer_next: false,
            sda: Some(true),
            scl: Some(true),
            phase: Phase::Idle,
            drive_low: false,
        }
    }

    fn load(&mut self) -> u8 {
        let b = self.regs.lock().unwrap()[usize::from(self.ptr)];
        self.ptr = self.ptr.wrapping_add(1);
        b
    }

    fn on_rise(&mut self, sda: bool) {
        self.phase = match self.phase {
            Phase::Recv { addr, bits, count } if count < 8 => Phase::Recv {
                addr,
                bits: (bits << 1) | u8::from(sda),
                count: count + 1,
            },
            Phase::WaitAck { .. } => Phase::WaitAck { ack: Some(!sda) },
            other => other,
        };
    }

    fn on_fall(&mut self) {
        self.phase = match self.phase {
            Phase::Recv {
                addr: true,
                bits,
                count: 8,
            } => {
                if bits >> 1 == self.address {
                    self.drive_low = true;
                    self.pointer_next = bits & 1 == 0;
                    Phase::AckOut {
                        read: bits & 1 == 1,
                    }
                } else {
                    Phase::Ignore
                }
            }
            Phase::Recv {
                addr: false,
                bits,
                count: 8,
            } => {
                if self.pointer_next {
                    self.ptr = bits;
                    self.pointer_next = false;
                } else {
                    self.regs.lock().unwrap()[usize::from(self.ptr)] = bits;
                    self.ptr = self.ptr.wrapping_add(1);
                }
                self.drive_low = true;
                Phase::AckOut { read: false }
            }
            Phase::AckOut { read: false } => {
                self.drive_low = false;
                Phase::Recv {
                    addr: false,
                    bits: 0,
                    count: 0,
                }
            }
            Phase::AckOut { read: true } | Phase::WaitAck { ack: Some(true) } => {
                let byte = self.load();
                self.drive_low = byte & 0x80 == 0;
                Phase::Send { byte, bit: 7 }
            }
            Phase::Send { byte, bit } if bit > 0 => {
                self.drive_low = (byte >> (bit - 1)) & 1 == 0;
                Phase::Send { byte, bit: bit - 1 }
            }
            Phase::Send { .. } => {
                self.drive_low = false;
                Phase::WaitAck { ack: None }
            }
            Phase::WaitAck { .. } => {
                self.drive_low = false;
                Phase::Ignore
            }
            other => other,
        };
    }
}

impl Peer for I2cTarget {
    fn react(&mut self, levels: &BTreeMap<String, Option<bool>>) -> Vec<(String, Option<bool>)> {
        let sda = levels["SDA"];
        let scl = levels["SCL"];
        let (psda, pscl) = (self.sda, self.scl);
        self.sda = sda;
        self.scl = scl;
        if pscl == Some(true) && scl == Some(true) && psda != sda {
            if sda == Some(false) && psda == Some(true) {
                // START or repeated START.
                self.drive_low = false;
                self.phase = Phase::Recv {
                    addr: true,
                    bits: 0,
                    count: 0,
                };
            } else if sda == Some(true) && psda == Some(false) {
                self.drive_low = false;
                self.phase = Phase::Idle;
            }
        } else if pscl == Some(false) && scl == Some(true) {
            self.on_rise(sda == Some(true));
        } else if pscl == Some(true) && scl == Some(false) {
            self.on_fall();
        }
        vec![("SDA".into(), self.drive_low.then_some(false))]
    }
}

/// A mode 0, MSB-first, 8-bit SPI device on CS0 (active low): it shifts
/// out `response` and records what it received.
pub struct SpiShift {
    pub response: u8,
    pub received: Arc<Mutex<Vec<u8>>>,
    prev: BTreeMap<String, Option<bool>>,
    selected: bool,
    out: u8,
    bit: u8,
    rx: u8,
    count: u8,
    miso: Option<bool>,
}

impl SpiShift {
    pub fn new(response: u8, received: Arc<Mutex<Vec<u8>>>) -> Self {
        Self {
            response,
            received,
            prev: BTreeMap::new(),
            selected: false,
            out: 0,
            bit: 0,
            rx: 0,
            count: 0,
            miso: None,
        }
    }
}

impl Peer for SpiShift {
    fn react(&mut self, levels: &BTreeMap<String, Option<bool>>) -> Vec<(String, Option<bool>)> {
        let prev = std::mem::take(&mut self.prev);
        let was = |k: &str| prev.get(k).copied().flatten();
        let cs = levels["CS0"];
        let sck = levels["SCK"];
        if was("CS0") != Some(false) && cs == Some(false) {
            self.selected = true;
            self.out = self.response;
            self.bit = 7;
            self.rx = 0;
            self.count = 0;
            self.miso = Some(self.out & 0x80 != 0);
        } else if was("CS0") == Some(false) && cs != Some(false) {
            self.selected = false;
            self.miso = None;
        } else if self.selected && was("SCK") == Some(false) && sck == Some(true) {
            self.rx = (self.rx << 1) | u8::from(levels["MOSI"] == Some(true));
            self.count += 1;
            if self.count == 8 {
                self.received.lock().unwrap().push(self.rx);
                self.count = 0;
                self.rx = 0;
            }
        } else if self.selected && was("SCK") == Some(true) && sck == Some(false) && self.bit > 0 {
            self.bit -= 1;
            self.miso = Some((self.out >> self.bit) & 1 == 1);
        }
        self.prev = levels.clone();
        vec![("MISO".into(), self.miso)]
    }
}
