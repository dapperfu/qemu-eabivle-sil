// e200 fork only. Not an upstream QEMU file.

//! A bit-level classic CAN node. It samples a bus level once per bit and
//! drives one output level per bit: it receives and acknowledges frames,
//! transmits with arbitration, and signals errors with an active error
//! flag. It keeps no error counters and never goes error-passive or
//! bus-off: it stands for the far side of the bus, not for the unit under
//! test.

use crate::bits::{stuffed_bits, Destuffed, Destuffer, FrameParser, Parsed, DOMINANT, RECESSIVE};
use crate::frame::CanFrame;
use crate::waveform::{Edge, Waveform};
use std::collections::VecDeque;

/// Recessive bits that mark the bus free: ACK delimiter, EOF, intermission.
const BUS_FREE_BITS: u8 = 11;
const ERROR_FLAG_BITS: u8 = 6;
const EOF_BITS: u8 = 7;
const INTERMISSION_BITS: u8 = 3;

/// Nominal bit timing in virtual nanoseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    pub bit_ns: i64,
    /// Sample point, from the start of the bit.
    pub sample_ns: i64,
    /// Largest phase error a recessive-to-dominant edge may correct.
    pub sjw_ns: i64,
}

impl Timing {
    /// `sample_permille` is the sample point in thousandths of a bit.
    pub fn new(bitrate: u32, sample_permille: u32) -> Result<Self, String> {
        if bitrate == 0 || bitrate > 1_000_000 {
            return Err(format!(
                "classic CAN bit rate is 1 to 1000000 bit/s, not {bitrate}"
            ));
        }
        if !(500..=950).contains(&sample_permille) {
            return Err(format!(
                "sample point is 50% to 95% of the bit, not {}%",
                f64::from(sample_permille) / 10.0
            ));
        }
        let bit_ns = (1_000_000_000 + i64::from(bitrate) / 2) / i64::from(bitrate);
        let sample_ns = bit_ns * i64::from(sample_permille) / 1000;
        Ok(Self {
            bit_ns,
            sample_ns,
            sjw_ns: (bit_ns - sample_ns).min(bit_ns / 4),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeConfig {
    pub timing: Timing,
    /// Drive the ACK slot dominant for every frame received intact.
    pub ack: bool,
    /// Treat an unacknowledged transmission as an error and send it again.
    pub require_ack: bool,
    /// Send six dominant bits on a detected error.
    pub error_flags: bool,
    /// Never drive the bus: no ACK, no error flag, no transmission.
    pub listen_only: bool,
    /// Attempts before a frame is dropped after errors. Losing arbitration
    /// is not an attempt.
    pub max_attempts: u32,
}

impl NodeConfig {
    pub fn new(timing: Timing) -> Self {
        Self {
            timing,
            ack: true,
            require_ack: true,
            error_flags: true,
            listen_only: false,
            max_attempts: 8,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BusError {
    Bit,
    Stuff,
    Crc,
    Form,
    Ack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeEvent {
    /// Another node's frame, complete at virtual time `t`.
    Received {
        frame: CanFrame,
        t: i64,
    },
    /// This node's frame, complete at virtual time `t`.
    Transmitted {
        frame: CanFrame,
        t: i64,
    },
    ArbitrationLost {
        frame: CanFrame,
        t: i64,
    },
    Error {
        kind: BusError,
        t: i64,
    },
    /// Given up after `max_attempts` errors.
    Dropped {
        frame: CanFrame,
        t: i64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Waiting for the bus to be free; counts recessive bits.
    Integrating(u8),
    Idle,
    /// SOF to the last CRC bit, under the stuffing rule.
    Data,
    /// The stuff bit that follows five equal bits at the end of the CRC.
    FinalStuff,
    CrcDelim,
    AckSlot,
    AckDelim,
    Eof(u8),
    Intermission(u8),
    /// Dominant bits of an error flag still to send.
    ErrorFlag(u8),
}

#[derive(Clone, Debug)]
pub struct Node {
    cfg: NodeConfig,
    phase: Phase,
    /// Start of the current bit.
    t_bit: i64,
    /// The current bit's output level has been decided.
    begun: bool,
    /// Newest time already sampled or searched.
    seen: i64,
    /// End of the previous `advance`.
    cursor: i64,
    out: bool,
    destuffer: Destuffer,
    parser: FrameParser,
    rx: Option<CanFrame>,
    crc_ok: bool,
    queue: VecDeque<CanFrame>,
    /// Frame being sent, or waiting to be sent again, and its stuffed bits.
    current: Option<(CanFrame, Vec<bool>)>,
    tx_pos: usize,
    transmitting: bool,
    attempts: u32,
}

impl Node {
    /// A node that joins the bus at virtual time `start`.
    pub fn new(cfg: NodeConfig, start: i64) -> Self {
        Self {
            cfg,
            phase: Phase::Integrating(0),
            t_bit: start,
            begun: false,
            seen: start,
            cursor: start,
            out: RECESSIVE,
            destuffer: Destuffer::default(),
            parser: FrameParser::default(),
            rx: None,
            crc_ok: false,
            queue: VecDeque::new(),
            current: None,
            tx_pos: 0,
            transmitting: false,
            attempts: 0,
        }
    }

    pub fn config(&self) -> &NodeConfig {
        &self.cfg
    }

    /// Queue a frame for transmission. Returns false in listen-only mode.
    pub fn send(&mut self, frame: CanFrame) -> bool {
        if self.cfg.listen_only {
            return false;
        }
        self.queue.push_back(frame);
        true
    }

    /// Frames queued or in transmission.
    pub fn backlog(&self) -> usize {
        self.queue.len() + usize::from(self.current.is_some())
    }

    fn begin_frame(&mut self) {
        self.destuffer = Destuffer::default();
        self.parser = FrameParser::default();
        self.rx = None;
        self.crc_ok = false;
        self.phase = Phase::Data;
    }

    fn begin_transmission(&mut self) {
        if self.current.is_none() {
            if let Some(frame) = self.queue.pop_front() {
                self.current = Some((frame, stuffed_bits(&frame)));
            }
        }
        self.begin_frame();
        self.transmitting = self.current.is_some();
        self.tx_pos = 0;
    }

    /// Level this node puts on the bus for the bit about to start.
    fn tx_level(&self) -> bool {
        match self.phase {
            Phase::Data | Phase::FinalStuff if self.transmitting => self
                .current
                .as_ref()
                .and_then(|(_, bits)| bits.get(self.tx_pos).copied())
                .unwrap_or(RECESSIVE),
            Phase::AckSlot if self.cfg.ack && !self.transmitting && self.crc_ok => DOMINANT,
            Phase::ErrorFlag(_) => DOMINANT,
            _ => RECESSIVE,
        }
    }

    // Implements: SRS062
    fn fail(&mut self, kind: BusError, t: i64, events: &mut Vec<NodeEvent>) {
        events.push(NodeEvent::Error { kind, t });
        if self.transmitting {
            self.attempts += 1;
            if self.attempts >= self.cfg.max_attempts {
                if let Some((frame, _)) = self.current.take() {
                    events.push(NodeEvent::Dropped { frame, t });
                }
                self.attempts = 0;
            }
        }
        self.transmitting = false;
        self.phase = if self.cfg.error_flags && !self.cfg.listen_only {
            Phase::ErrorFlag(ERROR_FLAG_BITS)
        } else {
            Phase::Integrating(0)
        };
    }

    fn complete(&mut self, t: i64, events: &mut Vec<NodeEvent>) {
        if self.transmitting {
            if let Some((frame, _)) = self.current.take() {
                events.push(NodeEvent::Transmitted { frame, t });
            }
            self.attempts = 0;
            self.transmitting = false;
        } else if let Some(frame) = self.rx.take() {
            events.push(NodeEvent::Received { frame, t });
        }
        self.phase = Phase::Intermission(0);
    }

    /// One stuffed-region level, SOF included.
    // Implements: SRS062
    fn on_data(&mut self, bus: bool, t: i64, events: &mut Vec<NodeEvent>) {
        if self.transmitting {
            let sent = self.tx_level();
            self.tx_pos += 1;
            if sent != bus {
                let (frame, arbitration_last) = match &self.current {
                    Some((frame, _)) if frame.id.is_extended() => (*frame, 32),
                    Some((frame, _)) => (*frame, 12),
                    None => return self.fail(BusError::Bit, t, events),
                };
                let arbitrating =
                    self.phase == Phase::Data && self.parser.len() <= arbitration_last;
                if sent == RECESSIVE && arbitrating {
                    self.transmitting = false;
                    events.push(NodeEvent::ArbitrationLost { frame, t });
                } else {
                    return self.fail(BusError::Bit, t, events);
                }
            }
        }
        let pushed = self.destuffer.push(bus);
        if self.phase == Phase::FinalStuff {
            if pushed == Destuffed::Stuff {
                self.phase = Phase::CrcDelim;
            } else {
                self.fail(BusError::Stuff, t, events);
            }
            return;
        }
        match pushed {
            Destuffed::Violation => self.fail(BusError::Stuff, t, events),
            Destuffed::Stuff => {}
            Destuffed::Bit(bit) => {
                if self.parser.is_empty() && bit == RECESSIVE {
                    /* No SOF after all: a glitch shorter than a bit. */
                    self.transmitting = false;
                    self.phase = Phase::Idle;
                } else if let Parsed::Done { frame, crc_ok } = self.parser.push(bit) {
                    self.rx = Some(frame);
                    self.crc_ok = crc_ok;
                    self.phase = if self.destuffer.stuff_pending() {
                        Phase::FinalStuff
                    } else {
                        Phase::CrcDelim
                    };
                }
            }
        }
    }

    fn on_sample(&mut self, bus: bool, t: i64, events: &mut Vec<NodeEvent>) {
        match self.phase {
            Phase::Integrating(n) => {
                self.phase = if bus == DOMINANT {
                    Phase::Integrating(0)
                } else if n + 1 >= BUS_FREE_BITS {
                    Phase::Idle
                } else {
                    Phase::Integrating(n + 1)
                };
            }
            Phase::Idle => {}
            Phase::Data | Phase::FinalStuff => self.on_data(bus, t, events),
            Phase::CrcDelim => {
                if bus == RECESSIVE {
                    self.phase = Phase::AckSlot;
                } else {
                    self.fail(BusError::Form, t, events);
                }
            }
            Phase::AckSlot => {
                if self.transmitting && bus == RECESSIVE && self.cfg.require_ack {
                    self.fail(BusError::Ack, t, events);
                } else {
                    self.phase = Phase::AckDelim;
                }
            }
            Phase::AckDelim => {
                if bus == DOMINANT {
                    self.fail(BusError::Form, t, events);
                } else if !self.transmitting && !self.crc_ok {
                    self.fail(BusError::Crc, t, events);
                } else {
                    self.phase = Phase::Eof(0);
                }
            }
            Phase::Eof(n) => {
                /* A dominant last EOF bit is an overload condition for a
                 * receiver, not an error: the frame stands. */
                if bus == DOMINANT && (n + 1 < EOF_BITS || self.transmitting) {
                    self.fail(BusError::Form, t, events);
                } else if n + 1 == EOF_BITS {
                    self.complete(t, events);
                } else {
                    self.phase = Phase::Eof(n + 1);
                }
            }
            Phase::Intermission(n) => {
                if bus == DOMINANT {
                    if n + 1 == INTERMISSION_BITS {
                        /* SOF in the third intermission bit. */
                        self.begin_frame();
                        self.transmitting = false;
                        self.on_data(bus, t, events);
                    } else {
                        /* Overload flag: wait for the bus to be free. */
                        self.phase = Phase::Integrating(0);
                    }
                } else if n + 1 == INTERMISSION_BITS {
                    self.phase = Phase::Idle;
                } else {
                    self.phase = Phase::Intermission(n + 1);
                }
            }
            Phase::ErrorFlag(n) => {
                self.phase = if n <= 1 {
                    Phase::Integrating(0)
                } else {
                    Phase::ErrorFlag(n - 1)
                };
            }
        }
    }

    /// Run to virtual time `until`. `other` is the level every other node
    /// puts on the bus and must be complete up to `until`. Output changes
    /// are appended to `out`, each later than the previous `until`.
    pub fn advance(
        &mut self,
        other: &Waveform,
        until: i64,
        out: &mut Vec<Edge>,
        events: &mut Vec<NodeEvent>,
    ) {
        let timing = self.cfg.timing;
        loop {
            if self.phase == Phase::Idle {
                let start = self.t_bit.max(self.cursor + 1);
                let wants_bus = self.backlog() > 0;
                let limit = if wants_bus { start.min(until) } else { until };
                if let Some(edge) = other.next_falling(self.seen, limit) {
                    /* Hard synchronisation on SOF. */
                    self.t_bit = edge;
                    self.begin_frame();
                    self.transmitting = false;
                    self.begun = true;
                } else if wants_bus {
                    /* The bus is free: start of frame at the next bit. */
                    self.t_bit = start;
                    self.begin_transmission();
                    self.begun = false;
                } else {
                    self.seen = self.seen.max(until);
                    break;
                }
            }
            if !self.begun {
                if self.t_bit > until {
                    break;
                }
                let level = self.tx_level();
                if level != self.out {
                    self.out = level;
                    out.push(Edge {
                        t: self.t_bit,
                        level,
                    });
                }
                self.begun = true;
            }
            if self.t_bit + timing.sample_ns > until {
                break;
            }
            if !self.transmitting && self.out == RECESSIVE {
                /* Resynchronise on the other nodes' falling edges, but not
                 * while this node drives the bus: an edge then may be the
                 * echo of its own ACK or error flag. */
                let near =
                    other.last_falling_in(self.t_bit - timing.sjw_ns, self.t_bit + timing.sjw_ns);
                if let Some(edge) = near {
                    if edge != self.t_bit {
                        self.t_bit = edge;
                        continue;
                    }
                }
            }
            let ts = self.t_bit + timing.sample_ns;
            let bus = other.level_at(ts) && self.out;
            self.seen = self.seen.max(ts);
            self.on_sample(bus, ts, events);
            self.t_bit += timing.bit_ns;
            self.begun = false;
        }
        self.cursor = until;
    }
}
