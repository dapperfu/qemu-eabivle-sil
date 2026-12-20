// e200 fork only. Not an upstream QEMU file.

//! From `READY` to HAL capabilities, identity and resolved signals.
//!
//! `READY` is the only inventory: a name it does not list does not
//! resolve, and a capability it does not advertise is unsupported.
//! Resolution is delegated to [`qsi_client::Inventory::resolve`]; this
//! module only adds the typed view (endpoint kind, connector aliases).

use qsi_client::{Inventory, Ready, Resolved};
use qsi_hal::{
    BackendInfo, Capability, CapabilitySet, EndpointKind, HalError, Microvolts, Nanos, NetName,
    PadName, SessionMode, Signal, SignalName,
};

/// Why bus transactions and devices are unsupported on this bridge.
pub(crate) const NO_BUS_MODEL: &str = "the e200-sil-bridge has no I2C/SPI bus or device \
     model: READY advertises no bus and protocol v2 has no bus messages; only \
     bit-banged signal access over board nets is available";

/// Capabilities from `READY` features, mode and inventory only.
pub(crate) fn capabilities(ready: &Ready) -> CapabilitySet {
    let f = |name: &str| ready.has_feature(name);
    let lockstep = ready.mode == "lockstep";
    let mut caps = CapabilitySet::new();
    let no = |feature: &str| format!("READY does not advertise the {feature} feature");
    let drivable = ready.conns.iter().any(|c| c.role == "signal") || !ready.nets.is_empty();

    if !f("drive") {
        caps.unsupported(Capability::DigitalDrive, no("drive"));
    } else {
        caps.gate(
            Capability::DigitalDrive,
            drivable,
            "READY lists no signal connector pin and no net",
        );
    }
    caps.gate(Capability::DigitalSample, f("sample"), no("sample"));
    caps.gate(
        Capability::DigitalSchedule,
        f("drive") && ready.max_deferred > 0,
        "READY does not advertise drive with a deferred queue (max_deferred)",
    );
    caps.gate(
        Capability::DigitalObserve,
        ready.observe == "events" || f("edge_batch"),
        format!(
            "observe mode {} without the edge_batch feature",
            ready.observe
        ),
    );
    caps.gate(
        Capability::AnalogDrive,
        f("drive") && ready.io_mv > 0,
        "READY does not advertise drive with an I/O supply (io_mv)",
    );
    caps.gate(Capability::AnalogMeasure, f("sample"), no("sample"));
    caps.gate(Capability::AnalogWaveform, f("wave"), no("wave"));
    caps.gate(Capability::PwmGenerate, f("wave"), no("wave"));
    caps.gate(
        Capability::PwmMeasure,
        lockstep,
        "measuring to a time needs a lockstep session",
    );
    let pwm_reason = ready
        .unsupported
        .iter()
        .find(|u| u.kind == "PWM_CONFIG")
        .map(|u| format!("READY lists PWM_CONFIG as unsupported: {}", u.reason))
        .unwrap_or_else(|| "READY does not advertise a timer PWM output model".into());
    caps.unsupported(Capability::PwmPeripheral, pwm_reason);
    caps.gate(Capability::FaultInject, f("fault"), no("fault"));
    caps.gate(
        Capability::FaultSchedule,
        f("fault") && ready.max_deferred > 0,
        "READY does not advertise fault with a deferred queue (max_deferred)",
    );
    caps.gate(Capability::Reset, f("reset"), no("reset"));
    if !f("lockstep") {
        caps.unsupported(Capability::Lockstep, no("lockstep"));
    } else {
        caps.gate(
            Capability::Lockstep,
            lockstep,
            "this session is free-running (HELLO mode free)",
        );
    }
    caps.gate(Capability::EdgeBatch, f("edge_batch"), no("edge_batch"));
    caps.gate(
        Capability::PadInventory,
        f("pads") && !ready.pads.is_empty(),
        "READY lists no pads",
    );
    caps.unsupported(
        Capability::PadPulls,
        "READY and OBSERVE do not report pad pull configuration",
    );
    caps.unsupported(
        Capability::PadAlternateFunctions,
        "READY lists no alternate functions per pad; OBSERVE gives only the active one",
    );
    caps.unsupported(
        Capability::NetNodes,
        "READY does not say which nets jumpers or translators join into one node; \
         aliases resolve per net",
    );
    let bitbang = if !(f("drive") && f("sample")) {
        Some("bit-banging needs the drive and sample features".to_string())
    } else if !lockstep {
        Some("bit-banging samples at exact virtual times, which needs a lockstep session".into())
    } else {
        None
    };
    match bitbang {
        None => {
            caps.support(Capability::I2cBitBang);
            caps.support(Capability::SpiBitBang);
        }
        Some(reason) => {
            caps.unsupported(Capability::I2cBitBang, reason.clone());
            caps.unsupported(Capability::SpiBitBang, reason);
        }
    }
    for cap in [
        Capability::I2cTransaction,
        Capability::I2cDevice,
        Capability::SpiTransaction,
        Capability::SpiDevice,
    ] {
        caps.unsupported(cap, NO_BUS_MODEL);
    }
    caps
}

/// Identity of the target from `READY`.
pub(crate) fn info(ready: &Ready) -> BackendInfo {
    let lockstep = ready.mode == "lockstep";
    BackendInfo {
        machine: ready.machine.clone(),
        board: ready.board.clone(),
        revision: ready.rev.clone(),
        soc: ready.soc.clone(),
        map_hash: ready.map_hash.clone(),
        mode: if lockstep {
            SessionMode::Lockstep
        } else {
            SessionMode::FreeRunning
        },
        io_supply: Microvolts(ready.io_uv()),
        max_deferred: ready.max_deferred,
        quantum: lockstep.then(|| Nanos::from_ns(ready.quantum_ns)),
    }
}

/// Resolve a typed name against `READY`.
pub(crate) fn resolve(inv: &Inventory, name: &SignalName) -> Result<Signal, HalError> {
    let ready = &inv.ready;
    let query = match name {
        SignalName::Connector(id) => {
            // An explicit connector name only matches a connector pin.
            let conn =
                ready
                    .conns
                    .iter()
                    .find(|c| &c.id == id)
                    .ok_or_else(|| HalError::Resolve {
                        name: name.to_string(),
                        reason: format!(
                            "no connector pin {id} on {} Rev. {}",
                            ready.board, ready.rev
                        ),
                    })?;
            return Ok(Signal {
                name: name.clone(),
                endpoint: conn.id.clone(),
                kind: EndpointKind::Connector {
                    role: conn.role.clone(),
                },
                net: conn.net.clone().map(NetName),
                pad: conn
                    .net
                    .as_ref()
                    .and_then(|n| ready.pads.iter().find(|p| &p.net == n))
                    .map(|p| PadName(p.pad.clone())),
                lqfp: None,
                ball: None,
                connectors: conn
                    .net
                    .as_deref()
                    .map(|n| connectors_on(ready, n))
                    .unwrap_or_default(),
                drivable: conn.role == "signal",
            });
        }
        SignalName::Part {
            terminal: Some(_), ..
        } => {
            return Err(HalError::Resolve {
                name: name.to_string(),
                reason: "READY lists parts by net only, without terminals".into(),
            })
        }
        SignalName::Part { part, .. } => format!("part:{part}"),
        SignalName::Bare(n) => n.clone(),
        other => other.to_string(),
    };
    let resolved = inv.resolve(&query).map_err(|e| HalError::Resolve {
        name: name.to_string(),
        reason: e.reason,
    })?;
    Ok(signal(ready, name.clone(), resolved))
}

/// Every pad in `READY`, resolved through its net.
pub(crate) fn pads(inv: &Inventory) -> Vec<Signal> {
    inv.ready
        .pads
        .iter()
        .filter_map(|p| resolve(inv, &SignalName::Pad(p.pad.clone())).ok())
        .collect()
}

fn connectors_on(ready: &Ready, net: &str) -> Vec<String> {
    ready
        .conns
        .iter()
        .filter(|c| c.role == "signal" && c.net.as_deref() == Some(net))
        .map(|c| c.id.clone())
        .collect()
}

fn signal(ready: &Ready, name: SignalName, r: Resolved) -> Signal {
    use qsi_client::Endpoint;
    let kind = match r.kind {
        Endpoint::Net => EndpointKind::Net,
        Endpoint::Pad => EndpointKind::Pad,
        Endpoint::Led => EndpointKind::Led,
        // An FCCU fault input: FAULT only, no net (fccu:ncf:N).
        Endpoint::FaultInput => EndpointKind::Part {
            kind: "fault_input".into(),
        },
        Endpoint::Connector => EndpointKind::Connector {
            role: ready
                .conns
                .iter()
                .find(|c| c.id == r.id)
                .map(|c| c.role.clone())
                .unwrap_or_default(),
        },
        Endpoint::Part => match ready.parts.iter().find(|p| p.id == r.id) {
            Some(p) if p.kind == "button" => EndpointKind::Button,
            Some(p) if p.kind == "pot" => EndpointKind::Potentiometer,
            Some(p) => EndpointKind::Part {
                kind: p.kind.clone(),
            },
            None => EndpointKind::Part {
                kind: String::new(),
            },
        },
    };
    let connectors = r
        .net
        .as_deref()
        .map(|n| connectors_on(ready, n))
        .unwrap_or_default();
    Signal {
        name,
        endpoint: r.id,
        kind,
        net: r.net.map(NetName),
        pad: r.pad.map(PadName),
        lqfp: r.lqfp,
        ball: r.ball,
        connectors,
        drivable: r.drivable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qsi_hal::Support;

    fn ready(mode: &str) -> Ready {
        Ready::from_value(&serde_json::json!({
            "session": "s", "soc": "MPC5744P", "machine": "devkit-mpc5744p",
            "board": "DEVKIT-MPC5744P", "rev": "E1", "source": "schematic",
            "map_hash": "abcd", "codec": "json-lines", "mode": mode,
            "quantum_ns": 1000000, "strict": false, "observe": "events",
            "timebase": {"unit": "ns", "clock": "virtual", "icount": true},
            "io_mv": 3300, "max_line": 65536, "max_deferred": 4096,
            "features": ["drive", "sample", "fault", "reset", "lockstep", "free",
                         "edge_batch", "diag", "wave", "on_disconnect", "pads"],
            "unsupported": [{"type": "PWM_CONFIG", "reason": "no timer output model"}],
            "conns": [
                {"id": "J1-2", "role": "signal", "net": "PA3"},
                {"id": "J1-4", "role": "signal", "net": "PA3"},
                {"id": "J3-7", "role": "power", "net": "VDD"}
            ],
            "nets": ["PA3", "PB3", "VDD", "PF12", "PC11", "AN6"],
            "parts": [
                {"id": "part:SW1", "kind": "button", "net": "PF12"},
                {"id": "part:RV1", "kind": "pot", "net": "AN6"},
                {"id": "led:D7-red", "kind": "led", "net": "PC11", "color": "red"}
            ],
            "pads": [
                {"pad": "PA3", "net": "PA3", "lqfp": 92, "ball": "G15"},
                {"pad": "PB3", "net": "PB3", "lqfp": 116}
            ]
        }))
        .unwrap()
    }

    fn inv(mode: &str) -> Inventory {
        Inventory::from_ready(ready(mode))
    }

    fn r(inv: &Inventory, text: &str) -> Result<Signal, HalError> {
        resolve(inv, &SignalName::parse(text).unwrap())
    }

    #[test]
    fn aliases_resolve_to_one_physical_net() {
        let inv = inv("lockstep");
        let names = [
            "net:PA3",
            "pad:PA3",
            "conn:J1:2",
            "conn:J1-4",
            "pin:92",
            "ball:G15",
            "PA3",
        ];
        let keys: Vec<_> = names
            .iter()
            .map(|n| r(&inv, n).unwrap().physical())
            .collect();
        assert!(keys.iter().all(|k| k == &keys[0]), "{keys:?}");
        let pad = r(&inv, "pad:PA3").unwrap();
        assert_eq!(pad.kind, EndpointKind::Pad);
        assert_eq!(pad.lqfp, Some(92));
        assert_eq!(pad.connectors, vec!["J1-2".to_string(), "J1-4".to_string()]);
        assert_ne!(r(&inv, "net:PB3").unwrap().physical(), keys[0]);
    }

    #[test]
    fn kinds_and_drivability_come_from_ready() {
        let inv = inv("lockstep");
        assert_eq!(r(&inv, "part:SW1").unwrap().kind, EndpointKind::Button);
        assert_eq!(
            r(&inv, "part:RV1").unwrap().kind,
            EndpointKind::Potentiometer
        );
        let led = r(&inv, "led:D7-red").unwrap();
        assert_eq!(led.kind, EndpointKind::Led);
        assert!(!led.drivable);
        let power = r(&inv, "conn:J3:7").unwrap();
        assert!(!power.drivable);
    }

    #[test]
    fn unknown_or_unsupported_names_fail() {
        let inv = inv("lockstep");
        for name in ["net:NOPE", "conn:J9:9", "part:SW1:1", "pin:1", "nothing"] {
            assert!(
                matches!(r(&inv, name), Err(HalError::Resolve { .. })),
                "{name}"
            );
        }
        // A bare name that is a pad and a net of the same name is one endpoint.
        assert!(r(&inv, "PB3").is_ok());
    }

    #[test]
    fn pads_are_listed() {
        let pads = pads(&inv("free"));
        assert_eq!(pads.len(), 2);
        assert_eq!(pads[0].pad, Some(PadName("PA3".into())));
    }

    #[test]
    fn capabilities_follow_ready() {
        let caps = capabilities(&ready("lockstep"));
        for c in [
            Capability::DigitalDrive,
            Capability::DigitalSample,
            Capability::DigitalSchedule,
            Capability::AnalogWaveform,
            Capability::Lockstep,
            Capability::I2cBitBang,
            Capability::SpiBitBang,
            Capability::PadInventory,
        ] {
            assert!(caps.supports(c), "{c}");
        }
        for c in [
            Capability::I2cTransaction,
            Capability::I2cDevice,
            Capability::SpiTransaction,
            Capability::SpiDevice,
            Capability::PadPulls,
            Capability::NetNodes,
        ] {
            assert!(caps.require(c).unwrap_err().is_unsupported(), "{c}");
        }
        match caps.get(Capability::PwmPeripheral) {
            Support::Unsupported(reason) => {
                assert!(
                    reason.contains("PWM_CONFIG")
                        || reason.contains("no timer")
                        || reason.contains("WAVE")
                        || reason.contains("harness"),
                    "{reason}"
                );
            }
            Support::Supported => panic!("PWM_CONFIG is unsupported"),
        }
    }

    #[test]
    fn free_session_gates_bitbang_and_lockstep() {
        let caps = capabilities(&ready("free"));
        assert!(!caps.supports(Capability::I2cBitBang));
        assert!(!caps.supports(Capability::Lockstep));
        assert!(!caps.supports(Capability::PwmMeasure));
        assert!(caps.supports(Capability::DigitalDrive));
    }

    #[test]
    fn missing_features_are_unsupported() {
        let mut ready = ready("lockstep");
        ready.features = vec!["sample".into()];
        let caps = capabilities(&ready);
        assert!(!caps.supports(Capability::DigitalDrive));
        assert!(!caps.supports(Capability::AnalogWaveform));
        assert!(!caps.supports(Capability::I2cBitBang));
        assert!(caps.supports(Capability::DigitalSample));
    }

    #[test]
    fn info_reports_mode_and_supply() {
        let i = info(&ready("lockstep"));
        assert_eq!(i.mode, SessionMode::Lockstep);
        assert_eq!(i.io_supply, Microvolts(3_300_000));
        assert_eq!(i.quantum, Some(Nanos::from_ms(1)));
        assert_eq!(info(&ready("free")).quantum, None);
    }
}
