// e200 fork only. Not an upstream QEMU file.

//! Triggers and bounded-memory ring capture.
//!
//! A [`TriggerEngine`] consumes OBSERVE events in simulation-time order
//! and reports the simulation time at which its condition is met. A
//! [`RingCapture`] keeps at most `max_events` events, cuts a window of
//! `pre_ns` before and `post_ns` after each trigger, and re-arms in
//! continuous mode. Time only advances through events and through
//! [`RingCapture::advance_to`] (for example at a lockstep SYNC), never
//! through host time.
//!
//! Protocol triggers decode a bounded history of their own channels each
//! time one of those channels changes, so their cost per event is
//! proportional to `history_events`; a frame that started before the
//! oldest kept event cannot match.

use crate::i2c::{decode_i2c, I2cConfig, I2cEventKind};
use crate::signal::{logic_level, Signal};
use crate::spi::{decode_spi, SpiConfig, SpiEventKind};
use crate::uart::{decode_uart, UartConfig, UartEventKind};
use crate::{CaptureError, CaptureEvent};
use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Debug, PartialEq)]
pub enum ProtocolTrigger {
    /// An I2C address byte, optionally of one direction.
    I2cAddress {
        scl: String,
        sda: String,
        address: u8,
        read: Option<bool>,
        cfg: I2cConfig,
    },
    /// A UART frame with this value.
    UartValue {
        line: String,
        value: u16,
        cfg: UartConfig,
    },
    /// An SPI word; `None` matches any value on that line.
    SpiWord {
        sclk: String,
        mosi: Option<String>,
        miso: Option<String>,
        cs: Option<String>,
        mosi_value: Option<u32>,
        miso_value: Option<u32>,
        cfg: SpiConfig,
    },
}

impl ProtocolTrigger {
    fn channels(&self) -> Vec<&str> {
        match self {
            ProtocolTrigger::I2cAddress { scl, sda, .. } => vec![scl, sda],
            ProtocolTrigger::UartValue { line, .. } => vec![line],
            ProtocolTrigger::SpiWord {
                sclk,
                mosi,
                miso,
                cs,
                ..
            } => {
                let mut v = vec![sclk.as_str()];
                v.extend(mosi.as_deref());
                v.extend(miso.as_deref());
                v.extend(cs.as_deref());
                v
            }
        }
    }

    /// End times of every match in `events`.
    pub fn matches(&self, events: &[CaptureEvent]) -> Result<Vec<i64>, CaptureError> {
        let sig = |name: &str| Signal::from_events(events, name);
        let mut out = Vec::new();
        match self {
            ProtocolTrigger::I2cAddress {
                scl,
                sda,
                address,
                read,
                cfg,
            } => {
                let d = decode_i2c(&sig(scl), &sig(sda), cfg)?;
                for e in d.events {
                    if let I2cEventKind::Address {
                        address: a,
                        read: r,
                        ..
                    } = e.kind
                    {
                        if a == *address && read.is_none_or(|x| x == r) {
                            out.push(e.end_ns);
                        }
                    }
                }
            }
            ProtocolTrigger::UartValue { line, value, cfg } => {
                let d = decode_uart(&sig(line), cfg)?;
                for e in d.events {
                    if let UartEventKind::Frame { value: v, .. } = e.kind {
                        if v == *value {
                            out.push(e.end_ns);
                        }
                    }
                }
            }
            ProtocolTrigger::SpiWord {
                sclk,
                mosi,
                miso,
                cs,
                mosi_value,
                miso_value,
                cfg,
            } => {
                let (mo, mi, c) = (
                    mosi.as_deref().map(sig),
                    miso.as_deref().map(sig),
                    cs.as_deref().map(sig),
                );
                let d = decode_spi(&sig(sclk), mo.as_ref(), mi.as_ref(), c.as_ref(), cfg)?;
                for e in d.events {
                    if let SpiEventKind::Word { mosi: a, miso: b } = e.kind {
                        let ok_a = mosi_value.is_none_or(|v| a == Some(v));
                        let ok_b = miso_value.is_none_or(|v| b == Some(v));
                        if ok_a && ok_b {
                            out.push(e.end_ns);
                        }
                    }
                }
            }
        }
        Ok(out)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Trigger {
    Rising {
        channel: String,
    },
    Falling {
        channel: String,
    },
    /// Fires at the end of a pulse at `level` whose width is within the
    /// bounds (each optional).
    PulseWidth {
        channel: String,
        level: bool,
        min_ns: Option<i64>,
        max_ns: Option<i64>,
    },
    /// Fires `idle_ns` after the last edge on `channel` (or after the
    /// first event seen) when no edge followed.
    Timeout {
        channel: String,
        idle_ns: i64,
    },
    /// Fires when every listed channel holds its level at the end of a
    /// timestamp, and did not at the previous one.
    Pattern {
        levels: Vec<(String, bool)>,
    },
    /// Fires on an event caused by a fault, optionally on one channel.
    Fault {
        channel: Option<String>,
    },
    Protocol {
        protocol: ProtocolTrigger,
        /// Events of the protocol's channels kept for decoding.
        history_events: usize,
    },
}

/// Online trigger evaluation over time-ordered events.
#[derive(Clone, Debug)]
pub struct TriggerEngine {
    trigger: Trigger,
    levels: BTreeMap<String, bool>,
    /// PulseWidth: when the current level started.
    since: Option<i64>,
    /// Timeout: reference time and whether it already fired.
    activity: Option<i64>,
    timeout_fired: bool,
    /// Pattern: last evaluated timestamp and its result.
    pattern_t: Option<i64>,
    pattern_was: bool,
    history: VecDeque<CaptureEvent>,
    protocol_fired_until: i64,
    last_t: Option<i64>,
}

impl TriggerEngine {
    pub fn new(trigger: Trigger) -> Result<Self, CaptureError> {
        match &trigger {
            Trigger::Timeout { idle_ns, .. } if *idle_ns <= 0 => {
                return Err(CaptureError::Format("timeout must be positive".into()))
            }
            Trigger::Pattern { levels } if levels.is_empty() => {
                return Err(CaptureError::Format("pattern needs a channel".into()))
            }
            Trigger::Protocol { history_events, .. } if *history_events < 2 => {
                return Err(CaptureError::Format(
                    "protocol trigger history must hold at least 2 events".into(),
                ))
            }
            _ => {}
        }
        Ok(Self {
            trigger,
            levels: BTreeMap::new(),
            since: None,
            activity: None,
            timeout_fired: false,
            pattern_t: None,
            pattern_was: false,
            history: VecDeque::new(),
            protocol_fired_until: i64::MIN,
            last_t: None,
        })
    }

    pub fn trigger(&self) -> &Trigger {
        &self.trigger
    }

    fn pattern_now(&self, levels: &[(String, bool)]) -> bool {
        levels
            .iter()
            .all(|(ch, l)| self.levels.get(ch.as_str()) == Some(l))
    }

    /// Triggers due at or before `t` that need no new event: timeouts,
    /// a pattern completed at an earlier timestamp, protocol frames.
    pub fn advance_to(&mut self, t: i64) -> Result<Option<i64>, CaptureError> {
        match &self.trigger {
            Trigger::Timeout { idle_ns, .. } => {
                if let Some(a) = self.activity {
                    if !self.timeout_fired && t - a >= *idle_ns {
                        self.timeout_fired = true;
                        return Ok(Some(a + idle_ns));
                    }
                }
            }
            Trigger::Pattern { levels } => {
                if let Some(pt) = self.pattern_t {
                    if t > pt {
                        let now = self.pattern_now(levels);
                        let fire = now && !self.pattern_was;
                        self.pattern_was = now;
                        self.pattern_t = None;
                        if fire {
                            return Ok(Some(pt));
                        }
                    }
                }
            }
            Trigger::Protocol { protocol, .. } => {
                let hist: Vec<CaptureEvent> = self.history.iter().cloned().collect();
                if hist.len() >= 2 {
                    let floor = self.protocol_fired_until;
                    if let Some(m) = protocol
                        .matches(&hist)?
                        .into_iter()
                        .find(|m| *m > floor && *m <= t)
                    {
                        self.protocol_fired_until = m;
                        return Ok(Some(m));
                    }
                }
            }
            _ => {}
        }
        Ok(None)
    }

    /// Consume one event; returns the trigger time if this event (or the
    /// time it advances to) meets the condition.
    pub fn push(&mut self, ev: &CaptureEvent) -> Result<Option<i64>, CaptureError> {
        let t = ev.observe.t;
        // Conditions that came due before this event.
        if let Some(fired) = self.advance_to(t)? {
            self.observe(ev);
            return Ok(Some(fired));
        }
        let ch = ev.channel();
        let level = logic_level(&ev.observe.value);
        let prev = level.and_then(|_| self.levels.get(ch).copied());
        let mut fired = None;
        match &self.trigger {
            Trigger::Rising { channel } if channel == ch => {
                if prev == Some(false) && level == Some(true) {
                    fired = Some(t);
                }
            }
            Trigger::Falling { channel } if channel == ch => {
                if prev == Some(true) && level == Some(false) {
                    fired = Some(t);
                }
            }
            Trigger::PulseWidth {
                channel,
                level: pulse_level,
                min_ns,
                max_ns,
            } if channel == ch => {
                if let (Some(p), Some(l)) = (prev, level) {
                    if p != l {
                        if let Some(s) = self.since {
                            let w = t - s;
                            if p == *pulse_level
                                && min_ns.is_none_or(|m| w >= m)
                                && max_ns.is_none_or(|m| w <= m)
                            {
                                fired = Some(t);
                            }
                        }
                        self.since = Some(t);
                    }
                } else if level.is_some() {
                    self.since = Some(t);
                }
            }
            Trigger::Fault { channel } => {
                let on_channel = channel.as_deref().is_none_or(|c| c == ch);
                if on_channel && ev.observe.cause.as_deref() == Some("fault") {
                    fired = Some(t);
                }
            }
            _ => {}
        }
        self.observe(ev);
        if fired.is_none() {
            if let Trigger::Protocol { protocol, .. } = &self.trigger {
                if protocol.channels().contains(&ch) {
                    fired = self.advance_to(t)?;
                }
            }
        }
        Ok(fired)
    }

    /// Update state after an event's own trigger check.
    fn observe(&mut self, ev: &CaptureEvent) {
        let t = ev.observe.t;
        let ch = ev.channel().to_string();
        let level = logic_level(&ev.observe.value);
        let changed = match level {
            Some(l) => {
                let p = self.levels.insert(ch.clone(), l);
                p.is_some_and(|p| p != l)
            }
            None => false,
        };
        match &self.trigger {
            Trigger::Timeout { channel, .. } => {
                if self.activity.is_none() || (changed && *channel == ch) {
                    self.activity = Some(t);
                    self.timeout_fired = false;
                }
            }
            Trigger::Pattern { levels } => {
                if levels.iter().any(|(c, _)| *c == ch) {
                    self.pattern_t = Some(t);
                }
            }
            Trigger::Protocol {
                protocol,
                history_events,
            } if protocol.channels().contains(&ch.as_str()) => {
                self.history.push_back(ev.clone());
                while self.history.len() > *history_events {
                    self.history.pop_front();
                }
            }
            _ => {}
        }
        self.last_t = Some(t);
    }
}

/// Every trigger time over a whole capture (offline). Protocol triggers
/// decode the whole capture once.
pub fn find_triggers(events: &[CaptureEvent], trigger: &Trigger) -> Result<Vec<i64>, CaptureError> {
    if let Trigger::Protocol { protocol, .. } = trigger {
        return protocol.matches(events);
    }
    let mut eng = TriggerEngine::new(trigger.clone())?;
    let mut out = Vec::new();
    for ev in events {
        if let Some(t) = eng.push(ev)? {
            out.push(t);
        }
    }
    if let Some(t) = events.last().map(|e| e.observe.t) {
        // Flush a pattern completed at the last timestamp.
        if let Some(x) = eng.advance_to(t.saturating_add(1))? {
            out.push(x);
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureMode {
    /// One window, then stop.
    Single,
    /// Re-arm after each window.
    Continuous,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RingConfig {
    pub pre_ns: i64,
    pub post_ns: i64,
    /// Bound on events held: the ring, and the events of one window.
    pub max_events: usize,
    pub mode: CaptureMode,
}

/// Events around one trigger.
#[derive(Clone, Debug)]
pub struct TriggeredWindow {
    pub trigger_ns: i64,
    pub start_ns: i64,
    pub end_ns: i64,
    /// Last event of each channel before `start_ns`, so a decoder starts
    /// from known levels.
    pub initial: Vec<CaptureEvent>,
    pub events: Vec<CaptureEvent>,
    /// Events inside the pre-trigger window were evicted by the bound.
    pub pre_truncated: bool,
    /// The window closed early: the bound was reached or the capture ended.
    pub post_truncated: bool,
}

impl TriggeredWindow {
    /// `initial` followed by `events`, for decoders and exporters.
    pub fn with_initial(&self) -> Vec<CaptureEvent> {
        let mut v = self.initial.clone();
        v.extend(self.events.iter().cloned());
        v
    }
}

/// Bounded pre/post-trigger capture.
#[derive(Clone, Debug)]
pub struct RingCapture {
    cfg: RingConfig,
    engine: TriggerEngine,
    ring: VecDeque<CaptureEvent>,
    /// Last evicted event per channel.
    evicted_state: BTreeMap<String, CaptureEvent>,
    last_evicted_t: Option<i64>,
    pending: Option<TriggeredWindow>,
    armed: bool,
    evicted: u64,
}

impl RingCapture {
    pub fn new(trigger: Trigger, cfg: RingConfig) -> Result<Self, CaptureError> {
        if cfg.max_events == 0 || cfg.pre_ns < 0 || cfg.post_ns < 0 {
            return Err(CaptureError::Format(
                "ring capture needs max_events > 0 and non-negative windows".into(),
            ));
        }
        Ok(Self {
            cfg,
            engine: TriggerEngine::new(trigger)?,
            ring: VecDeque::new(),
            evicted_state: BTreeMap::new(),
            last_evicted_t: None,
            pending: None,
            armed: true,
            evicted: 0,
        })
    }

    /// Events dropped from the ring so far.
    pub fn evicted(&self) -> u64 {
        self.evicted
    }

    /// Events held now (ring plus an open window).
    pub fn held(&self) -> usize {
        self.ring.len() + self.pending.as_ref().map_or(0, |w| w.events.len())
    }

    fn open_window(&mut self, trig: i64) {
        let start = trig.saturating_sub(self.cfg.pre_ns);
        let mut state = self.evicted_state.clone();
        let mut events = Vec::new();
        for ev in &self.ring {
            if ev.observe.t < start {
                state.insert(ev.channel().to_string(), ev.clone());
            } else {
                events.push(ev.clone());
            }
        }
        self.pending = Some(TriggeredWindow {
            trigger_ns: trig,
            start_ns: start,
            end_ns: trig.saturating_add(self.cfg.post_ns),
            initial: state.into_values().collect(),
            events,
            pre_truncated: self.last_evicted_t.is_some_and(|e| e >= start),
            post_truncated: false,
        });
        if self.cfg.mode == CaptureMode::Single {
            self.armed = false;
        }
    }

    fn close_if_due(&mut self, t: i64, out: &mut Vec<TriggeredWindow>) {
        if self.pending.as_ref().is_some_and(|w| t > w.end_ns) {
            out.extend(self.pending.take());
        }
    }

    fn on_fire(&mut self, fired: Option<i64>, now: i64, out: &mut Vec<TriggeredWindow>) {
        if let Some(trig) = fired {
            if self.armed && self.pending.is_none() {
                self.open_window(trig);
                self.close_if_due(now, out);
            }
        }
    }

    /// Feed one event (in time order); returns windows completed by it.
    pub fn push(&mut self, ev: CaptureEvent) -> Result<Vec<TriggeredWindow>, CaptureError> {
        let t = ev.observe.t;
        let mut out = Vec::new();
        self.close_if_due(t, &mut out);
        if let Some(w) = self.pending.as_mut() {
            if w.events.len() >= self.cfg.max_events {
                w.post_truncated = true;
                w.end_ns = w.events.last().map_or(w.trigger_ns, |e| e.observe.t);
                out.extend(self.pending.take());
            } else {
                w.events.push(ev.clone());
            }
        }
        self.ring.push_back(ev.clone());
        while self.ring.len() > self.cfg.max_events {
            if let Some(old) = self.ring.pop_front() {
                self.last_evicted_t = Some(old.observe.t);
                self.evicted_state.insert(old.channel().to_string(), old);
                self.evicted += 1;
            }
        }
        let fired = self.engine.push(&ev)?;
        if self.pending.is_none() {
            self.on_fire(fired, t, &mut out);
        }
        Ok(out)
    }

    /// Advance simulation time without an event (for example to a SYNC
    /// boundary): closes windows that end before `t` and fires timeouts.
    pub fn advance_to(&mut self, t: i64) -> Result<Vec<TriggeredWindow>, CaptureError> {
        let mut out = Vec::new();
        self.close_if_due(t, &mut out);
        let fired = self.engine.advance_to(t)?;
        if self.pending.is_none() {
            self.on_fire(fired, t, &mut out);
        }
        Ok(out)
    }

    /// End of capture: returns an open window marked post-truncated.
    pub fn finish(&mut self) -> Option<TriggeredWindow> {
        self.pending.take().map(|mut w| {
            w.post_truncated = true;
            w
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signal::tests::obs;

    fn square(ch: &str, period: i64, n: i64) -> Vec<CaptureEvent> {
        let mut v = vec![obs(0, ch, "low")];
        for i in 0..n {
            v.push(obs(i * period + period / 2, ch, "high"));
            v.push(obs((i + 1) * period, ch, "low"));
        }
        v
    }

    #[test]
    fn rising_and_falling() {
        let ev = square("A", 100, 3);
        let r = find_triggers(
            &ev,
            &Trigger::Rising {
                channel: "A".into(),
            },
        )
        .unwrap();
        assert_eq!(r, vec![50, 150, 250]);
        let f = find_triggers(
            &ev,
            &Trigger::Falling {
                channel: "A".into(),
            },
        )
        .unwrap();
        assert_eq!(f, vec![100, 200, 300]);
    }

    #[test]
    fn pulse_width_window() {
        let ev = vec![
            obs(0, "A", "low"),
            obs(10, "A", "high"),
            obs(15, "A", "low"),
            obs(40, "A", "high"),
            obs(90, "A", "low"),
        ];
        let tr = Trigger::PulseWidth {
            channel: "A".into(),
            level: true,
            min_ns: Some(20),
            max_ns: Some(60),
        };
        assert_eq!(find_triggers(&ev, &tr).unwrap(), vec![90]);
        let glitch = Trigger::PulseWidth {
            channel: "A".into(),
            level: true,
            min_ns: None,
            max_ns: Some(10),
        };
        assert_eq!(find_triggers(&ev, &glitch).unwrap(), vec![15]);
    }

    #[test]
    fn timeout_fires_once_per_idle_gap() {
        let ev = vec![
            obs(0, "A", "low"),
            obs(10, "A", "high"),
            obs(20, "A", "low"),
            obs(500, "B", "high"),
            obs(600, "A", "high"),
            obs(1_000, "B", "low"),
        ];
        let tr = Trigger::Timeout {
            channel: "A".into(),
            idle_ns: 100,
        };
        assert_eq!(find_triggers(&ev, &tr).unwrap(), vec![120, 700]);
    }

    #[test]
    fn pattern_evaluated_per_timestamp() {
        let ev = vec![
            obs(0, "A", "low"),
            obs(0, "B", "low"),
            // A and B change together at 10: never A=1,B=0 in between.
            obs(10, "A", "high"),
            obs(10, "B", "high"),
            obs(20, "B", "low"),
            obs(30, "A", "low"),
            obs(40, "A", "high"),
        ];
        let tr = Trigger::Pattern {
            levels: vec![("A".into(), true), ("B".into(), false)],
        };
        assert_eq!(find_triggers(&ev, &tr).unwrap(), vec![20, 40]);
    }

    #[test]
    fn fault_trigger() {
        let mut f = obs(50, "A", "low");
        f.observe.cause = Some("fault".into());
        let ev = vec![obs(0, "A", "high"), f, obs(60, "B", "low")];
        let tr = Trigger::Fault { channel: None };
        assert_eq!(find_triggers(&ev, &tr).unwrap(), vec![50]);
    }

    fn i2c_events() -> Vec<CaptureEvent> {
        use crate::i2c::I2cSynth;
        let mut s = I2cSynth::new(1_000);
        s.start();
        s.byte(0x20 << 1, true);
        s.byte(0x01, true);
        s.stop();
        s.start();
        s.byte(0x48 << 1 | 1, true);
        s.byte(0x77, false);
        s.stop();
        let mut ev = vec![obs(0, "SCL", "high"), obs(0, "SDA", "high")];
        for (t, l) in &s.scl {
            ev.push(obs(*t, "SCL", if *l { "high" } else { "low" }));
        }
        for (t, l) in &s.sda {
            ev.push(obs(*t, "SDA", if *l { "high" } else { "low" }));
        }
        ev.sort_by_key(|e| e.observe.t);
        ev
    }

    #[test]
    fn protocol_trigger_online_matches_offline() {
        let ev = i2c_events();
        let tr = Trigger::Protocol {
            protocol: ProtocolTrigger::I2cAddress {
                scl: "SCL".into(),
                sda: "SDA".into(),
                address: 0x48,
                read: Some(true),
                cfg: I2cConfig::default(),
            },
            history_events: 200,
        };
        let offline = find_triggers(&ev, &tr).unwrap();
        assert_eq!(offline.len(), 1);
        let mut eng = TriggerEngine::new(tr).unwrap();
        let mut online = Vec::new();
        for e in &ev {
            online.extend(eng.push(e).unwrap());
        }
        assert_eq!(online, offline);
    }

    #[test]
    fn ring_capture_pre_post_and_continuous() {
        let ev = square("A", 100, 10);
        let mut rc = RingCapture::new(
            Trigger::Rising {
                channel: "A".into(),
            },
            RingConfig {
                pre_ns: 30,
                post_ns: 60,
                max_events: 64,
                mode: CaptureMode::Continuous,
            },
        )
        .unwrap();
        let mut wins = Vec::new();
        for e in ev {
            wins.extend(rc.push(e).unwrap());
        }
        wins.extend(rc.finish());
        // Rising at 50; window 20..110 holds 50 and 100; re-arms at 150, ...
        assert_eq!(wins[0].trigger_ns, 50);
        assert_eq!(
            wins[0]
                .events
                .iter()
                .map(|e| e.observe.t)
                .collect::<Vec<_>>(),
            vec![50, 100]
        );
        assert_eq!(wins[0].initial.len(), 1);
        assert_eq!(wins[0].initial[0].observe.t, 0);
        assert_eq!(wins.len(), 10);
        assert!(wins[9].post_truncated);
        assert!(!wins[0].pre_truncated);
    }

    #[test]
    fn ring_is_bounded_single_shot() {
        let mut rc = RingCapture::new(
            Trigger::Rising {
                channel: "A".into(),
            },
            RingConfig {
                pre_ns: 1_000,
                post_ns: 0,
                max_events: 8,
                mode: CaptureMode::Single,
            },
        )
        .unwrap();
        let mut wins = Vec::new();
        let mut max_held = 0;
        for e in square("A", 10, 100) {
            wins.extend(rc.push(e).unwrap());
            max_held = max_held.max(rc.held());
        }
        wins.extend(rc.finish());
        assert!(max_held <= 16, "held {max_held}");
        assert!(rc.evicted() > 100);
        // Single shot: only the first rising edge (t=5), before any eviction.
        assert_eq!(wins.len(), 1);
        assert_eq!(wins[0].trigger_ns, 5);
        assert!(!wins[0].pre_truncated);
        assert!(!wins[0].post_truncated);
    }

    #[test]
    fn late_trigger_truncates_pre_window() {
        let mut ev = square("A", 10, 50);
        ev.push(obs(1_000, "B", "low"));
        ev.push(obs(1_010, "B", "high"));
        let mut rc = RingCapture::new(
            Trigger::Rising {
                channel: "B".into(),
            },
            RingConfig {
                pre_ns: 1_000,
                post_ns: 5,
                max_events: 8,
                mode: CaptureMode::Single,
            },
        )
        .unwrap();
        let mut wins = Vec::new();
        for e in ev {
            wins.extend(rc.push(e).unwrap());
        }
        wins.extend(rc.advance_to(2_000).unwrap());
        assert_eq!(wins.len(), 1);
        let w = &wins[0];
        assert_eq!(w.trigger_ns, 1_010);
        assert!(w.pre_truncated);
        assert!(w.events.len() <= 8);
        assert!(!w.post_truncated);
        // Evicted channels still give a starting level.
        assert!(w.initial.iter().any(|e| e.channel() == "A"));
    }

    #[test]
    fn timeout_via_advance_to() {
        let mut rc = RingCapture::new(
            Trigger::Timeout {
                channel: "A".into(),
                idle_ns: 100,
            },
            RingConfig {
                pre_ns: 50,
                post_ns: 10,
                max_events: 16,
                mode: CaptureMode::Single,
            },
        )
        .unwrap();
        assert!(rc.push(obs(0, "A", "low")).unwrap().is_empty());
        assert!(rc.push(obs(30, "A", "high")).unwrap().is_empty());
        assert!(rc.advance_to(100).unwrap().is_empty());
        let w = rc.advance_to(200).unwrap();
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].trigger_ns, 130);
        assert_eq!(w[0].start_ns, 80);
        assert!(w[0].events.is_empty());
        assert_eq!(w[0].initial.len(), 1);
    }

    #[test]
    fn bad_configs() {
        assert!(TriggerEngine::new(Trigger::Timeout {
            channel: "A".into(),
            idle_ns: 0
        })
        .is_err());
        assert!(TriggerEngine::new(Trigger::Pattern { levels: vec![] }).is_err());
        assert!(RingCapture::new(
            Trigger::Rising {
                channel: "A".into()
            },
            RingConfig {
                pre_ns: 0,
                post_ns: 0,
                max_events: 0,
                mode: CaptureMode::Single
            }
        )
        .is_err());
    }
}
