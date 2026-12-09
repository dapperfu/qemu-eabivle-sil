// e200 fork only. Not an upstream QEMU file.

//! The duplexer: frames from a host CAN interface become a bit stream on
//! the controller's RX pad, and the bit stream on the controller's TX pad
//! becomes frames on the host interface.
//!
//! It runs the machine in lockstep. Each quantum it collects the TX pad
//! edges QEMU observed, simulates the bus to the boundary, and schedules
//! the RX pad edges as timed DRIVEs one loop delay later, which is always
//! in the machine's future while the loop delay is at least one quantum.

use crate::frame::CanFrame;
use crate::node::{NodeConfig, NodeEvent};
use crate::transceiver::Transceiver;
use qsi_client::{Client, Drive, Event, Observe, Resolved};
use thiserror::Error;
use tracing::{debug, info, warn};

/// Frames a host port may have waiting on the virtual bus before the
/// bridge stops reading it.
const BACKLOG: usize = 16;

/// Where host frames come from and go to.
pub trait FramePort {
    /// A frame waiting on the host side, without blocking.
    fn try_recv(&mut self) -> Result<Option<CanFrame>, String>;
    /// Put a frame the controller sent on the host side.
    fn send(&mut self, frame: &CanFrame) -> Result<(), String>;
}

#[derive(Debug, Error)]
pub enum BridgeError {
    #[error(transparent)]
    Client(#[from] qsi_client::Error),
    #[error("{0}")]
    Config(String),
    #[error("host CAN interface: {0}")]
    Port(String),
}

#[derive(Clone, Debug)]
pub struct BridgeConfig {
    /// The controller's TX pad, by any name the READY inventory resolves.
    pub tx_pin: String,
    /// The controller's RX pad.
    pub rx_pin: String,
    pub node: NodeConfig,
    /// Return the controller's own TX level on its RX pad.
    pub echo: bool,
    /// From a bus level change to the RX pad change.
    pub loop_delay_ns: i64,
    /// Stop after this much virtual time; run until the machine stops
    /// when `None`.
    pub duration_ns: Option<i64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BridgeStats {
    /// Frames from the host interface the controller's bus carried.
    pub to_target: u64,
    /// Frames decoded from the TX pad and written to the host interface.
    pub to_host: u64,
    pub bus_errors: u64,
    pub arbitration_lost: u64,
    pub dropped: u64,
    pub host_send_errors: u64,
    /// RX pad edges scheduled later than the loop delay asked for.
    pub late_edges: u64,
    /// TX pad reports that were not a high or low level.
    pub unreadable_tx: u64,
    pub virtual_ns: i64,
}

fn level(value: &str) -> Option<bool> {
    match value {
        "high" | "1" => Some(true),
        "low" | "0" => Some(false),
        _ => None,
    }
}

fn names(observe: &Observe, pin: &Resolved) -> bool {
    observe.id == pin.id
        || (pin.pad.is_some() && observe.pad == pin.pad)
        || (pin.net.is_some() && observe.net == pin.net)
}

fn sync_time(client: &Client) -> Result<i64, BridgeError> {
    match client.last_sync() {
        Some(Event::Sync { t, .. }) => Ok(*t),
        _ => Err(BridgeError::Config(
            "the CAN encoder needs a lockstep session: no SYNC from QEMU".into(),
        )),
    }
}

/// Which way a frame crossed the bridge, seen from the controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// The controller sent it; it went to the host interface.
    FromTarget,
    /// The host interface sent it; the controller's bus carried it.
    ToTarget,
}

/// Run the duplexer on a client that has said HELLO in lockstep mode.
/// `log` is told of every frame that crossed, with its virtual time.
// Implements: SRS061
// Implements: SRS063
pub async fn run_bridge(
    client: &mut Client,
    port: &mut dyn FramePort,
    cfg: &BridgeConfig,
    log: &mut dyn FnMut(Direction, &CanFrame, i64),
) -> Result<BridgeStats, BridgeError> {
    let quantum = client.ready().map(|r| r.quantum_ns).unwrap_or(0);
    let timing = cfg.node.timing;
    if quantum <= 0 {
        return Err(BridgeError::Config(
            "QEMU reported no lockstep quantum".into(),
        ));
    }
    if cfg.loop_delay_ns < quantum {
        return Err(BridgeError::Config(format!(
            "loop delay {} ns is shorter than the lockstep quantum {quantum} ns: \
             RX pad edges would be due in the past",
            cfg.loop_delay_ns
        )));
    }
    if cfg.loop_delay_ns >= timing.sample_ns {
        return Err(BridgeError::Config(format!(
            "loop delay {} ns reaches the sample point at {} ns: the controller \
             would sample the previous bit. Use a smaller quantum",
            cfg.loop_delay_ns, timing.sample_ns
        )));
    }
    let tx = client.resolve(&cfg.tx_pin)?;
    let rx = client.resolve(&cfg.rx_pin)?;
    if !rx.drivable {
        return Err(BridgeError::Config(format!(
            "{} is not driven at the board boundary, so it cannot be the RX pad",
            rx.id
        )));
    }

    let mut stats = BridgeStats::default();
    let first = client.sample(&cfg.tx_pin).await?;
    let tx_level = level(&first.value).unwrap_or_else(|| {
        stats.unreadable_tx += 1;
        warn!(
            pad = %tx.id, value = %first.value,
            "TX pad has no high or low level; taking it as recessive. A pad \
             owned by a peripheral reads this way until QEMU models its level"
        );
        true
    });
    let start = sync_time(client)?;
    let mut now = start;
    let mut xcvr = Transceiver::new(cfg.node, cfg.echo, tx_level, now);
    client
        .drive(&rx.id, Drive::Strong(u8::from(xcvr.rx_level())), None)
        .await?;
    info!(
        tx = %tx.id, rx = %rx.id, bit_ns = timing.bit_ns, quantum,
        loop_delay_ns = cfg.loop_delay_ns, "CAN encoder running"
    );

    let mut edges = Vec::new();
    let mut events = Vec::new();
    loop {
        let end = cfg.duration_ns.map(|d| start + d);
        if end.is_some_and(|end| now >= end) {
            break;
        }
        while xcvr.backlog() < BACKLOG {
            match port.try_recv().map_err(BridgeError::Port)? {
                Some(frame) => {
                    debug!(%frame, "host frame queued");
                    xcvr.send(frame);
                }
                None => break,
            }
        }

        let until = end.map_or(now + quantum, |end| end.min(now + quantum));
        let (t, stopped) = match client.step(Some(until)).await? {
            Event::Sync { t, stopped, .. } => (t, stopped),
            _ => (now, None),
        };
        for event in client.drain_pending() {
            let Event::Observe(observe) = event else {
                continue;
            };
            if !names(&observe, &tx) {
                continue;
            }
            match level(&observe.value) {
                Some(level) => xcvr.tx_edge(observe.t, level),
                None => {
                    if stats.unreadable_tx == 0 {
                        warn!(pad = %tx.id, value = %observe.value, "TX pad has no level");
                    }
                    stats.unreadable_tx += 1;
                    xcvr.tx_edge(observe.t, true);
                }
            }
        }

        edges.clear();
        events.clear();
        xcvr.advance(t, &mut edges, &mut events);
        for edge in &edges {
            let due = edge.t + cfg.loop_delay_ns;
            let at = if due > t {
                due
            } else {
                stats.late_edges += 1;
                t + 1
            };
            client
                .drive(&rx.id, Drive::Strong(u8::from(edge.level)), Some(at))
                .await?;
        }
        for event in &events {
            match event {
                NodeEvent::Received { frame, t } => match port.send(frame) {
                    Ok(()) => {
                        log(Direction::FromTarget, frame, *t);
                        debug!(%frame, t, "controller frame to host");
                        stats.to_host += 1;
                    }
                    Err(e) => {
                        warn!(%frame, error = %e, "host interface refused a frame");
                        stats.host_send_errors += 1;
                    }
                },
                NodeEvent::Transmitted { frame, t } => {
                    log(Direction::ToTarget, frame, *t);
                    debug!(%frame, t, "host frame to controller");
                    stats.to_target += 1;
                }
                NodeEvent::ArbitrationLost { .. } => stats.arbitration_lost += 1,
                NodeEvent::Error { kind, t } => {
                    debug!(?kind, t, "bus error");
                    stats.bus_errors += 1;
                }
                NodeEvent::Dropped { frame, .. } => {
                    warn!(%frame, "host frame dropped: the controller never took it");
                    stats.dropped += 1;
                }
            }
        }

        let advanced = t > now;
        now = now.max(t);
        if let Some(reason) = stopped {
            info!(%reason, "machine stopped");
            break;
        }
        if !advanced {
            return Err(BridgeError::Config(
                "QEMU did not advance virtual time on CONTINUE".into(),
            ));
        }
    }
    stats.late_edges += xcvr.stale_edges();
    stats.virtual_ns = now - start;
    client.drive(&rx.id, Drive::Release, None).await?;
    Ok(stats)
}
