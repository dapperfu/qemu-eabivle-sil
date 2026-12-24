// SPDX-License-Identifier: GPL-2.0-or-later
//! Capture recording and interchange formats for the e200 SIL harness.
//!
//! e200 fork only. Not an upstream QEMU file. This crate never opens the
//! harness socket; it only writes what a client already observed.

mod can;
mod csv_out;
mod export;
mod hdf5;
mod i2c;
mod jsonl;
mod measure;
mod native;
mod pcap;
mod pwm;
mod read;
mod report;
mod signal;
mod sigrok;
mod spi;
mod trigger;
mod uart;
mod vcd_out;

pub use can::{
    lin_unsupported, parse_candump, parse_candump_line, CanFrame, CAN_EFF_FLAG, CAN_ERR_FLAG,
    CAN_RTR_FLAG,
};
pub use csv_out::{write_event_csv, write_wide_csv};
pub use export::{export_capture, grid_interval_ns, ExportOptions, DEFAULT_SIGROK_RATE_HZ};
pub use hdf5::{
    read_hdf5, sanitize_group, write_hdf5, Hdf5Capture, Hdf5Options, Hdf5Signal, Hdf5TimeMode,
};
pub use i2c::{
    decode_i2c, I2cConfig, I2cDecode, I2cError, I2cEvent, I2cEventKind, I2cLine, I2cSegment,
    I2cSynth, I2cTiming, I2cTransaction,
};
pub use jsonl::JsonlWriter;
pub use measure::{
    bus_stats, edge_delays, i2c_bus_stats, measure_channel, phase_deg, response_latency,
    spi_bus_stats, uart_bus_stats, BusStats, Condition, EdgeKind, Latency, Measurement, Stats,
};
pub use native::{NativeHeader, NativeWriter, QSI_VERSION};
pub use pcap::{
    pcap_unsupported, write_pcap_can, write_pcap_i2c, LINKTYPE_CAN_SOCKETCAN, LINKTYPE_I2C_LINUX,
};
pub use pwm::{decode_pwm, PwmCycle, PwmDecode};
pub use read::{parse_event_lines, read_capture};
pub use report::{ExportReport, Loss, LossKind};
pub use signal::{logic_level, merge_edges, Edge, Glitch, MergedEdge, Signal};
pub use sigrok::{
    read_sigrok, sigrok_cli_check, write_sigrok, SigrokCliCheck, SigrokOptions, SigrokSession,
    SIGROK_MAX_SAMPLES,
};
pub use spi::{
    decode_spi, BitOrder, SpiConfig, SpiDecode, SpiError, SpiEvent, SpiEventKind, SpiSynth,
    SpiTransaction,
};
pub use trigger::{
    find_triggers, CaptureMode, ProtocolTrigger, RingCapture, RingConfig, Trigger, TriggerEngine,
    TriggeredWindow,
};
pub use uart::{
    decode_uart, uart_synth, Parity, StopBits, UartConfig, UartDecode, UartEvent, UartEventKind,
};
pub use vcd_out::{read_vcd, write_vcd, VcdOptions, VCD_ANALOG_SUFFIX};

use qsi_protocol::Observe;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Csv(#[from] csv::Error),
    #[error(transparent)]
    Zip(#[from] zip::result::ZipError),
    #[error("{0}")]
    Format(String),
    /// An operation the capture tools do not provide; never a silent no-op.
    #[error("unsupported: {0}")]
    Unsupported(String),
}

#[derive(Clone, Debug)]
pub struct CaptureEvent {
    pub observe: Observe,
    /// Wall-clock observation time, optional, nanoseconds since UNIX epoch.
    pub wall_ns: Option<i64>,
}

impl CaptureEvent {
    pub fn from_observe(observe: Observe) -> Self {
        Self {
            observe,
            wall_ns: None,
        }
    }

    pub fn channel(&self) -> &str {
        self.observe.pin_name()
    }
}

/// Map a board value onto a VCD scalar. Unknown and floating states are
/// not collapsed to 0 or 1.
pub fn vcd_scalar(value: &str) -> vcd::Value {
    match value {
        "low" | "0" | "off" => vcd::Value::V0,
        "high" | "1" | "on" => vcd::Value::V1,
        "float" | "z" => vcd::Value::Z,
        _ => vcd::Value::X,
    }
}
