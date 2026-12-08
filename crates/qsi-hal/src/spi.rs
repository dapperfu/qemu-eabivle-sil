// e200 fork only. Not an upstream QEMU file.

//! SPI: configuration, transfers, devices, faults and a decoder for
//! SCK/MOSI/MISO/CS edges.
//!
//! | Mode | CPOL | CPHA | Sampling edge |
//! | --- | --- | --- | --- |
//! | 0 | 0 | 0 | Rising |
//! | 1 | 0 | 1 | Falling |
//! | 2 | 1 | 0 | Falling |
//! | 3 | 1 | 1 | Rising |
//!
//! ```
//! use qsi_hal::SpiMode;
//!
//! assert!(SpiMode::Mode0.samples_on_rising());
//! assert!(!SpiMode::Mode1.samples_on_rising());
//! assert!(!SpiMode::Mode2.samples_on_rising());
//! assert!(SpiMode::Mode3.samples_on_rising());
//! ```

use crate::error::HalError;
use crate::fidelity::FidelityReport;
use crate::ids::NetName;
use crate::observe::Edge;
use crate::units::{Hertz, Nanos, SimTime, When};

/// SPI clock mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SpiMode {
    /// CPOL 0, CPHA 0.
    Mode0,
    /// CPOL 0, CPHA 1.
    Mode1,
    /// CPOL 1, CPHA 0.
    Mode2,
    /// CPOL 1, CPHA 1.
    Mode3,
}

impl SpiMode {
    /// Idle clock level is high.
    ///
    /// ```
    /// assert!(qsi_hal::SpiMode::Mode2.cpol());
    /// ```
    pub const fn cpol(self) -> bool {
        matches!(self, SpiMode::Mode2 | SpiMode::Mode3)
    }

    /// Data is sampled on the second clock edge of a bit.
    ///
    /// ```
    /// assert!(qsi_hal::SpiMode::Mode1.cpha());
    /// ```
    pub const fn cpha(self) -> bool {
        matches!(self, SpiMode::Mode1 | SpiMode::Mode3)
    }

    /// True when data is sampled on the rising clock edge.
    ///
    /// ```
    /// assert!(qsi_hal::SpiMode::Mode0.samples_on_rising());
    /// ```
    pub const fn samples_on_rising(self) -> bool {
        self.cpol() == self.cpha()
    }

    /// From a mode number.
    ///
    /// # Errors
    ///
    /// [`HalError::OutOfRange`] above 3.
    ///
    /// ```
    /// assert_eq!(qsi_hal::SpiMode::from_number(3).unwrap(), qsi_hal::SpiMode::Mode3);
    /// assert!(qsi_hal::SpiMode::from_number(4).is_err());
    /// ```
    pub fn from_number(n: u8) -> Result<Self, HalError> {
        Ok(match n {
            0 => SpiMode::Mode0,
            1 => SpiMode::Mode1,
            2 => SpiMode::Mode2,
            3 => SpiMode::Mode3,
            _ => {
                return Err(HalError::OutOfRange {
                    what: "SPI mode".into(),
                    value: i64::from(n),
                    min: 0,
                    max: 3,
                })
            }
        })
    }
}

/// Bit order within a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BitOrder {
    /// Most significant bit first.
    MsbFirst,
    /// Least significant bit first.
    LsbFirst,
}

/// Chip-select polarity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChipSelectPolarity {
    /// Selected while low.
    ActiveLow,
    /// Selected while high.
    ActiveHigh,
}

impl ChipSelectPolarity {
    /// The level that selects.
    ///
    /// ```
    /// assert!(!qsi_hal::ChipSelectPolarity::ActiveLow.active_level());
    /// ```
    pub const fn active_level(self) -> bool {
        matches!(self, ChipSelectPolarity::ActiveHigh)
    }
}

/// Frame format and timing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SpiConfig {
    /// Clock mode.
    pub mode: SpiMode,
    /// Clock frequency.
    pub frequency: Hertz,
    /// Bits per frame, 1 to 32.
    pub bits: u8,
    /// Bit order.
    pub order: BitOrder,
    /// Chip-select polarity.
    pub cs_polarity: ChipSelectPolarity,
}

impl SpiConfig {
    /// Check the frame width and clock.
    ///
    /// # Errors
    ///
    /// [`HalError::OutOfRange`] for a width outside 1 to 32 or a bad
    /// frequency.
    ///
    /// ```
    /// use qsi_hal::{BitOrder, ChipSelectPolarity, Hertz, SpiConfig, SpiMode};
    /// let mut c = SpiConfig { mode: SpiMode::Mode0, frequency: Hertz(1_000_000), bits: 8,
    ///     order: BitOrder::MsbFirst, cs_polarity: ChipSelectPolarity::ActiveLow };
    /// assert!(c.validate().is_ok());
    /// c.bits = 33;
    /// assert!(c.validate().is_err());
    /// ```
    pub fn validate(&self) -> Result<(), HalError> {
        if self.bits == 0 || self.bits > 32 {
            return Err(HalError::OutOfRange {
                what: "SPI frame width in bits".into(),
                value: i64::from(self.bits),
                min: 1,
                max: 32,
            });
        }
        self.frequency.period().map(|_| ())
    }

    /// The bit positions of a frame in wire order.
    ///
    /// ```
    /// use qsi_hal::{BitOrder, ChipSelectPolarity, Hertz, SpiConfig, SpiMode};
    /// let c = SpiConfig { mode: SpiMode::Mode0, frequency: Hertz(1), bits: 3,
    ///     order: BitOrder::LsbFirst, cs_polarity: ChipSelectPolarity::ActiveLow };
    /// assert_eq!(c.wire_order(), vec![0, 1, 2]);
    /// ```
    pub fn wire_order(&self) -> Vec<u8> {
        match self.order {
            BitOrder::MsbFirst => (0..self.bits).rev().collect(),
            BitOrder::LsbFirst => (0..self.bits).collect(),
        }
    }
}

/// What a completed transfer returned.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SpiTransferResult {
    /// One received frame per transmitted frame.
    pub rx: Vec<u32>,
    /// Target time chip select was asserted.
    pub start: SimTime,
    /// Target time chip select was released.
    pub end: SimTime,
}

/// An emulated SPI device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpiDevice {
    /// Chip select index on the bus.
    pub chip_select: usize,
    /// The frame format it expects.
    pub config: SpiConfig,
    /// Frames it shifts out, in order, after reset.
    pub responses: Vec<u32>,
    /// Delay before its first response.
    pub latency: Nanos,
}

/// Faults on an SPI bus.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SpiFault {
    /// MISO held low (a net fault).
    MisoStuckLow,
    /// MISO held high (a net fault).
    MisoStuckHigh,
    /// MISO cut from the MCU pad (a net fault).
    MisoOpen,
    /// SCK held low (a net fault).
    SckStuckLow,
    /// SCK held high (a net fault).
    SckStuckHigh,
    /// MOSI held low (a net fault).
    MosiStuckLow,
    /// MOSI held high (a net fault).
    MosiStuckHigh,
    /// MOSI bits flipped in flight.
    MosiCorruption,
    /// The device answers wrong data.
    WrongResponse,
    /// The device ignores its chip select.
    MissingChipSelect,
    /// Two devices answer at once.
    ChipSelectContention,
    /// The device disappears.
    DeviceDisconnect,
    /// The device answers late.
    DelayedResponse(Nanos),
}

impl SpiFault {
    /// True for faults on the nets themselves.
    ///
    /// ```
    /// assert!(qsi_hal::SpiFault::MisoStuckLow.is_physical());
    /// assert!(!qsi_hal::SpiFault::WrongResponse.is_physical());
    /// ```
    pub const fn is_physical(self) -> bool {
        matches!(
            self,
            SpiFault::MisoStuckLow
                | SpiFault::MisoStuckHigh
                | SpiFault::MisoOpen
                | SpiFault::SckStuckLow
                | SpiFault::SckStuckHigh
                | SpiFault::MosiStuckLow
                | SpiFault::MosiStuckHigh
        )
    }
}

/// A bus event decoded from the lines.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SpiEvent {
    /// Chip select asserted.
    Select {
        /// When.
        t: SimTime,
    },
    /// Chip select released.
    Deselect {
        /// When.
        t: SimTime,
        /// Bits clocked after the last whole frame.
        partial_bits: u8,
    },
    /// One whole frame.
    Frame {
        /// When its first bit was sampled.
        t: SimTime,
        /// MOSI frame value.
        mosi: u32,
        /// MISO frame value, `None` without a MISO line.
        miso: Option<u32>,
    },
    /// A line was sampled while not at a logic level.
    Undefined {
        /// When.
        t: SimTime,
        /// Which line.
        line: NetName,
    },
}

/// The nets of one SPI bus.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SpiNets {
    /// Clock.
    pub sck: NetName,
    /// Controller out.
    pub mosi: NetName,
    /// Controller in, if wired.
    pub miso: Option<NetName>,
    /// Chip select.
    pub cs: NetName,
}

/// Stateful decoder of SPI edges for one chip select.
#[derive(Clone, Debug)]
pub struct SpiDecoder {
    nets: SpiNets,
    config: SpiConfig,
    sck: Option<bool>,
    mosi: Option<bool>,
    miso: Option<bool>,
    cs: Option<bool>,
    mosi_bits: u32,
    miso_bits: u32,
    count: u8,
    frame_t: SimTime,
}

impl SpiDecoder {
    /// A decoder for these nets and frame format, levels unknown.
    ///
    /// ```
    /// use qsi_hal::{BitOrder, ChipSelectPolarity, Hertz, NetName, SpiConfig, SpiDecoder, SpiMode, SpiNets};
    /// let nets = SpiNets { sck: NetName("SCK".into()), mosi: NetName("MOSI".into()),
    ///     miso: None, cs: NetName("CS".into()) };
    /// let cfg = SpiConfig { mode: SpiMode::Mode0, frequency: Hertz(1_000_000), bits: 8,
    ///     order: BitOrder::MsbFirst, cs_polarity: ChipSelectPolarity::ActiveLow };
    /// let _ = SpiDecoder::new(nets, cfg);
    /// ```
    pub fn new(nets: SpiNets, config: SpiConfig) -> Self {
        Self {
            nets,
            config,
            sck: None,
            mosi: None,
            miso: None,
            cs: None,
            mosi_bits: 0,
            miso_bits: 0,
            count: 0,
            frame_t: SimTime::ZERO,
        }
    }

    /// Set the current levels before feeding edges.
    ///
    /// ```
    /// # use qsi_hal::{BitOrder, ChipSelectPolarity, Hertz, NetName, SpiConfig, SpiDecoder, SpiMode, SpiNets};
    /// # let nets = SpiNets { sck: NetName("SCK".into()), mosi: NetName("MOSI".into()),
    /// #     miso: None, cs: NetName("CS".into()) };
    /// # let cfg = SpiConfig { mode: SpiMode::Mode0, frequency: Hertz(1_000_000), bits: 8,
    /// #     order: BitOrder::MsbFirst, cs_polarity: ChipSelectPolarity::ActiveLow };
    /// let mut d = SpiDecoder::new(nets, cfg);
    /// d.set_levels(Some(false), None, None, Some(true));
    /// ```
    pub fn set_levels(
        &mut self,
        sck: Option<bool>,
        mosi: Option<bool>,
        miso: Option<bool>,
        cs: Option<bool>,
    ) {
        self.sck = sck;
        self.mosi = mosi;
        self.miso = miso;
        self.cs = cs;
    }

    fn selected(&self) -> bool {
        self.cs == Some(self.config.cs_polarity.active_level())
    }

    /// Decode edges; edges of other nets are ignored.
    ///
    /// ```
    /// # use qsi_hal::{BitOrder, ChipSelectPolarity, Hertz, NetName, SpiConfig, SpiDecoder, SpiMode, SpiNets};
    /// # let nets = SpiNets { sck: NetName("SCK".into()), mosi: NetName("MOSI".into()),
    /// #     miso: None, cs: NetName("CS".into()) };
    /// # let cfg = SpiConfig { mode: SpiMode::Mode0, frequency: Hertz(1_000_000), bits: 8,
    /// #     order: BitOrder::MsbFirst, cs_polarity: ChipSelectPolarity::ActiveLow };
    /// let mut d = SpiDecoder::new(nets, cfg);
    /// assert!(d.feed(&[]).is_empty());
    /// ```
    pub fn feed(&mut self, edges: &[Edge]) -> Vec<SpiEvent> {
        let mut sorted: Vec<&Edge> = edges.iter().collect();
        sorted.sort_by_key(|e| (e.t, e.seq));
        let mut out = Vec::new();
        for edge in sorted {
            let level = edge.value.as_bool();
            if edge.is_on(&self.nets.cs) {
                let was = self.selected();
                self.cs = level;
                let now = self.selected();
                if !was && now {
                    out.push(SpiEvent::Select { t: edge.t });
                    self.reset_frame();
                } else if was && !now {
                    out.push(SpiEvent::Deselect {
                        t: edge.t,
                        partial_bits: self.count,
                    });
                    self.reset_frame();
                }
            } else if edge.is_on(&self.nets.mosi) {
                self.mosi = level;
            } else if self.nets.miso.as_ref().is_some_and(|m| edge.is_on(m)) {
                self.miso = level;
            } else if edge.is_on(&self.nets.sck) {
                let was = self.sck;
                self.sck = level;
                let sampling = match (was, level) {
                    (Some(false), Some(true)) => self.config.mode.samples_on_rising(),
                    (Some(true), Some(false)) => !self.config.mode.samples_on_rising(),
                    _ => false,
                };
                if sampling && self.selected() {
                    self.sample(edge.t, &mut out);
                }
            }
        }
        out
    }

    fn reset_frame(&mut self) {
        self.count = 0;
        self.mosi_bits = 0;
        self.miso_bits = 0;
    }

    fn sample(&mut self, t: SimTime, out: &mut Vec<SpiEvent>) {
        let Some(mosi) = self.mosi else {
            out.push(SpiEvent::Undefined {
                t,
                line: self.nets.mosi.clone(),
            });
            self.reset_frame();
            return;
        };
        let miso = match &self.nets.miso {
            Some(net) => match self.miso {
                Some(level) => Some(level),
                None => {
                    out.push(SpiEvent::Undefined {
                        t,
                        line: net.clone(),
                    });
                    self.reset_frame();
                    return;
                }
            },
            None => None,
        };
        if self.count == 0 {
            self.frame_t = t;
        }
        let pos = self.config.wire_order()[usize::from(self.count)];
        self.mosi_bits |= u32::from(mosi) << pos;
        self.miso_bits |= u32::from(miso.unwrap_or(false)) << pos;
        self.count += 1;
        if self.count == self.config.bits {
            out.push(SpiEvent::Frame {
                t: self.frame_t,
                mosi: self.mosi_bits,
                miso: self.nets.miso.as_ref().map(|_| self.miso_bits),
            });
            self.reset_frame();
        }
    }
}

/// An SPI bus seen from the laboratory.
#[allow(async_fn_in_trait)]
pub trait SpiBus {
    /// The backend the bus runs on.
    type Backend;

    /// Which fidelity levels this bus reaches, and why not the others.
    fn fidelity(&self) -> FidelityReport;

    /// Attach an emulated device.
    ///
    /// # Errors
    ///
    /// [`HalError::Unsupported`] unless the target has a device model.
    async fn attach_device(
        &mut self,
        lab: &mut Self::Backend,
        device: SpiDevice,
    ) -> Result<(), HalError>;

    /// Run one transfer as controller on chip select `cs`.
    ///
    /// # Errors
    ///
    /// [`HalError::Bus`] for an undefined MISO level,
    /// [`HalError::Unsupported`] when the backend cannot do it.
    async fn transfer(
        &mut self,
        lab: &mut Self::Backend,
        cs: usize,
        config: &SpiConfig,
        tx: &[u32],
    ) -> Result<SpiTransferResult, HalError>;

    /// Decode what the lines did since the last call.
    fn observe(&mut self, lab: &mut Self::Backend) -> Vec<SpiEvent>;

    /// Inject a fault at `when`, released after `duration` if given.
    ///
    /// # Errors
    ///
    /// [`HalError::Unsupported`] for a fault the backend cannot make.
    async fn fault(
        &mut self,
        lab: &mut Self::Backend,
        fault: SpiFault,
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

    fn nets() -> SpiNets {
        SpiNets {
            sck: NetName("SCK".into()),
            mosi: NetName("MOSI".into()),
            miso: Some(NetName("MISO".into())),
            cs: NetName("CS".into()),
        }
    }

    fn cfg(mode: SpiMode, order: BitOrder) -> SpiConfig {
        SpiConfig {
            mode,
            frequency: Hertz(1_000_000),
            bits: 4,
            order,
            cs_polarity: ChipSelectPolarity::ActiveLow,
        }
    }

    /// Controller edges for one frame: data set on the shifting edge,
    /// MISO mirrors MOSI inverted.
    fn frame(mode: SpiMode, order: BitOrder, value: u32) -> Vec<Edge> {
        let c = cfg(mode, order);
        let idle = mode.cpol();
        let mut seq = 0;
        let mut t = 0;
        let mut out = Vec::new();
        let mut push = |t: i64, net: &str, high: bool, out: &mut Vec<Edge>| {
            out.push(edge(t, seq, net, high));
            seq += 1;
        };
        push(t, "CS", false, &mut out);
        for pos in c.wire_order() {
            let bit = (value >> pos) & 1 == 1;
            t += 10;
            if mode.cpha() {
                push(t, "SCK", !idle, &mut out);
            }
            push(t + 1, "MOSI", bit, &mut out);
            push(t + 1, "MISO", !bit, &mut out);
            if mode.cpha() {
                push(t + 5, "SCK", idle, &mut out);
            } else {
                push(t + 5, "SCK", !idle, &mut out);
                push(t + 9, "SCK", idle, &mut out);
            }
        }
        push(t + 20, "CS", true, &mut out);
        out
    }

    #[test]
    fn every_mode_and_order_decodes() {
        for mode in [
            SpiMode::Mode0,
            SpiMode::Mode1,
            SpiMode::Mode2,
            SpiMode::Mode3,
        ] {
            for order in [BitOrder::MsbFirst, BitOrder::LsbFirst] {
                let mut d = SpiDecoder::new(nets(), cfg(mode, order));
                d.set_levels(Some(mode.cpol()), Some(false), Some(false), Some(true));
                let events = d.feed(&frame(mode, order, 0b1010));
                let frames: Vec<_> = events
                    .iter()
                    .filter_map(|e| match e {
                        SpiEvent::Frame { mosi, miso, .. } => Some((*mosi, *miso)),
                        _ => None,
                    })
                    .collect();
                assert_eq!(frames, vec![(0b1010, Some(0b0101))], "{mode:?} {order:?}");
                assert!(matches!(
                    events.last(),
                    Some(SpiEvent::Deselect {
                        partial_bits: 0,
                        ..
                    })
                ));
            }
        }
    }

    #[test]
    fn ignores_clock_while_deselected() {
        let mut d = SpiDecoder::new(nets(), cfg(SpiMode::Mode0, BitOrder::MsbFirst));
        d.set_levels(Some(false), Some(true), Some(true), Some(true));
        let events = d.feed(&[edge(1, 0, "SCK", true), edge(2, 1, "SCK", false)]);
        assert!(events.is_empty());
    }
}
