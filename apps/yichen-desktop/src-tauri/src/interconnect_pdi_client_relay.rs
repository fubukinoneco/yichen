use super::*;
use serde::de::DeserializeOwned;
use yichen_contracts::{
    PdiDeliveryRefV1, PdiIssuedEventSourceV3, PdiRelayAckV3, PdiRelayAcknowledgedV3,
    PdiRelayAiPublishV3, PdiRelayAiReceiptRequestV3, PdiRelayAiReceiptV3,
    PdiRelayEventSourceRequestV3, PdiRelayEventsV3, PdiRelayPullV3,
    PdiRelayScopeV1, PdiRelayScopesRequestV1, PdiRelayScopesV1,
    PdiConnectionKeepaliveRequestV1, PdiConnectionKeepaliveAckV1,
    PdiPersonalRosterRequestV1, PdiPersonalRosterV1, PdiPersonalRosterAudienceV1,
    PdiSourceConnectionObservationV1,
};

const INVALID: &str = "remote.response_binding_invalid";

fn decode<T: DeserializeOwned>(value: &Value) -> Result<T, &'static str> {
    serde_json::from_value(value.clone()).map_err(|_| INVALID)
}

fn scope_binding(target: &VerifiedPdiTarget, scope: &PdiRelayScopeV1) -> Result<(), &'static str> {
    scope.validate().map_err(|_| INVALID)?;
    if matches!(scope, PdiRelayScopeV1::Personal { workspace_id } if workspace_id != target.workspace_id()) {
        return Err(INVALID);
    }
    Ok(())
}

fn delivery_binding(target: &VerifiedPdiTarget, delivery: &PdiDeliveryRefV1) -> Result<(), &'static str> {
    delivery.validate().map_err(|_| INVALID)?;
    scope_binding(target, &delivery.scope)?;
    if delivery.target_source_ref != target.receiver_source_ref() {
        return Err(INVALID);
    }
    Ok(())
}

fn request_inner(target: &VerifiedPdiTarget, operation: &str, payload: &Value) -> Result<(), &'static str> {
    match operation {
        yichen_interconnect::client::KEEPALIVE_OPERATION => { let _: PdiConnectionKeepaliveRequestV1 = decode(payload)?; }
        "pdi.roster" => { let _: PdiPersonalRosterRequestV1 = decode(payload)?; }
        "pdi.relay_scopes" => { let _: PdiRelayScopesRequestV1 = decode(payload)?; }
        "pdi.pull" => {
            let pull: PdiRelayPullV3 = decode(payload)?;
            pull.validate().map_err(|_| INVALID)?;
            scope_binding(target, &pull.scope)?;
        }
        "pdi.event_source" => {
            let source: PdiRelayEventSourceRequestV3 = decode(payload)?;
            delivery_binding(target, &source.delivery)?;
        }
        "pdi.ack" => {
            let ack: PdiRelayAckV3 = decode(payload)?;
            ack.validate().map_err(|_| INVALID)?;
            for delivery in &ack.deliveries { delivery_binding(target, delivery)?; }
        }
        "pdi.ai_publish" | "pdi.content_ai_publish_v1" => {
            let publish: PdiRelayAiPublishV3 = decode(payload)?;
            publish.validate().map_err(|_| INVALID)?;
            delivery_binding(target, &publish.delivery)?;
            if operation=="pdi.content_ai_publish_v1" {
                let output:yichen_contracts::PdiConversationContentOutputV1=decode(&publish.output)?;
                output.validate().map_err(|_|INVALID)?;
            }
        }
        "pdi.ai_receipt" => {
            let receipt: PdiRelayAiReceiptRequestV3 = decode(payload)?;
            if receipt.publication_id.is_empty() || receipt.publication_id.len() > 256
                || receipt.publication_id.chars().any(char::is_control) {
                return Err(INVALID);
            }
            delivery_binding(target, &receipt.delivery)?;
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn validate_relay_request(target: &VerifiedPdiTarget, operation: &str, payload: &Value) -> Result<(), &'static str> {
    request_inner(target, operation, payload).map_err(|_| "workspace.invalid_request")
}

/// Validates wire evidence against the native target. This is not an admission
/// grant; original issued-row and source authorization remain Host-owned.
pub(super) fn validate_relay_result(
    target: &VerifiedPdiTarget,
    request: &RemoteRequestEnvelope<Value>,
    data: &Value,
) -> Result<bool, &'static str> {
    request_inner(target, &request.operation, &request.payload)?;
    if request.operation == "pdi.directory" {
        for contact in data.get("contacts").and_then(Value::as_array).ok_or(INVALID)? {
            let connection = contact.get("source_connection").ok_or(INVALID)?;
            if !connection.is_null() {
                decode::<PdiSourceConnectionObservationV1>(connection)?.validate().map_err(|_| INVALID)?;
            }
        }
    }
    match request.operation.as_str() {
        yichen_interconnect::client::KEEPALIVE_OPERATION => {
            let ack: PdiConnectionKeepaliveAckV1 = decode(data)?;
            ack.validate_source_binding(&target.host_source_ref(),&target.receiver_source_ref())
                .map_err(|_| INVALID)?;
        }
        "pdi.roster" => {
            let roster: PdiPersonalRosterV1 = decode(data)?;
            roster.validate_source_binding(&target.host_source_ref(),PdiPersonalRosterAudienceV1::CurrentProjection)
                .map_err(|_| INVALID)?;
        }
        "pdi.relay_scopes" => {
            let scopes: PdiRelayScopesV1 = decode(data)?;
            scopes.validate_source_binding(&target.host_source_ref(), &target.receiver_source_ref())
                .map_err(|_| INVALID)?;
        }
        "pdi.pull" => {
            let pull: PdiRelayPullV3 = decode(&request.payload)?;
            let page: PdiRelayEventsV3 = decode(data)?;
            if page.events.len() > usize::from(pull.limit) { return Err(INVALID); }
            let mut event_ids = std::collections::BTreeSet::new();
            for issued in &page.events {
                issued.validate().map_err(|_| INVALID)?;
                delivery_binding(target, &issued.delivery)?;
                if issued.delivery.scope != pull.scope || !event_ids.insert(&issued.event.event_id) {
                    return Err(INVALID);
                }
            }
            if let Some(cursor) = &page.next_cursor {
                cursor.validate().map_err(|_| INVALID)?;
                if cursor.scope != pull.scope { return Err(INVALID); }
            }
        }
        "pdi.event_source" => {
            let expected: PdiRelayEventSourceRequestV3 = decode(&request.payload)?;
            let issued: PdiIssuedEventSourceV3 = decode(data)?;
            issued.validate().map_err(|_| INVALID)?;
            if issued.delivery != expected.delivery { return Err(INVALID); }
        }
        "pdi.ack" => {
            let sent: PdiRelayAckV3 = decode(&request.payload)?;
            let ack: PdiRelayAcknowledgedV3 = decode(data)?;
            for (index, delivery) in ack.acknowledged_deliveries.iter().enumerate() {
                if !sent.deliveries.contains(delivery)
                    || ack.acknowledged_deliveries[..index].contains(delivery) {
                    return Err(INVALID);
                }
            }
        }
        "pdi.ai_publish" | "pdi.content_ai_publish_v1" | "pdi.ai_receipt" => {
            let publication_id = request.payload.get("publication_id").and_then(Value::as_str).ok_or(INVALID)?;
            let delivery: PdiDeliveryRefV1 = decode(request.payload.get("delivery").ok_or(INVALID)?)?;
            let receipt: PdiRelayAiReceiptV3 = decode(data)?;
            match receipt {
                PdiRelayAiReceiptV3::Published {
                    publication_id: actual, receipt_id, source_workspace_id, source_device_id,
                    event_id, conversation_id, output_sha256, delivery: confirmed,
                } => {
                    if actual != publication_id || confirmed != delivery
                        || source_workspace_id != target.workspace_id() || source_device_id != target.owner_device_id()
                        || event_id != delivery.event_id || !hex_id(&receipt_id, 32)
                        || !hex_id(&conversation_id, 32) || !hex_id(&output_sha256, 64) {
                        return Err(INVALID);
                    }
                    if matches!(request.operation.as_str(),"pdi.ai_publish"|"pdi.content_ai_publish_v1") {
                        let sent: PdiRelayAiPublishV3 = decode(&request.payload)?;
                        if conversation_id != sent.conversation_id || output_sha256 != sent.output_sha256 {
                            return Err(INVALID);
                        }
                    }
                }
                PdiRelayAiReceiptV3::NotFound { publication_id: actual, delivery: confirmed } => {
                    if matches!(request.operation.as_str(),"pdi.ai_publish"|"pdi.content_ai_publish_v1") || actual != publication_id || confirmed != delivery {
                        return Err(INVALID);
                    }
                }
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn hex_id(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
