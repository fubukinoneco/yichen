use std::time::Duration;

use serde_json::Value;
use yichen_contracts::{
    REMOTE_WIRE_SCHEMA_VERSION, RemoteRequestEnvelope, RemoteRequestEffect,
    RemoteResponseEnvelope, RemoteResponseOutcome, RemoteWireRequest, RemoteWireRequestEnvelope,
    RemoteWireResponse, RemoteWireResponseEnvelope,
};

use crate::{RemoteFrameErrorKind, RemoteTlsConnection};
use crate::binary_data::BinaryRangeTransportEvent;

use super::{ClientError, random_hex};

pub fn exchange_raw(
    connection: &mut RemoteTlsConnection,
    request: &RemoteWireRequest,
    message_id: &str,
) -> Result<RemoteWireResponse, &'static str> {
    exchange_raw_observed(connection, request, message_id, &mut |_| {})
}

/// A trusted caller may associate this exact frame failure with its already
/// accepted task. It is not evidence that the whole source is disconnected.
pub fn exchange_raw_observed(
    connection: &mut RemoteTlsConnection,
    request: &RemoteWireRequest,
    message_id: &str,
    interrupted: &mut dyn FnMut(BinaryRangeTransportEvent),
) -> Result<RemoteWireResponse, &'static str> {
    let envelope = RemoteWireRequestEnvelope {
        schema_version: REMOTE_WIRE_SCHEMA_VERSION,
        message_id: message_id.to_owned(),
        request: request.clone(),
    };
    envelope.validate().map_err(|_| "remote.request_invalid")?;
    connection.send(&envelope).map_err(|error| {
        observe_frame_failure(error.kind(), false, interrupted);
        "remote.request_send_failed"
    })?;
    let response = connection
        .receive_with_deadlines::<RemoteWireResponseEnvelope>(
            Duration::from_secs(15),
            Duration::from_secs(5),
        )
        .map_err(|error| {
            observe_frame_failure(error.kind(), true, interrupted);
            "remote.response_receive_failed"
        })?;
    response.validate().map_err(|_| "remote.response_invalid")?;
    if response.message_id != message_id {
        return Err("remote.response_binding_invalid");
    }
    Ok(response.response)
}

fn observe_frame_failure(kind: RemoteFrameErrorKind, receiving: bool,
    interrupted: &mut dyn FnMut(BinaryRangeTransportEvent)) {
    if frame_failure_is_interruption(kind, receiving)
        && let Some(event) = BinaryRangeTransportEvent::observe_now() {
        interrupted(event);
    }
}

fn frame_failure_is_interruption(kind: RemoteFrameErrorKind, receiving: bool) -> bool {
    use std::io::ErrorKind;
    match kind {
        // Receive truncation is an actual EOF in read_exact_frame. Send-side
        // truncation and local cancellation are deliberately not inferred.
        RemoteFrameErrorKind::ConnectionClosed | RemoteFrameErrorKind::TruncatedFrame => receiving,
        RemoteFrameErrorKind::TimedOut => true,
        RemoteFrameErrorKind::Io(ErrorKind::ConnectionReset | ErrorKind::BrokenPipe) => true,
        _ => false,
    }
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    #[test]
    fn task_frame_observation_excludes_local_format_and_cancellation_failures() {
        use std::io::ErrorKind;
        assert!(frame_failure_is_interruption(RemoteFrameErrorKind::ConnectionClosed, true));
        assert!(frame_failure_is_interruption(RemoteFrameErrorKind::TruncatedFrame, true));
        assert!(frame_failure_is_interruption(RemoteFrameErrorKind::TimedOut, false));
        assert!(frame_failure_is_interruption(RemoteFrameErrorKind::Io(ErrorKind::ConnectionReset), true));
        for kind in [RemoteFrameErrorKind::FrameTooLarge, RemoteFrameErrorKind::InvalidJson,
            RemoteFrameErrorKind::Io(ErrorKind::ConnectionAborted), RemoteFrameErrorKind::Io(ErrorKind::NotConnected),
            RemoteFrameErrorKind::Io(ErrorKind::InvalidInput), RemoteFrameErrorKind::TruncatedFrame] {
            assert!(!frame_failure_is_interruption(kind, false));
        }
    }
}

pub fn exchange(
    connection: &mut RemoteTlsConnection,
    request: RemoteWireRequest,
) -> Result<RemoteWireResponse, ClientError> {
    match exchange_raw(connection, &request, &random_hex::<16>()?)? {
        RemoteWireResponse::Failure { error } => Err(ClientError::Remote(error)),
        response => Ok(response),
    }
}

pub fn session_response(
    request: &RemoteRequestEnvelope<Value>,
    response: RemoteWireResponse,
) -> Result<Value, ClientError> {
    let RemoteWireResponse::Session { response } = response else {
        return match response {
            RemoteWireResponse::Failure { error } => Err(ClientError::Remote(error)),
            _ => Err("remote.response_invalid".into()),
        };
    };
    validate_response_binding(request, &response)?;
    match response.outcome {
        RemoteResponseOutcome::Succeeded { data } => Ok(data),
        RemoteResponseOutcome::Failed { error } => Err(ClientError::Remote(error)),
    }
}

fn validate_response_binding(
    request: &RemoteRequestEnvelope<Value>,
    response: &RemoteResponseEnvelope<Value>,
) -> Result<(), &'static str> {
    response.validate().map_err(|_| "remote.response_invalid")?;
    if response.request_id != request.request_id
        || response.trace.trace_id != request.trace.trace_id
        || response.protocol_version != request.protocol_version
    {
        return Err("remote.response_binding_invalid");
    }
    match (request.effect, &request.idempotency, &response.idempotency) {
        (RemoteRequestEffect::ReadOnly, None, None) => Ok(()),
        (RemoteRequestEffect::Mutation, Some(expected), Some(actual))
            if actual.key == expected.key => Ok(()),
        (RemoteRequestEffect::Mutation, Some(_), None)
            if matches!(response.outcome, RemoteResponseOutcome::Failed { .. }) => Ok(()),
        _ => Err("remote.idempotency_response_invalid"),
    }
}
