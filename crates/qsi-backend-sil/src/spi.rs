// e200 fork only. Not an upstream QEMU file.

//! A bit-banged SPI controller on board nets.
//!
//! As for I2C, the QEMU bridge has no DSPI or SPI device model, so this
//! controller only drives SCK, MOSI and the chip selects push-pull at
//! exact virtual times and samples MISO in the middle of each bit after
//! the sampling edge (a `CONTINUE` and a `SAMPLE` per bit, so it needs a
//! lockstep session). All four modes, both bit orders, 1 to 32 bit
//! frames and either chip-select polarity are supported.
//!
//! Fidelity reached (plan Phase 6): **edge-resolved** and
//! **fault-coupled** (a stuck or open MISO is what the controller reads).
//! A transfer is functional only if something on the board drives MISO.
//! Not reached: **routed transaction** (no DSPI model, so the pad mux to
//! a DSPI module is not exercised) and **hardware-correlated**. Device
//! emulation and transaction-level faults return
//! [`HalError::Unsupported`]. Without a MISO line a transfer returns no
//! received frames rather than invented ones.

use crate::backend::SilBackend;
use crate::inventory::NO_BUS_MODEL;
use qsi_client::FaultKind;
use qsi_hal::{
    BusError, Capability, DigitalDrive, DigitalIo, DigitalLevel, Edge, Fidelity, FidelityReport,
    HalError, LabBackend, Nanos, NetName, Owner, Pin, Signal, SimTime, SpiBus, SpiConfig,
    SpiDecoder, SpiDevice, SpiEvent, SpiFault, SpiNets, SpiTransferResult, When,
};
use std::collections::BTreeMap;

/// The board nets of one SPI bus.
#[derive(Clone, Copy, Debug)]
pub struct SpiLines<'a> {
    /// Clock.
    pub sck: &'a Signal,
    /// Controller out.
    pub mosi: &'a Signal,
    /// Controller in; sampled, never driven.
    pub miso: Option<&'a Signal>,
    /// Chip selects, by index.
    pub cs: &'a [Signal],
}

/// A bit-banged SPI controller owning SCK, MOSI and its chip selects.
pub struct SilSpi {
    sck: Pin,
    mosi: Pin,
    miso: Option<Signal>,
    cs: Vec<Pin>,
    decoders: Vec<Option<SpiDecoder>>,
    levels: BTreeMap<NetName, Option<bool>>,
    events: Vec<SpiEvent>,
    /// Host-side devices attached with [`SpiBus::attach_device`].
    devices: Vec<AttachedSpiDevice>,
}

struct AttachedSpiDevice {
    spec: SpiDevice,
    /// Remaining response frames after reset.
    responses: Vec<u32>,
}

fn net_of(signal: &Signal) -> Result<NetName, HalError> {
    signal
        .net
        .clone()
        .ok_or_else(|| HalError::InvalidArgument(format!("{signal} has no board net")))
}

impl SilSpi {
    /// Claim SCK, MOSI and the chip selects for `owner` and read the
    /// current levels of every line. Earlier edges of those nets are
    /// discarded.
    ///
    /// # Errors
    ///
    /// [`HalError::Unsupported`] without [`Capability::SpiBitBang`],
    /// [`HalError::InvalidArgument`] for no chip select or a line without
    /// a net, and claim errors (two lines on one net contend).
    pub async fn new(
        lab: &mut SilBackend,
        owner: &Owner,
        lines: SpiLines<'_>,
    ) -> Result<Self, HalError> {
        lab.capabilities().require(Capability::SpiBitBang)?;
        if lines.cs.is_empty() {
            return Err(HalError::InvalidArgument(
                "an SPI bus needs a chip select".into(),
            ));
        }
        let mut all: Vec<&Signal> = vec![lines.sck, lines.mosi];
        all.extend(lines.miso);
        all.extend(lines.cs.iter());
        for s in &all {
            net_of(s)?;
        }
        if let Some(miso) = lines.miso {
            if lines
                .cs
                .iter()
                .chain([lines.sck, lines.mosi])
                .any(|s| s.same_net(miso))
            {
                return Err(HalError::InvalidArgument(
                    "MISO shares a net with a driven line".into(),
                ));
            }
        }
        let sck = lab.claim(owner, lines.sck)?;
        let mosi = lab.claim(owner, lines.mosi)?;
        let cs = lines
            .cs
            .iter()
            .map(|s| lab.claim(owner, s))
            .collect::<Result<Vec<_>, _>>()?;
        let mut levels = BTreeMap::new();
        for s in &all {
            lab.take_edges(s);
            let state = lab.sample(s).await?;
            levels.insert(net_of(s)?, state.value.as_bool());
        }
        Ok(Self {
            sck,
            mosi,
            miso: lines.miso.cloned(),
            decoders: vec![None; cs.len()],
            cs,
            levels,
            events: Vec::new(),
            devices: Vec::new(),
        })
    }

    fn nets(&self, cs: usize) -> SpiNets {
        SpiNets {
            sck: self
                .sck
                .signal()
                .net
                .clone()
                .unwrap_or_else(|| NetName(String::new())),
            mosi: self
                .mosi
                .signal()
                .net
                .clone()
                .unwrap_or_else(|| NetName(String::new())),
            miso: self.miso.as_ref().and_then(|s| s.net.clone()),
            cs: self.cs[cs]
                .signal()
                .net
                .clone()
                .unwrap_or_else(|| NetName(String::new())),
        }
    }

    /// Feed every edge received so far to the decoders and the level
    /// tracker.
    fn pump(&mut self, lab: &mut SilBackend) {
        let mut signals: Vec<Signal> = vec![self.sck.signal().clone(), self.mosi.signal().clone()];
        signals.extend(self.miso.clone());
        signals.extend(self.cs.iter().map(|p| p.signal().clone()));
        let mut edges: Vec<Edge> = Vec::new();
        for s in &signals {
            edges.extend(lab.take_edges(s));
        }
        edges.sort_by_key(|e| (e.t, e.seq));
        for d in self.decoders.iter_mut().flatten() {
            self.events.extend(d.feed(&edges));
        }
        for e in &edges {
            if let Some(net) = &e.net {
                self.levels.insert(net.clone(), e.value.as_bool());
            }
        }
    }

    fn level_of(&self, signal: &Signal) -> Option<bool> {
        signal
            .net
            .as_ref()
            .and_then(|n| self.levels.get(n).copied().flatten())
    }

    async fn set(lab: &mut SilBackend, pin: &Pin, high: bool, t: SimTime) -> Result<(), HalError> {
        lab.drive(
            pin,
            DigitalDrive::PushPull(DigitalLevel::from_bit(u8::from(high))),
            When::At(t),
        )
        .await
    }

    async fn frames(
        &mut self,
        lab: &mut SilBackend,
        config: &SpiConfig,
        tx: &[u32],
        mut t: SimTime,
        rx: &mut Vec<u32>,
    ) -> Result<SimTime, HalError> {
        let half = config.frequency.period()?.half();
        let quarter = half.half();
        let idle = config.mode.cpol();
        for word in tx {
            let mut got = 0u32;
            for pos in config.wire_order() {
                let bit = (word >> pos) & 1 == 1;
                let sample_at = if config.mode.cpha() {
                    Self::set(lab, &self.sck, !idle, t.after(quarter)?).await?;
                    Self::set(lab, &self.mosi, bit, t.after(half)?).await?;
                    Self::set(lab, &self.sck, idle, t.after(half)?.after(quarter)?).await?;
                    t.after(Nanos::from_ns(2 * half.as_ns()))?
                } else {
                    Self::set(lab, &self.mosi, bit, t.after(quarter)?).await?;
                    Self::set(lab, &self.sck, !idle, t.after(half)?).await?;
                    let s = t.after(half)?.after(quarter)?;
                    Self::set(
                        lab,
                        &self.sck,
                        idle,
                        t.after(Nanos::from_ns(2 * half.as_ns()))?,
                    )
                    .await?;
                    s
                };
                if let Some(miso) = self.miso.clone() {
                    lab.synchronize(Some(sample_at)).await?;
                    let state = lab.sample(&miso).await?;
                    let level = state.value.as_bool().ok_or_else(|| {
                        HalError::Bus(BusError::Undefined {
                            line: miso.name.to_string(),
                            value: state.value.as_str().to_string(),
                        })
                    })?;
                    got |= u32::from(level) << pos;
                }
                t = t.after(Nanos::from_ns(2 * half.as_ns()))?;
            }
            if self.miso.is_some() {
                rx.push(got);
            }
        }
        Ok(t)
    }
}

impl SpiBus for SilSpi {
    type Backend = SilBackend;

    fn fidelity(&self) -> FidelityReport {
        FidelityReport::new()
            .reached(Fidelity::Transaction)
            .reached(Fidelity::EdgeResolved)
            .reached(Fidelity::FaultCoupled)
            .missing(
                Fidelity::RoutedTransaction,
                "QEMU models no DSPI/SPI peripheral; transfers reach the guest only as GPIO \
                 pad levels, so pad muxing to a DSPI module is not exercised",
            )
            .missing(
                Fidelity::HardwareCorrelated,
                "no physical measurements are attached",
            )
    }

    async fn attach_device(
        &mut self,
        _lab: &mut SilBackend,
        device: SpiDevice,
    ) -> Result<(), HalError> {
        // Implements: SRS021
        if self
            .devices
            .iter()
            .any(|d| d.spec.chip_select == device.chip_select)
        {
            return Err(HalError::InvalidArgument(format!(
                "SPI chip select {} is already attached",
                device.chip_select
            )));
        }
        let responses = device.responses.clone();
        self.devices.push(AttachedSpiDevice {
            spec: device,
            responses,
        });
        Ok(())
    }

    async fn transfer(
        &mut self,
        lab: &mut SilBackend,
        cs: usize,
        config: &SpiConfig,
        tx: &[u32],
    ) -> Result<SpiTransferResult, HalError> {
        config.validate()?;
        if cs >= self.cs.len() {
            return Err(HalError::OutOfRange {
                what: "chip select index".into(),
                value: i64::try_from(cs).unwrap_or(i64::MAX),
                min: 0,
                max: i64::try_from(self.cs.len()).unwrap_or(i64::MAX) - 1,
            });
        }
        if let Some(dev) = self.devices.iter_mut().find(|d| d.spec.chip_select == cs) {
            // Implements: SRS021
            let now = lab.now();
            let end = now.after(dev.spec.latency)?;
            let mut rx = Vec::with_capacity(tx.len());
            for _ in tx {
                rx.push(dev.responses.first().copied().unwrap_or(0));
                if !dev.responses.is_empty() {
                    dev.responses.remove(0);
                }
            }
            return Ok(SpiTransferResult {
                rx,
                start: now,
                end,
            });
        }
        lab.capabilities().require(Capability::SpiBitBang)?;
        let width = (1u64 << config.bits) - 1;
        if let Some(w) = tx.iter().find(|w| u64::from(**w) > width) {
            return Err(HalError::OutOfRange {
                what: format!("{}-bit SPI frame", config.bits),
                value: i64::from(*w),
                min: 0,
                max: i64::try_from(width).unwrap_or(i64::MAX),
            });
        }
        let half = config.frequency.period()?.half();
        let quarter = half.half();
        if quarter.as_ns() < 1 {
            return Err(HalError::OutOfRange {
                what: "SPI frequency in Hz".into(),
                value: i64::try_from(config.frequency.0).unwrap_or(i64::MAX),
                min: 1,
                max: 250_000_000,
            });
        }
        // Decoders see the lines from their current levels on.
        self.pump(lab);
        let mut decoder = SpiDecoder::new(self.nets(cs), *config);
        decoder.set_levels(
            self.level_of(self.sck.signal()),
            self.level_of(self.mosi.signal()),
            self.miso.as_ref().and_then(|m| self.level_of(m)),
            self.level_of(self.cs[cs].signal()),
        );
        self.decoders[cs] = Some(decoder);

        let active = config.cs_polarity.active_level();
        let t0 = lab.now();
        let setup = t0.after(quarter)?;
        Self::set(lab, &self.sck, config.mode.cpol(), setup).await?;
        for (i, pin) in self.cs.iter().enumerate() {
            if i != cs {
                // Other devices stay deselected; their polarity is the
                // caller's, assumed equal to this transfer's.
                Self::set(lab, pin, !active, setup).await?;
            }
        }
        let start = t0.after(half)?;
        Self::set(lab, &self.cs[cs], active, start).await?;
        let mut rx = Vec::with_capacity(tx.len());
        let result = self.frames(lab, config, tx, start, &mut rx).await;
        let t = match &result {
            Ok(t) => *t,
            Err(_) => lab.now(),
        };
        let end = t.max(lab.now()).after(quarter)?;
        Self::set(lab, &self.cs[cs], !active, end).await?;
        lab.synchronize(Some(end.after(quarter)?)).await?;
        result?;
        Ok(SpiTransferResult { rx, start, end })
    }

    fn observe(&mut self, lab: &mut SilBackend) -> Vec<SpiEvent> {
        self.pump(lab);
        std::mem::take(&mut self.events)
    }

    async fn fault(
        &mut self,
        lab: &mut SilBackend,
        fault: SpiFault,
        when: When,
        duration: Option<Nanos>,
    ) -> Result<(), HalError> {
        let miso = || {
            self.miso
                .clone()
                .ok_or_else(|| HalError::InvalidArgument("this bus has no MISO line".into()))
        };
        let (signal, kind) = match fault {
            SpiFault::MisoStuckLow => (miso()?, FaultKind::StuckLow),
            SpiFault::MisoStuckHigh => (miso()?, FaultKind::StuckHigh),
            SpiFault::MisoOpen => (miso()?, FaultKind::Open),
            SpiFault::SckStuckLow => (self.sck.signal().clone(), FaultKind::StuckLow),
            SpiFault::SckStuckHigh => (self.sck.signal().clone(), FaultKind::StuckHigh),
            SpiFault::MosiStuckLow => (self.mosi.signal().clone(), FaultKind::StuckLow),
            SpiFault::MosiStuckHigh => (self.mosi.signal().clone(), FaultKind::StuckHigh),
            _ => {
                return Err(HalError::Unsupported {
                    capability: Capability::SpiDevice,
                    reason: format!("{fault:?} needs a device model; {NO_BUS_MODEL}"),
                })
            }
        };
        match duration {
            Some(d) => lab.fault_for(&signal, kind, None, when, d).await,
            None => lab.fault(&signal, kind, None, when).await,
        }
    }
}
