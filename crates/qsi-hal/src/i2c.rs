// e200 fork only. Not an upstream QEMU file.

//! I2C: transfers, devices, faults and a decoder for SDA/SCL edges.
//!
//! The decoder works on edges of the physical lines only, so what it
//! reports is what the wires did (edge-resolved), whichever side drove
//! them.
//!
//! ```
//! use qsi_hal::{Edge, I2cDecoder, I2cEvent, LogicValue, NetName, SimTime};
//!
//! let edge = |t: i64, seq: i64, net: &str, high: bool| Edge {
//!     t: SimTime::from_ns(t), seq, endpoint: format!("net:{net}"),
//!     net: Some(NetName(net.into())),
//!     value: if high { LogicValue::High } else { LogicValue::Low },
//!     voltage: None, cause: None,
//! };
//! let mut dec = I2cDecoder::new(NetName("SDA".into()), NetName("SCL".into()));
//! dec.set_levels(Some(true), Some(true));
//! // SDA falls while SCL is high: START. Then SDA rises while SCL is high: STOP.
//! let events = dec.feed(&[edge(10, 0, "SDA", false), edge(20, 1, "SDA", true)]);
//! assert_eq!(events, vec![
//!     I2cEvent::Start { t: SimTime::from_ns(10) },
//!     I2cEvent::Stop { t: SimTime::from_ns(20) },
//! ]);
//! ```

use crate::error::HalError;
use crate::fidelity::FidelityReport;
use crate::ids::NetName;
use crate::observe::Edge;
use crate::units::{Hertz, Nanos, SimTime, When};
use std::collections::{BTreeMap, BTreeSet};

/// A 7-bit I2C target address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct I2cAddress(u8);

impl I2cAddress {
    /// A 7-bit address.
    ///
    /// # Errors
    ///
    /// [`HalError::OutOfRange`] above 0x7f. Ten-bit addressing is not
    /// represented by this type.
    ///
    /// ```
    /// assert!(qsi_hal::I2cAddress::seven_bit(0x48).is_ok());
    /// assert!(qsi_hal::I2cAddress::seven_bit(0x80).is_err());
    /// ```
    pub fn seven_bit(address: u8) -> Result<Self, HalError> {
        if address > 0x7f {
            return Err(HalError::OutOfRange {
                what: "7-bit I2C address".into(),
                value: i64::from(address),
                min: 0,
                max: 0x7f,
            });
        }
        Ok(Self(address))
    }

    /// The address.
    ///
    /// ```
    /// assert_eq!(qsi_hal::I2cAddress::seven_bit(0x48).unwrap().get(), 0x48);
    /// ```
    pub const fn get(self) -> u8 {
        self.0
    }

    /// The first byte on the wire: address and R/W bit.
    ///
    /// ```
    /// let a = qsi_hal::I2cAddress::seven_bit(0x48).unwrap();
    /// assert_eq!(a.wire_byte(false), 0x90);
    /// assert_eq!(a.wire_byte(true), 0x91);
    /// ```
    pub const fn wire_byte(self, read: bool) -> u8 {
        (self.0 << 1) | (read as u8)
    }
}

/// One part of a transfer; parts are joined by repeated STARTs.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum I2cOperation {
    /// Write these bytes.
    Write(Vec<u8>),
    /// Read this many bytes (the controller NACKs the last one).
    Read(usize),
}

/// A complete transfer: START, operations, STOP.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct I2cTransfer {
    /// The target address.
    pub address: I2cAddress,
    /// The operations, in order.
    pub operations: Vec<I2cOperation>,
}

/// What a completed transfer returned.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct I2cTransferResult {
    /// Bytes of each read operation, in order.
    pub reads: Vec<Vec<u8>>,
    /// Target time of START.
    pub start: SimTime,
    /// Target time of STOP.
    pub end: SimTime,
}

/// Timing of a bit-banged controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct I2cTiming {
    /// SCL frequency.
    pub frequency: Hertz,
    /// Longest clock stretch accepted before failing.
    pub stretch_timeout: Nanos,
}

impl Default for I2cTiming {
    fn default() -> Self {
        Self {
            frequency: Hertz(100_000),
            stretch_timeout: Nanos::from_ms(1),
        }
    }
}

/// A register-mapped target device to emulate.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RegisterDevice {
    /// Its 7-bit address.
    pub address: u8,
    /// Register address width in bytes (1 or 2).
    pub register_width: u8,
    /// Reset values.
    pub registers: BTreeMap<u16, u8>,
    /// Registers that ignore writes.
    pub read_only: BTreeSet<u16>,
    /// Delay before the device answers after power-up or reset.
    pub available_after: Nanos,
}

/// Faults on an I2C bus.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum I2cFault {
    /// SDA held low (a net fault).
    SdaStuckLow,
    /// SDA held high (a net fault).
    SdaStuckHigh,
    /// SCL held low (a net fault).
    SclStuckLow,
    /// SCL held high (a net fault).
    SclStuckHigh,
    /// SDA cut from the MCU pad (a net fault).
    SdaOpen,
    /// SCL cut from the MCU pad (a net fault).
    SclOpen,
    /// A device does not acknowledge its address.
    AddressNack,
    /// A device does not acknowledge data.
    DataNack,
    /// A device stretches the clock this long.
    ClockStretch(Nanos),
    /// Another controller wins arbitration.
    ArbitrationLoss,
    /// A device returns wrong data.
    BadData,
    /// A device disappears from the bus.
    Disconnect,
}

impl I2cFault {
    /// True for faults on the nets themselves; the others need a bus or
    /// device model.
    ///
    /// ```
    /// assert!(qsi_hal::I2cFault::SdaStuckLow.is_physical());
    /// assert!(!qsi_hal::I2cFault::AddressNack.is_physical());
    /// ```
    pub const fn is_physical(self) -> bool {
        matches!(
            self,
            I2cFault::SdaStuckLow
                | I2cFault::SdaStuckHigh
                | I2cFault::SclStuckLow
                | I2cFault::SclStuckHigh
                | I2cFault::SdaOpen
                | I2cFault::SclOpen
        )
    }
}

/// A bus event decoded from the lines.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum I2cEvent {
    /// START.
    Start {
        /// When SDA fell.
        t: SimTime,
    },
    /// Repeated START.
    RepeatedStart {
        /// When SDA fell.
        t: SimTime,
    },
    /// STOP.
    Stop {
        /// When SDA rose.
        t: SimTime,
    },
    /// Eight bits and the acknowledge bit.
    Byte {
        /// When the first bit was clocked.
        t: SimTime,
        /// The byte, most significant bit first.
        value: u8,
        /// SDA was low in the acknowledge slot.
        ack: bool,
    },
    /// A line was sampled while not at a logic level; the byte in
    /// progress is dropped.
    Undefined {
        /// When.
        t: SimTime,
        /// Which line.
        line: NetName,
    },
}

/// Stateful decoder of SDA/SCL edges.
#[derive(Clone, Debug)]
pub struct I2cDecoder {
    sda_net: NetName,
    scl_net: NetName,
    sda: Option<bool>,
    scl: Option<bool>,
    in_frame: bool,
    bits: u16,
    count: u8,
    byte_t: SimTime,
}

impl I2cDecoder {
    /// A decoder for these two nets, levels unknown.
    ///
    /// ```
    /// use qsi_hal::{I2cDecoder, NetName};
    /// let _ = I2cDecoder::new(NetName("SDA".into()), NetName("SCL".into()));
    /// ```
    pub fn new(sda: NetName, scl: NetName) -> Self {
        Self {
            sda_net: sda,
            scl_net: scl,
            sda: None,
            scl: None,
            in_frame: false,
            bits: 0,
            count: 0,
            byte_t: SimTime::ZERO,
        }
    }

    /// Set the current levels (from a sample) before feeding edges.
    ///
    /// ```
    /// use qsi_hal::{I2cDecoder, NetName};
    /// let mut d = I2cDecoder::new(NetName("SDA".into()), NetName("SCL".into()));
    /// d.set_levels(Some(true), Some(true));
    /// ```
    pub fn set_levels(&mut self, sda: Option<bool>, scl: Option<bool>) {
        self.sda = sda;
        self.scl = scl;
    }

    /// Decode edges of either line. Edges of other nets are ignored; the
    /// edges are ordered by time and sequence number first.
    ///
    /// ```
    /// use qsi_hal::{I2cDecoder, NetName};
    /// let mut d = I2cDecoder::new(NetName("SDA".into()), NetName("SCL".into()));
    /// assert!(d.feed(&[]).is_empty());
    /// ```
    pub fn feed(&mut self, edges: &[Edge]) -> Vec<I2cEvent> {
        let mut sorted: Vec<&Edge> = edges
            .iter()
            .filter(|e| e.is_on(&self.sda_net) || e.is_on(&self.scl_net))
            .collect();
        sorted.sort_by_key(|e| (e.t, e.seq));
        let mut out = Vec::new();
        for edge in sorted {
            let level = edge.value.as_bool();
            if edge.is_on(&self.sda_net) {
                let was = self.sda;
                self.sda = level;
                if self.scl == Some(true) {
                    match (was, level) {
                        (Some(true), Some(false)) => {
                            out.push(if self.in_frame {
                                I2cEvent::RepeatedStart { t: edge.t }
                            } else {
                                I2cEvent::Start { t: edge.t }
                            });
                            self.in_frame = true;
                            self.count = 0;
                            self.bits = 0;
                        }
                        (Some(false), Some(true)) => {
                            out.push(I2cEvent::Stop { t: edge.t });
                            self.in_frame = false;
                            self.count = 0;
                            self.bits = 0;
                        }
                        _ => {}
                    }
                }
            } else {
                let was = self.scl;
                self.scl = level;
                if was == Some(false) && level == Some(true) && self.in_frame {
                    self.clock_bit(edge.t, &mut out);
                }
            }
        }
        out
    }

    fn clock_bit(&mut self, t: SimTime, out: &mut Vec<I2cEvent>) {
        let Some(bit) = self.sda else {
            out.push(I2cEvent::Undefined {
                t,
                line: self.sda_net.clone(),
            });
            self.count = 0;
            self.bits = 0;
            return;
        };
        if self.count == 0 {
            self.byte_t = t;
        }
        if self.count < 8 {
            self.bits = (self.bits << 1) | u16::from(bit);
            self.count += 1;
        } else {
            out.push(I2cEvent::Byte {
                t: self.byte_t,
                value: (self.bits & 0xff) as u8,
                ack: !bit,
            });
            self.count = 0;
            self.bits = 0;
        }
    }
}

/// An I2C bus seen from the laboratory.
#[allow(async_fn_in_trait)]
pub trait I2cBus {
    /// The backend the bus runs on.
    type Backend;

    /// Which fidelity levels this bus reaches, and why not the others.
    fn fidelity(&self) -> FidelityReport;

    /// Attach an emulated target device.
    ///
    /// # Errors
    ///
    /// [`HalError::Unsupported`] unless the target has a device model.
    async fn attach_device(
        &mut self,
        lab: &mut Self::Backend,
        device: RegisterDevice,
    ) -> Result<(), HalError>;

    /// Run one transfer as controller.
    ///
    /// # Errors
    ///
    /// [`HalError::Bus`] for NACKs, a busy or undefined bus or a clock
    /// stretch timeout (the controller sends STOP first);
    /// [`HalError::Unsupported`] when the backend cannot do it.
    async fn transfer(
        &mut self,
        lab: &mut Self::Backend,
        transfer: &I2cTransfer,
    ) -> Result<I2cTransferResult, HalError>;

    /// Decode what the lines did since the last call.
    fn observe(&mut self, lab: &mut Self::Backend) -> Vec<I2cEvent>;

    /// Inject a fault at `when`, released after `duration` if given.
    ///
    /// # Errors
    ///
    /// [`HalError::Unsupported`] for a fault the backend cannot make.
    async fn fault(
        &mut self,
        lab: &mut Self::Backend,
        fault: I2cFault,
        when: When,
        duration: Option<Nanos>,
    ) -> Result<(), HalError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observe::LogicValue;

    fn edge(t: i64, seq: i64, net: &str, high: bool) -> Edge {
        Edge {
            t: SimTime::from_ns(t),
            seq,
            endpoint: format!("net:{net}"),
            net: Some(NetName(net.into())),
            value: if high {
                LogicValue::High
            } else {
                LogicValue::Low
            },
            voltage: None,
            cause: None,
        }
    }

    /// Edges of a controller sending `byte` with SDA `ack` in the 9th slot.
    fn byte_edges(start: i64, seq: &mut i64, byte: u8, ack_low: bool) -> Vec<Edge> {
        let mut out = Vec::new();
        let mut t = start;
        let mut push = |t: i64, net: &str, high: bool, out: &mut Vec<Edge>| {
            out.push(edge(t, *seq, net, high));
            *seq += 1;
        };
        for i in (0..8).rev() {
            push(t, "SDA", (byte >> i) & 1 == 1, &mut out);
            push(t + 5, "SCL", true, &mut out);
            push(t + 10, "SCL", false, &mut out);
            t += 10;
        }
        push(t, "SDA", !ack_low, &mut out);
        push(t + 5, "SCL", true, &mut out);
        push(t + 10, "SCL", false, &mut out);
        out
    }

    #[test]
    fn decodes_address_byte_and_ack() {
        let mut dec = I2cDecoder::new(NetName("SDA".into()), NetName("SCL".into()));
        dec.set_levels(Some(true), Some(true));
        let mut seq = 0;
        let mut edges = vec![edge(0, 0, "SDA", false), edge(5, 1, "SCL", false)];
        seq += 2;
        edges.extend(byte_edges(10, &mut seq, 0x90, true));
        let events = dec.feed(&edges);
        assert_eq!(events[0], I2cEvent::Start { t: SimTime::ZERO });
        assert_eq!(
            events[1],
            I2cEvent::Byte {
                t: SimTime::from_ns(15),
                value: 0x90,
                ack: true
            }
        );
    }

    #[test]
    fn repeated_start_and_undefined_bit() {
        let mut dec = I2cDecoder::new(NetName("SDA".into()), NetName("SCL".into()));
        dec.set_levels(Some(true), Some(true));
        let events = dec.feed(&[
            edge(0, 0, "SDA", false),
            edge(10, 1, "SCL", false),
            edge(20, 2, "SDA", true),
            edge(30, 3, "SCL", true),
            edge(40, 4, "SDA", false),
        ]);
        assert_eq!(
            events.last(),
            Some(&I2cEvent::RepeatedStart {
                t: SimTime::from_ns(40)
            })
        );
        let mut floaty = edge(50, 5, "SDA", false);
        floaty.value = LogicValue::Float;
        let events = dec.feed(&[edge(45, 4, "SCL", false), floaty, edge(60, 6, "SCL", true)]);
        assert!(matches!(events[..], [I2cEvent::Undefined { .. }]));
    }

    #[test]
    fn ignores_other_nets_and_sorts() {
        let mut dec = I2cDecoder::new(NetName("SDA".into()), NetName("SCL".into()));
        dec.set_levels(Some(true), Some(true));
        let events = dec.feed(&[
            edge(20, 2, "SDA", true),
            edge(5, 0, "PA3", false),
            edge(10, 1, "SDA", false),
        ]);
        assert_eq!(
            events,
            vec![
                I2cEvent::Start {
                    t: SimTime::from_ns(10)
                },
                I2cEvent::Stop {
                    t: SimTime::from_ns(20)
                }
            ]
        );
    }
}
