// e200 fork only. Not an upstream QEMU file.

//! A bit-banged I2C controller on two board nets.
//!
//! The QEMU bridge has no I2C bus or device model (`hw/misc/e200_sil.c`
//! advertises no bus and protocol v2 has no bus messages). What it does
//! have is honest physical access: open-drain drives on the SDA and SCL
//! nets at exact virtual times, and samples of the resolved nets. This
//! controller uses only that:
//!
//! - every SDA/SCL change is a timed `DRIVE` (`strong` 0 for low,
//!   `release` for high, so the board's pull-ups decide the high level);
//! - every bit the controller reads (ACK slots, read data, clock
//!   stretching) is a `CONTINUE` to the middle of the SCL high phase and
//!   a `SAMPLE`, so it needs a lockstep session.
//!
//! Fidelity reached (plan Phase 6): **edge-resolved** (every transition
//! is an `OBSERVE` in virtual time) and **fault-coupled** (a net fault on
//! SDA/SCL is what the controller reads). A transfer is functional only
//! if something on the board answers on the nets (a firmware target on
//! GPIO pads, or another board part); with nothing there the address is
//! NACKed, as on hardware. Not reached: **routed transaction** (no I2C
//! peripheral model, so pad muxing to an I2C module is not exercised)
//! and **hardware-correlated**. Host-side [`RegisterDevice`] models answer
//! controller transfers at transaction fidelity without QEMU bus models.
//! Transaction-level faults that need a live target still return
//! [`HalError::Unsupported`] when no device is attached.

use crate::backend::SilBackend;
use crate::inventory::NO_BUS_MODEL;
use qsi_client::FaultKind;
use qsi_hal::{
    BusError, Capability, DigitalDrive, DigitalIo, Fidelity, FidelityReport, HalError, I2cBus,
    I2cDecoder, I2cEvent, I2cFault, I2cOperation, I2cTiming, I2cTransfer, I2cTransferResult,
    LabBackend, Nanos, Owner, Pin, RegisterDevice, Signal, SimTime, When,
};
use std::collections::BTreeMap;

/// A bit-banged I2C controller owning its SDA and SCL nets.
pub struct SilI2c {
    sda: Pin,
    scl: Pin,
    timing: I2cTiming,
    half: Nanos,
    quarter: Nanos,
    /// Target time SCL last went low: start of the next bit slot.
    slot: SimTime,
    decoder: I2cDecoder,
    /// Host-side register-map targets attached with [`I2cBus::attach_device`].
    devices: Vec<AttachedI2cDevice>,
}

struct AttachedI2cDevice {
    spec: RegisterDevice,
    /// Live register contents (reset from `spec.registers`).
    regs: BTreeMap<u16, u8>,
    /// Next register address for a read or sequential write.
    pointer: u16,
}

impl SilI2c {
    /// Claim `sda` and `scl` for `owner` and read their current levels.
    /// Edges of those nets received before this call are discarded.
    ///
    /// # Errors
    ///
    /// [`HalError::Unsupported`] without [`Capability::I2cBitBang`],
    /// [`HalError::InvalidArgument`] when a line has no net or both are
    /// the same net, [`HalError::OutOfRange`] for a frequency whose
    /// quarter period is under 1 ns, and claim errors.
    pub async fn new(
        lab: &mut SilBackend,
        owner: &Owner,
        sda: &Signal,
        scl: &Signal,
        timing: I2cTiming,
    ) -> Result<Self, HalError> {
        lab.capabilities().require(Capability::I2cBitBang)?;
        let sda_net = sda
            .net
            .clone()
            .ok_or_else(|| HalError::InvalidArgument(format!("{sda} has no board net")))?;
        let scl_net = scl
            .net
            .clone()
            .ok_or_else(|| HalError::InvalidArgument(format!("{scl} has no board net")))?;
        if sda.same_net(scl) {
            return Err(HalError::InvalidArgument(
                "SDA and SCL are the same net".into(),
            ));
        }
        let half = timing.frequency.period()?.half();
        let quarter = half.half();
        if quarter.as_ns() < 1 {
            return Err(HalError::OutOfRange {
                what: "I2C frequency in Hz".into(),
                value: i64::try_from(timing.frequency.0).unwrap_or(i64::MAX),
                min: 1,
                max: 250_000_000,
            });
        }
        let sda_pin = lab.claim(owner, sda)?;
        let scl_pin = lab.claim(owner, scl)?;
        lab.take_edges(sda);
        lab.take_edges(scl);
        let s = lab.sample(sda).await?;
        let c = lab.sample(scl).await?;
        let mut decoder = I2cDecoder::new(sda_net, scl_net);
        decoder.set_levels(s.value.as_bool(), c.value.as_bool());
        Ok(Self {
            sda: sda_pin,
            scl: scl_pin,
            timing,
            half,
            quarter,
            slot: lab.now(),
            decoder,
            devices: Vec::new(),
        })
    }

    fn device_mut(&mut self, address: u8) -> Option<&mut AttachedI2cDevice> {
        self.devices.iter_mut().find(|d| d.spec.address == address)
    }

    fn serve_attached(
        &mut self,
        transfer: &I2cTransfer,
        now: SimTime,
    ) -> Result<Option<I2cTransferResult>, HalError> {
        let addr = transfer.address.get();
        let Some(dev) = self.device_mut(addr) else {
            return Ok(None);
        };
        if now.as_ns() < dev.spec.available_after.as_ns() {
            return Err(HalError::Bus(BusError::AddressNack {
                address: u16::from(addr),
            }));
        }
        let width = usize::from(dev.spec.register_width.max(1));
        let mut reads = Vec::new();
        for op in &transfer.operations {
            match op {
                I2cOperation::Write(bytes) => {
                    if bytes.is_empty() {
                        continue;
                    }
                    if bytes.len() >= width {
                        let mut reg = 0u16;
                        for (i, b) in bytes.iter().take(width).enumerate() {
                            reg |= u16::from(*b) << (8 * (width - 1 - i));
                        }
                        dev.pointer = reg;
                        for (i, b) in bytes.iter().skip(width).enumerate() {
                            let a = dev.pointer.saturating_add(i as u16);
                            if !dev.spec.read_only.contains(&a) {
                                *dev.regs.entry(a).or_insert(0) = *b;
                            }
                        }
                        if bytes.len() > width {
                            dev.pointer = dev
                                .pointer
                                .saturating_add((bytes.len() - width) as u16);
                        }
                    } else {
                        for (i, b) in bytes.iter().enumerate() {
                            let a = dev.pointer.saturating_add(i as u16);
                            if !dev.spec.read_only.contains(&a) {
                                *dev.regs.entry(a).or_insert(0) = *b;
                            }
                        }
                        dev.pointer = dev.pointer.saturating_add(bytes.len() as u16);
                    }
                }
                I2cOperation::Read(n) => {
                    let mut chunk = Vec::with_capacity(*n);
                    for i in 0..*n {
                        let a = dev.pointer.saturating_add(i as u16);
                        chunk.push(*dev.regs.get(&a).unwrap_or(&0));
                    }
                    dev.pointer = dev.pointer.saturating_add(*n as u16);
                    reads.push(chunk);
                }
            }
        }
        Ok(Some(I2cTransferResult {
            reads,
            start: now,
            end: now,
        }))
    }

    /// The SDA pin.
    pub fn sda(&self) -> &Pin {
        &self.sda
    }

    /// The SCL pin.
    pub fn scl(&self) -> &Pin {
        &self.scl
    }

    async fn set(lab: &mut SilBackend, pin: &Pin, high: bool, t: SimTime) -> Result<(), HalError> {
        let drive = if high {
            DigitalDrive::Release
        } else {
            DigitalDrive::OpenDrainLow
        };
        lab.drive(pin, drive, When::At(t)).await
    }

    async fn level(lab: &mut SilBackend, pin: &Pin) -> Result<bool, HalError> {
        let state = lab.sample(pin.signal()).await?;
        state.value.as_bool().ok_or_else(|| {
            HalError::Bus(BusError::Undefined {
                line: pin.signal().name.to_string(),
                value: state.value.as_str().to_string(),
            })
        })
    }

    fn at(&self, base: SimTime, d: Nanos) -> Result<SimTime, HalError> {
        base.after(d)
    }

    async fn start(&mut self, lab: &mut SilBackend) -> Result<SimTime, HalError> {
        let t0 = lab.now();
        let sda_low = self.at(t0, self.quarter)?;
        Self::set(lab, &self.sda, false, sda_low).await?;
        let scl_low = self.at(t0, self.half)?;
        Self::set(lab, &self.scl, false, scl_low).await?;
        self.slot = scl_low;
        Ok(sda_low)
    }

    async fn repeated_start(&mut self, lab: &mut SilBackend) -> Result<(), HalError> {
        let t = self.slot;
        Self::set(lab, &self.sda, true, self.at(t, self.quarter)?).await?;
        Self::set(lab, &self.scl, true, self.at(t, self.half)?).await?;
        let sda_low = self.at(self.at(t, self.half)?, self.quarter)?;
        Self::set(lab, &self.sda, false, sda_low).await?;
        let scl_low = self.at(t, Nanos::from_ns(2 * self.half.as_ns()))?;
        Self::set(lab, &self.scl, false, scl_low).await?;
        self.slot = scl_low;
        Ok(())
    }

    async fn stop(&mut self, lab: &mut SilBackend) -> Result<SimTime, HalError> {
        let t = self.slot;
        Self::set(lab, &self.sda, false, self.at(t, self.quarter)?).await?;
        Self::set(lab, &self.scl, true, self.at(t, self.half)?).await?;
        let end = self.at(self.at(t, self.half)?, self.quarter)?;
        Self::set(lab, &self.sda, true, end).await?;
        // Run past STOP so the bus is idle when the transfer returns.
        lab.synchronize(Some(self.at(end, self.quarter)?)).await?;
        self.slot = lab.now();
        Ok(end)
    }

    async fn write_bit(&mut self, lab: &mut SilBackend, bit: bool) -> Result<(), HalError> {
        let t = self.slot;
        Self::set(lab, &self.sda, bit, self.at(t, self.quarter)?).await?;
        Self::set(lab, &self.scl, true, self.at(t, self.half)?).await?;
        let scl_low = self.at(t, Nanos::from_ns(2 * self.half.as_ns()))?;
        Self::set(lab, &self.scl, false, scl_low).await?;
        self.slot = scl_low;
        Ok(())
    }

    async fn read_bit(&mut self, lab: &mut SilBackend) -> Result<bool, HalError> {
        let t = self.slot;
        Self::set(lab, &self.sda, true, self.at(t, self.quarter)?).await?;
        let scl_high = self.at(t, self.half)?;
        Self::set(lab, &self.scl, true, scl_high).await?;
        lab.synchronize(Some(self.at(scl_high, self.quarter)?))
            .await?;
        // A target may hold SCL low (clock stretching).
        while !Self::level(lab, &self.scl).await? {
            if lab.now().since(scl_high) > self.timing.stretch_timeout {
                return Err(HalError::Bus(BusError::StretchTimeout {
                    timeout_ns: self.timing.stretch_timeout.as_ns(),
                }));
            }
            let next = self.at(lab.now(), self.quarter)?;
            lab.synchronize(Some(next)).await?;
        }
        let bit = Self::level(lab, &self.sda).await?;
        let nominal = self.at(t, Nanos::from_ns(2 * self.half.as_ns()))?;
        let scl_low = nominal.max(self.at(lab.now(), self.quarter)?);
        Self::set(lab, &self.scl, false, scl_low).await?;
        self.slot = scl_low;
        Ok(bit)
    }

    /// Write a byte; true when the target acknowledged.
    async fn write_byte(&mut self, lab: &mut SilBackend, byte: u8) -> Result<bool, HalError> {
        for i in (0..8).rev() {
            self.write_bit(lab, (byte >> i) & 1 == 1).await?;
        }
        Ok(!self.read_bit(lab).await?)
    }

    async fn read_byte(&mut self, lab: &mut SilBackend, ack: bool) -> Result<u8, HalError> {
        let mut byte = 0u8;
        for _ in 0..8 {
            byte = (byte << 1) | u8::from(self.read_bit(lab).await?);
        }
        self.write_bit(lab, !ack).await?;
        Ok(byte)
    }

    async fn body(
        &mut self,
        lab: &mut SilBackend,
        transfer: &I2cTransfer,
        reads: &mut Vec<Vec<u8>>,
    ) -> Result<(), HalError> {
        let probe = [I2cOperation::Write(Vec::new())];
        let ops: &[I2cOperation] = if transfer.operations.is_empty() {
            &probe
        } else {
            &transfer.operations
        };
        for (i, op) in ops.iter().enumerate() {
            if i > 0 {
                self.repeated_start(lab).await?;
            }
            let read = matches!(op, I2cOperation::Read(_));
            if !self
                .write_byte(lab, transfer.address.wire_byte(read))
                .await?
            {
                return Err(HalError::Bus(BusError::AddressNack {
                    address: u16::from(transfer.address.get()),
                }));
            }
            match op {
                I2cOperation::Write(bytes) => {
                    for (index, b) in bytes.iter().enumerate() {
                        if !self.write_byte(lab, *b).await? {
                            return Err(HalError::Bus(BusError::DataNack { index }));
                        }
                    }
                }
                I2cOperation::Read(n) => {
                    let mut out = Vec::with_capacity(*n);
                    for k in 0..*n {
                        out.push(self.read_byte(lab, k + 1 < *n).await?);
                    }
                    reads.push(out);
                }
            }
        }
        Ok(())
    }
}

impl I2cBus for SilI2c {
    type Backend = SilBackend;

    fn fidelity(&self) -> FidelityReport {
        let mut report = FidelityReport::new()
            .reached(Fidelity::Transaction)
            .reached(Fidelity::EdgeResolved)
            .reached(Fidelity::FaultCoupled)
            .missing(
                Fidelity::RoutedTransaction,
                "QEMU models no I2C peripheral; transfers reach the guest only as GPIO pad \
                 levels, so pad muxing to an I2C module is not exercised",
            )
            .missing(
                Fidelity::HardwareCorrelated,
                "no physical measurements are attached",
            );
        if !self.devices.is_empty() {
            report = report.reached(Fidelity::Transaction);
        }
        report
    }

    async fn attach_device(
        &mut self,
        _lab: &mut SilBackend,
        device: RegisterDevice,
    ) -> Result<(), HalError> {
        // Implements: SRS014
        if self.devices.iter().any(|d| d.spec.address == device.address) {
            return Err(HalError::InvalidArgument(format!(
                "I2C address 0x{:02x} is already attached",
                device.address
            )));
        }
        let regs = device.registers.clone();
        self.devices.push(AttachedI2cDevice {
            spec: device,
            regs,
            pointer: 0,
        });
        Ok(())
    }

    async fn transfer(
        &mut self,
        lab: &mut SilBackend,
        transfer: &I2cTransfer,
    ) -> Result<I2cTransferResult, HalError> {
        if let Some(result) = self.serve_attached(transfer, lab.now())? {
            return Ok(result);
        }
        lab.capabilities().require(Capability::I2cBitBang)?;
        for pin in [&self.sda, &self.scl] {
            let state = lab.sample(pin.signal()).await?;
            if state.value.as_bool() != Some(true) {
                return Err(HalError::Bus(BusError::Busy {
                    line: pin.signal().name.to_string(),
                    value: state.value.as_str().to_string(),
                }));
            }
        }
        let start = self.start(lab).await?;
        let mut reads = Vec::new();
        match self.body(lab, transfer, &mut reads).await {
            Ok(()) => {
                let end = self.stop(lab).await?;
                Ok(I2cTransferResult { reads, start, end })
            }
            Err(err) => {
                // Leave the bus with a STOP; the first error is the one
                // that matters.
                if let Err(stop_err) = self.stop(lab).await {
                    tracing::debug!(%stop_err, "STOP after a failed transfer");
                }
                Err(err)
            }
        }
    }

    fn observe(&mut self, lab: &mut SilBackend) -> Vec<I2cEvent> {
        let mut edges = lab.take_edges(self.sda.signal());
        edges.extend(lab.take_edges(self.scl.signal()));
        self.decoder.feed(&edges)
    }

    async fn fault(
        &mut self,
        lab: &mut SilBackend,
        fault: I2cFault,
        when: When,
        duration: Option<Nanos>,
    ) -> Result<(), HalError> {
        let (signal, kind) = match fault {
            I2cFault::SdaStuckLow => (self.sda.signal(), FaultKind::StuckLow),
            I2cFault::SdaStuckHigh => (self.sda.signal(), FaultKind::StuckHigh),
            I2cFault::SclStuckLow => (self.scl.signal(), FaultKind::StuckLow),
            I2cFault::SclStuckHigh => (self.scl.signal(), FaultKind::StuckHigh),
            I2cFault::SdaOpen => (self.sda.signal(), FaultKind::Open),
            I2cFault::SclOpen => (self.scl.signal(), FaultKind::Open),
            _ => {
                return Err(HalError::Unsupported {
                    capability: Capability::I2cDevice,
                    reason: format!("{fault:?} needs a device model; {NO_BUS_MODEL}"),
                })
            }
        };
        let signal = signal.clone();
        match duration {
            Some(d) => lab.fault_for(&signal, kind, None, when, d).await,
            None => lab.fault(&signal, kind, None, when).await,
        }
    }
}
