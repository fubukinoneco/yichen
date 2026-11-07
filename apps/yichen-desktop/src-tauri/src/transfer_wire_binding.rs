use super::*;
use yichen_contracts::TransferManagementRequest as Action;

pub(super) fn validate_request(request: &RemoteRequestEnvelope<Value>, action: &Action) -> Result<(), &'static str> {
    action.validate().map_err(|_| "transfer.invalid_request")?;
    let read_only = matches!(action, Action::Query { .. } | Action::Queue { .. } | Action::VerifiedRanges { .. });
    if (request.effect == RemoteRequestEffect::ReadOnly) != read_only {
        return Err("remote.capability_effect_mismatch");
    }
    if read_only {
        return if request.idempotency.is_none() { Ok(()) } else { Err("remote.idempotency_unexpected") };
    }
    let idempotency = request.idempotency.as_ref().ok_or("remote.idempotency_required")?;
    idempotency.validate().map_err(|_| "remote.idempotency_binding_invalid")?;
    let operation = match action {
        Action::Enqueue { request } => &request.operation_id,
        Action::RenewTicket { identity } | Action::Pause { identity, .. } | Action::Resume { identity, .. }
            | Action::Cancel { identity, .. } | Action::FinishUpload { identity, .. } => &identity.idempotency_key,
        Action::PrepareReceiverCommit { proof } => &proof.claims.descriptor.identity.idempotency_key,
        Action::ReceiverReceipt { proof } => &proof.claims.receipt.identity.idempotency_key,
        _ => return Err("transfer.invalid_request"),
    };
    let wire_key = yichen_contracts::transfer_operation_wire_key(operation).map_err(|_| "transfer.invalid_request")?;
    let fingerprint = hex(&Sha256::digest(serde_json::to_vec(&request.payload).map_err(|_| "remote.invalid_request")?));
    if idempotency.scope != request.operation || idempotency.key != wire_key || idempotency.request_fingerprint != fingerprint {
        return Err("remote.idempotency_binding_invalid");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{TransferEnqueueRequest, TransferObjectRef, TransferResourceRequest};

    fn enqueue(operation: &str) -> Action {
        Action::Enqueue { request: TransferEnqueueRequest {
            operation_id: operation.into(), chunk_bytes: 65_536,
            resource: TransferResourceRequest::FileUpload { parent_ref: "c".repeat(64), name: "synthetic.bin".into(),
                overwrite: None, total_bytes: 1,
                source: TransferObjectRef { domain: "test.source".into(), object_id: "native-selection".into(),
                    version: "a".repeat(64), binding_generation: 1 } },
        } }
    }

    #[test]
    fn actual_transfer_wire_builder_preserves_canonical_operations_and_binds_every_payload() {
        let existing = "a".repeat(32);
        let hashed = "b".repeat(64);
        for operation in [existing.as_str(), hashed.as_str(), "legal-native/operation:1"] {
            let action = enqueue(operation);
            let first = transfer_client_runtime::request_for_action(&"1".repeat(32), &"2".repeat(32), &action).unwrap();
            let retry = transfer_client_runtime::request_for_action(&first.workspace_id, &"2".repeat(32), &action).unwrap();
            first.validate_wire_size().unwrap();
            validate_request(&first, &action).unwrap();
            validate_request(&retry, &action).unwrap();
            assert_ne!(first.request_id, retry.request_id);
            assert_eq!(first.idempotency, retry.idempotency);
            assert_eq!(first.payload, retry.payload);
            assert_eq!(first.payload["request"]["operation_id"], operation);
            let mut altered = retry.clone();
            altered.payload["request"]["resource"]["name"] = serde_json::json!("different.bin");
            let parsed = serde_json::from_value(altered.payload.clone()).unwrap();
            assert_eq!(validate_request(&altered, &parsed), Err("remote.idempotency_binding_invalid"));
        }
    }

    #[test]
    fn transfer_wire_key_aliases_still_carry_distinct_full_operations_and_payload_fingerprints() {
        let original = "b".repeat(64);
        let alias = yichen_contracts::transfer_operation_wire_key(&original).unwrap();
        let original_action = enqueue(&original);
        let alias_action = enqueue(&alias);
        let original_request = transfer_client_runtime::request_for_action(&"1".repeat(32), &"2".repeat(32), &original_action).unwrap();
        let alias_request = transfer_client_runtime::request_for_action(&original_request.workspace_id, &"2".repeat(32), &alias_action).unwrap();
        let original_binding = original_request.idempotency.as_ref().unwrap();
        let alias_binding = alias_request.idempotency.as_ref().unwrap();
        assert_eq!(original_binding.key, alias_binding.key);
        assert_ne!(original_binding.request_fingerprint, alias_binding.request_fingerprint);
        assert_ne!(original_request.payload, alias_request.payload);
        validate_request(&original_request, &original_action).unwrap();
        validate_request(&alias_request, &alias_action).unwrap();
    }
}
