//! Conversions between `qsi-client` / `qsi-protocol` values and HAL
//! types. Nothing here invents a field: what the simulator does not
//! send stays `None`.

use qsi_client::{Error as ClientError, Observe};
use qsi_hal::{
    AdcSample, Direction, Edge, HalError, LogicValue, Microvolts, NetName, PadName, PadState,
    Signal, SimTime,
};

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

/// An edge from one recorded change.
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

/// Pad state from a sample, completed from the resolved signal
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
        // A lamp is an endpoint of its own, `led:<name>`, whose value is
        // on or off.
        led: None,
        // The simulator does not report these.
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
