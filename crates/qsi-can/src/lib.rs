// e200 fork only. Not an upstream QEMU file.

//! Pin-level CAN encoder for the e200 software-in-the-loop harness.
//!
//! This is a second CAN path beside the simulator's own. `e200-sim` carries
//! whole frames on simulated networks (`e200-sim serve --can`), and the pads of
//! a FlexCAN controller stay still. This path is for firmware that makes CAN on
//! two pads itself, for example by bit-banging. It works at the
//! two pads of a CAN controller, the way a transceiver does:
//!
//! - it reads the controller's TX pad as a bit stream and decodes frames,
//! - it drives the controller's RX pad with the bit stream of the bus,
//! - it joins a CAN interface of the host (`can0`, `vcan0`) and passes
//!   frames both ways between that interface and the pads: SocketCAN on
//!   Linux, vcan-rs on Windows.
//!
//! [`bits`] is the wire coding, [`Node`] a bit-level CAN node,
//! [`Transceiver`] the pad side, and [`run_bridge`] the duplexer on a
//! running machine. Classic CAN only: no CAN FD.

pub mod bits;
mod bridge;
mod decode;
mod frame;
mod node;
#[cfg(target_os = "linux")]
mod socket;
mod socketcand;
mod transceiver;
mod waveform;

pub use bridge::{run_bridge, BridgeConfig, BridgeError, BridgeStats, Direction, FramePort};
pub use decode::decode_waveform;
pub use frame::{CanFrame, CanId, FrameError};
pub use node::{BusError, Node, NodeConfig, NodeEvent, Timing};
#[cfg(target_os = "linux")]
pub use socket::{SocketCanPort, SocketCanPort as HostPort};
#[cfg(not(target_os = "linux"))]
pub use socketcand::SocketcandPort as HostPort;
pub use socketcand::SocketcandPort;
pub use transceiver::Transceiver;
pub use waveform::{Edge, Waveform};
