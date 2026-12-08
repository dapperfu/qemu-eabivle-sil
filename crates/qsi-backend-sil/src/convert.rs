// e200 fork only. Not an upstream QEMU file.

//! Conversions between `qsi-client` / `qsi-protocol` values and HAL
//! types. Nothing here invents a field: what the bridge does not send
//! stays `None`.

use qsi_client::{Error as ClientError, Event, Observe};
use qsi_hal::{
    AdcSample, Direction, Edge, HalError, LogicValue, Microvolts, NetName, Observation, PadName,
    PadState, Signal, SimTime,
};
use serde_json::Value;

/// Map a client error onto the HAL's structured error.
pub(crate) fn client_error(err: ClientError) -> HalError {
    match err {
        ClientError::Resolve(e) => HalError::Resolve {
            name: e.name,
            reason: e.reason,
        },
        ClientError::Refused(err) => HalError::Refused {
            code: err.code.as_str().to_string(),
            message: err.message,
        },
        ClientError::Message(m) => HalError::Unexpected(m),
        other => HalError::backend(other),
    }
}

/// An edge from one OBSERVE.
pub(crate) fn edge(obs: &Observe) -> Edge {
    Edge {
        t: SimTime::from_ns(obs.t),
        seq: obs.seq,
        endpoint: obs.id.clone(),
        net: obs
            .net
            .clone()
            .or_else(|| obs.id.strip_prefix("net:").map(str::to_string))
            .map(NetName),
        value: LogicValue::parse(&obs.value),
        voltage: obs.uv,
        cause: obs.cause.clone(),
    }
}

/// Pad state from a SAMPLE_RESULT, completed from the resolved signal
/// (package pin, ball, connectors) and the current owner.
pub(crate) fn pad_state(obs: &Observe, signal: &Signal, owner: Option<String>) -> PadState {
    PadState {
        t: SimTime::from_ns(obs.t),
        endpoint: obs.id.clone(),
        net: obs.net.clone().map(NetName).or_else(|| signal.net.clone()),
        pad: obs.pad.clone().map(PadName).or_else(|| signal.pad.clone()),
        lqfp: signal.lqfp,
        ball: signal.ball.clone(),
        connectors: signal.connectors.clone(),
        value: LogicValue::parse(&obs.value),
        voltage: obs.uv,
        direction: obs.direction.as_deref().map(Direction::parse),
        function: obs.function.clone(),
        contention: obs.contention,
        fault: obs.fault.clone(),
        cause: obs.cause.clone(),
        // SAMPLE_RESULT carries `led`, but qsi_client::Observe does not
        // keep it; report it as unknown rather than derive it.
        led: None,
        // Not in READY or OBSERVE.
        pull: None,
        open_drain: None,
        alternate_functions: None,
        owner,
        adc: obs
            .adc
            .iter()
            .map(|a| AdcSample {
                input: a.input.clone(),
                code: a.code,
                bits: a.bits,
                vref: Microvolts(a.vref_uv),
                undefined: a.undefined,
            })
            .collect(),
    }
}

/// Observations carried by one client event, plus the target time it
/// reports, if any.
pub(crate) fn observations(event: Event) -> (Vec<Observation>, Option<i64>) {
    match event {
        Event::Observe(obs) => {
            let t = obs.t;
            (vec![Observation::Edge(edge(&obs))], Some(t))
        }
        Event::Sync { t, .. } => (Vec::new(), Some(t)),
        Event::Diag {
            t, code, message, ..
        } => (
            vec![Observation::Diag {
                t: SimTime::from_ns(t),
                code,
                message,
            }],
            Some(t),
        ),
        Event::ResetDone { t, cause, .. } => (
            vec![Observation::Reset {
                t: SimTime::from_ns(t),
                cause,
            }],
            Some(t),
        ),
        Event::Refusal(err) => (
            vec![Observation::Diag {
                t: SimTime::from_ns(err.t.unwrap_or(0)),
                code: err.code.as_str().to_string(),
                message: err.message,
            }],
            err.t,
        ),
        Event::Other(frame) if frame.kind == "EDGE_BATCH" => {
            // qsi-client expands EDGE_BATCH into Observe events; keep this
            // arm for frames that still arrive as Other.
            let edges = frame
                .raw
                .get("edges")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(|v| {
                            let seq = v.get("seq").and_then(Value::as_i64)?;
                            Observe::from_value(v, seq, frame.t.unwrap_or(0))
                        })
                        .map(|o| Observation::Edge(edge(&o)))
                        .collect()
                })
                .unwrap_or_default();
            (edges, frame.t)
        }
        Event::Other(frame) => {
            tracing::debug!(kind = %frame.kind, seq = frame.seq, "unsolicited frame");
            (Vec::new(), frame.t)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qsi_client::Frame;

    #[test]
    fn edge_batch_is_expanded_in_order() {
        let frame = Frame::parse(
            r#"{"v":2,"type":"EDGE_BATCH","seq":3,"t":100,"edges":[
            {"v":2,"type":"OBSERVE","seq":1,"t":40,"id":"net:PA3","value":"high","net":"PA3"},
            {"v":2,"type":"OBSERVE","seq":2,"t":80,"id":"net:PA3","value":"low","net":"PA3"}]}"#,
        )
        .unwrap();
        let (obs, t) = observations(Event::Other(frame));
        assert_eq!(t, Some(100));
        let ts: Vec<i64> = obs
            .iter()
            .map(|o| match o {
                Observation::Edge(e) => e.t.as_ns(),
                _ => -1,
            })
            .collect();
        assert_eq!(ts, vec![40, 80]);
    }

    #[test]
    fn unreported_pad_fields_stay_none() {
        let raw = serde_json::json!({"id": "net:PA3", "value": "float", "uv": null});
        let obs = Observe::from_value(&raw, 0, 5).unwrap();
        let signal = Signal {
            name: qsi_hal::SignalName::Net("PA3".into()),
            endpoint: "net:PA3".into(),
            kind: qsi_hal::EndpointKind::Net,
            net: Some(NetName("PA3".into())),
            pad: None,
            lqfp: None,
            ball: None,
            connectors: vec![],
            drivable: true,
        };
        let state = pad_state(&obs, &signal, None);
        assert_eq!(state.value, LogicValue::Float);
        assert_eq!(state.voltage, None);
        assert_eq!(state.direction, None);
        assert_eq!(state.pull, None);
        assert_eq!(state.open_drain, None);
        assert_eq!(state.alternate_functions, None);
    }
}
