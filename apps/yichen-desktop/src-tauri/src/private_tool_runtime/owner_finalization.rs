//! Caller-owned business finalization is durable; native authority never is.

use super::*;
use crate::component_user_data::loan::{
    ComponentUserDataDocumentReadback, ComponentUserDataFinalizationReadback,
};

const RECORD_FORMAT: &str = "yichen-caller-handoff-finalization";
const RECORD_STATE: &str = "delivery_finalized_release_pending";
const RECORD_LIMIT: usize = 64 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct DurableOwnerIdentity {
    person_id: String,
    workspace_id: String,
    principal_id: String,
    device_id: String,
    component_id: String,
    instance_id: String,
    epoch_sha256: String,
}

impl DurableOwnerIdentity {
    fn from_loan(loan: &RuntimeLoan) -> Result<Self, &'static str> {
        let (person, component, instance) = loan.caller.component_route()?;
        if person != loan.owner.person_id {
            return Err(SCOPE_MISMATCH);
        }
        Ok(Self {
            person_id: person.to_owned(),
            workspace_id: loan.owner.workspace_id.clone(),
            principal_id: loan.owner.principal_id.clone(),
            device_id: loan.owner.device_id.clone(),
            component_id: component.to_owned(),
            instance_id: instance.to_owned(),
            epoch_sha256: raw_sha256(loan.owner.epoch.as_bytes()),
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct DurableTaskIdentity {
    loan_id: String,
    declaration_sha256: String,
    task_port_ref: String,
    caller_idempotency_key: String,
    external_task_ref: Option<String>,
    execution_ref: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct OwnerFinalizationLocator {
    schema_version: String,
    finalization_id: String,
    relative_path: String,
    identity: DurableOwnerIdentity,
    task: DurableTaskIdentity,
}

impl OwnerFinalizationLocator {
    pub(super) fn for_loan(
        loan: &RuntimeLoan,
        binding: &PersistentConsumptionBinding,
        store: &str,
    ) -> Result<Self, &'static str> {
        let identity = DurableOwnerIdentity::from_loan(loan)?;
        let submitted = loan.submitted_task.lock().map_err(|_| UNAVAILABLE)?;
        let submitted = submitted.as_ref().ok_or(SCOPE_MISMATCH)?;
        let task = DurableTaskIdentity {
            loan_id: loan.handle.loan_id().to_owned(),
            declaration_sha256: loan.declaration.declaration_sha256.clone(),
            task_port_ref: loan.declaration.task_port_ref.clone(),
            caller_idempotency_key: loan.declaration.caller_idempotency_key.clone(),
            external_task_ref: submitted.external_task_ref.clone(),
            execution_ref: binding.execution_ref.clone(),
        };
        let finalization_id = locator_id(&identity, &task, binding)?;
        Ok(Self {
            schema_version: "1.0".to_owned(),
            relative_path: record_path(store, &finalization_id)?,
            finalization_id,
            identity,
            task,
        })
    }

    fn validate(&self, receipt: &OwnerConsumptionReceipt) -> Result<(), &'static str> {
        if self.schema_version != "1.0"
            || self.task.loan_id != receipt.loan_id
            || self.task.task_port_ref != receipt.binding.task_port_ref
            || self.task.execution_ref != receipt.binding.execution_ref
            || !digest(&self.task.declaration_sha256)
            || !reference(&self.task.loan_id)
            || !reference(&self.task.task_port_ref)
            || !reference(&self.task.execution_ref)
            || self.task.caller_idempotency_key.is_empty()
            || self.task.caller_idempotency_key.len() > 200
            || self.finalization_id != locator_id(&self.identity, &self.task, &receipt.binding)?
            || self.relative_path
                != record_path(&receipt.store_relative_path, &self.finalization_id)?
        {
            return Err(SCOPE_MISMATCH);
        }
        Ok(())
    }
}

fn locator_id(
    identity: &DurableOwnerIdentity,
    task: &DurableTaskIdentity,
    binding: &PersistentConsumptionBinding,
) -> Result<String, &'static str> {
    pdi_relay_canonical_sha256(
        &json!({"format":"yichen-owner-finalization-key","version":1,
        "identity":identity,"task":task,"binding":binding}),
    )
    .map_err(|_| INVALID)
}

fn record_path(store: &str, id: &str) -> Result<String, &'static str> {
    if store.is_empty() || !digest(id) || store.ends_with('/') {
        return Err(INVALID);
    }
    Ok(format!("{store}/handoff-finalization/{id}.json"))
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct FinalizationDelivery {
    resource_ref: String,
    store_relative_path: String,
    revision: u64,
    body_sha256: String,
    head_sha256: String,
    head_pair_sha256: [Option<String>; 2],
    size_bytes: u64,
    binding_pointer: String,
    delivery_pointer: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct OwnerBusinessFinalization {
    format: String,
    version: u16,
    state: String,
    finalization_id: String,
    receipt_ref: String,
    receipt_sha256: String,
    runtime_evidence: String,
    consumption_receipt: OwnerConsumptionReceipt,
    acknowledgement_request: Value,
    acknowledgement_response: Value,
    delivery: FinalizationDelivery,
    runtime_release: String,
}

impl OwnerBusinessFinalization {
    fn seal(mut self) -> Result<Self, &'static str> {
        let hash = receipt_hash(&self)?;
        self.receipt_ref = format!("private-owner-delivery:{hash}");
        self.receipt_sha256 = hash;
        Ok(self)
    }

    fn validate(&self) -> Result<(), &'static str> {
        validate_consumption_receipt(&self.consumption_receipt)?;
        validate_ack_pair(
            &self.consumption_receipt,
            &self.acknowledgement_request,
            &self.acknowledgement_response,
        )?;
        if self.format != RECORD_FORMAT
            || self.version != 1
            || self.state != RECORD_STATE
            || self.runtime_release != "unattested"
            || self.runtime_evidence != "original_runtime"
            || self.finalization_id != self.consumption_receipt.finalization.finalization_id
            || self.delivery.resource_ref != self.consumption_receipt.resource_ref
            || self.delivery.store_relative_path != self.consumption_receipt.store_relative_path
            || self.delivery.binding_pointer != self.consumption_receipt.binding_pointer
            || !digest(&self.delivery.body_sha256)
            || !digest(&self.delivery.head_sha256)
            || self
                .delivery
                .head_pair_sha256
                .iter()
                .flatten()
                .any(|hash| !digest(hash))
            || self.receipt_sha256 != receipt_hash(self)?
            || self.receipt_ref != format!("private-owner-delivery:{}", self.receipt_sha256)
        {
            return Err(SCOPE_MISMATCH);
        }
        validate_document_proposal(&self.delivery.body_sha256, &self.delivery.delivery_pointer)
    }

    fn bytes(&self) -> Result<Vec<u8>, &'static str> {
        self.validate()?;
        let bytes = serde_json::to_vec(self).map_err(|_| INVALID)?;
        if bytes.len() > RECORD_LIMIT {
            return Err(INVALID);
        }
        Ok(bytes)
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.len() > RECORD_LIMIT {
            return Err(INVALID);
        }
        let record: Self = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
        record.validate()?;
        Ok(record)
    }
}

fn receipt_hash<T: Serialize>(value: &T) -> Result<String, &'static str> {
    let mut value = serde_json::to_value(value).map_err(|_| INVALID)?;
    let value = value.as_object_mut().ok_or(INVALID)?;
    value.remove("receipt_ref");
    value.remove("receipt_sha256");
    pdi_relay_canonical_sha256(&Value::Object(value.clone())).map_err(|_| INVALID)
}

fn validate_consumption_receipt(receipt: &OwnerConsumptionReceipt) -> Result<(), &'static str> {
    if receipt.schema_version != "1.0"
        || !digest(&receipt.receipt_sha256)
        || receipt.receipt_sha256 != receipt_hash(receipt)?
        || receipt.receipt_ref != format!("private-owner-receipt:{}", receipt.receipt_sha256)
        || !matches!(receipt.binding.disposition.as_str(), "accepted" | "dropped")
        || !digest(&receipt.binding.target_sha256)
        || !digest(&receipt.binding.report_sha256)
        || !digest(&receipt.binding.final_record_sha256)
    {
        return Err(SCOPE_MISMATCH);
    }
    receipt.finalization.validate(receipt)
}

fn validate_ack_pair(
    receipt: &OwnerConsumptionReceipt,
    request: &Value,
    response: &Value,
) -> Result<(), &'static str> {
    if request.get("schema_version").and_then(Value::as_str) != Some("2.0")
        || request.get("operation").and_then(Value::as_str) != Some("llm.task.terminal-report.ack")
        || request.get("report_ref").and_then(Value::as_str) != Some(&receipt.binding.report_ref)
        || request.get("disposition").and_then(Value::as_str) != Some(&receipt.binding.disposition)
        || request
            .get("caller_idempotency_key")
            .and_then(Value::as_str)
            .is_none_or(|key| key.is_empty() || key.len() > 256)
        || response.get("schema_version").and_then(Value::as_str) != Some("2.0")
        || response.get("operation").and_then(Value::as_str)
            != Some("llm.task.terminal-report.ack.result")
        || ["caller_idempotency_key", "report_ref", "disposition"]
            .iter()
            .any(|key| request.get(key) != response.get(key))
        || response.get("acknowledged").and_then(Value::as_bool) != Some(true)
        || response.get("error") != Some(&Value::Null)
        || response
            .get("acknowledged_at_unix_ms")
            .and_then(Value::as_u64)
            .is_none()
    {
        return Err(SCOPE_MISMATCH);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrivateToolOwnerFinalizationMode {
    FirstPublish,
    ReadOnlyReconcile,
}

struct PublicationProgress {
    attempted: bool,
    confirmed: bool,
}

struct PublicationIntent {
    record: OwnerBusinessFinalization,
    bytes: Vec<u8>,
    progress: Mutex<PublicationProgress>,
}

/// Only the original, still-live native holder can finish this operation.
/// A disk record never reconstructs its authority or restarts a task.
#[derive(Clone)]
pub(crate) struct PrivateToolOwnerFinalizationProof {
    state: Weak<OwnerHandoffState>,
    caller: NativeCallerScope,
    authority_id: String,
    resource_ref: String,
    store_relative_path: String,
    intent: Option<Arc<PublicationIntent>>,
}

impl PrivateToolOwnerFinalizationProof {
    pub(crate) fn require_current_session(&self) -> Result<(), &'static str> {
        self.state
            .upgrade()
            .ok_or(UNAVAILABLE)?
            .session
            .as_ref()
            .map_or(Ok(()), NativeWorkbenchSession::require_current)
    }
    pub(crate) fn matches(&self, loan_id: &str, caller: &NativeCallerScope) -> bool {
        self.authority_id == loan_id && &self.caller == caller
    }
    pub(crate) fn matches_store(&self, resource_ref: &str, store_relative_path: &str) -> bool {
        self.resource_ref == resource_ref && self.store_relative_path == store_relative_path
    }
    pub(crate) fn relative_path(&self) -> &str {
        self.intent.as_ref().map_or("", |intent| {
            intent
                .record
                .consumption_receipt
                .finalization
                .relative_path
                .as_str()
        })
    }
    pub(crate) fn expected_bytes(&self) -> &[u8] {
        self.intent
            .as_ref()
            .map_or(&[], |intent| intent.bytes.as_slice())
    }
    pub(crate) fn mode(&self) -> PrivateToolOwnerFinalizationMode {
        if self.intent.as_ref().is_some_and(|intent| {
            intent
                .progress
                .lock()
                .is_ok_and(|progress| !progress.attempted && !progress.confirmed)
        }) {
            PrivateToolOwnerFinalizationMode::FirstPublish
        } else {
            PrivateToolOwnerFinalizationMode::ReadOnlyReconcile
        }
    }
    fn validate_intent(&self) -> Result<(), &'static str> {
        self.require_current_session()?;
        let intent = self.intent.as_ref().ok_or(SCOPE_MISMATCH)?;
        let state = self.state.upgrade().ok_or(UNAVAILABLE)?;
        let lifecycle = state.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
        if !lifecycle.closing
            || lifecycle.fully_released
            || lifecycle.active_resource_leases != 1
            || !lifecycle
                .finalization
                .as_ref()
                .and_then(|proof| proof.intent.as_ref())
                .is_some_and(|actual| Arc::ptr_eq(actual, intent))
        {
            return Err(PENDING);
        }
        Ok(())
    }
    pub(crate) fn validate_before_publish(&self) -> Result<(), &'static str> {
        self.validate_intent()?;
        let mut progress = self
            .intent
            .as_ref()
            .ok_or(SCOPE_MISMATCH)?
            .progress
            .lock()
            .map_err(|_| UNAVAILABLE)?;
        if progress.attempted || progress.confirmed {
            return Err(UNKNOWN_WRITE);
        }
        progress.attempted = true;
        Ok(())
    }
    pub(crate) fn validate_before_readback(&self) -> Result<(), &'static str> {
        self.validate_intent()
    }
    pub(crate) fn with_access<T>(
        &self,
        operation: impl FnOnce() -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        self.require_current_session()?;
        let state = self.state.upgrade().ok_or(UNAVAILABLE)?;
        {
            let mut lifecycle = state.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
            if !lifecycle.closing
                || lifecycle.fully_released
                || lifecycle.active_resource_leases != 0
                || !lifecycle
                    .finalization
                    .as_ref()
                    .and_then(|proof| proof.intent.as_ref())
                    .is_some_and(|actual| {
                        self.intent
                            .as_ref()
                            .is_some_and(|intent| Arc::ptr_eq(actual, intent))
                    })
            {
                return Err(PENDING);
            }
            lifecycle.active_resource_leases = 1;
        }
        let _lease = OwnerHandoffResourceLease { state };
        operation()
    }
    fn confirm(
        &self,
        readback: &ComponentUserDataFinalizationReadback,
    ) -> Result<OwnerBusinessFinalization, &'static str> {
        self.validate_before_readback()?;
        if readback.relative_path != self.relative_path()
            || readback.bytes != self.expected_bytes()
            || readback.sha256 != raw_sha256(&readback.bytes)
            || readback.size_bytes != readback.bytes.len() as u64
        {
            return Err(SCOPE_MISMATCH);
        }
        let intent = self.intent.as_ref().ok_or(SCOPE_MISMATCH)?;
        intent.progress.lock().map_err(|_| UNAVAILABLE)?.confirmed = true;
        Ok(intent.record.clone())
    }
}

impl DesktopPrivateToolState {
    pub(super) fn owner_finish_durable(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        loan: &Arc<RuntimeLoan>,
        request: &PrivateToolOwnerFinishRequest,
    ) -> Result<Value, &'static str> {
        validate_document_proposal(&request.body_sha256, &request.delivery_pointer)?;
        let (finished, pending) = {
            let lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
            (lifecycle.finished.clone(), lifecycle.finalization.clone())
        };
        if let Some(finished) = finished {
            if !finished_matches_request(&finished, request) {
                return Err(SUBMISSION_CONFLICT);
            }
            return self.release_owner_resources(loan, finished);
        }
        let owner = loan
            .resources
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .owner
            .clone()
            .ok_or(SCOPE_MISMATCH)?;
        let finish = |proof: &PrivateToolOwnerFinalizationProof, readback| {
            let record = proof.confirm(&readback)?;
            let finished = finished_receipt(request, &record)?;
            let mut lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
            lifecycle.finished = Some(finished.clone());
            Ok(finished)
        };
        let finished = if let Some(proof) = pending {
            let record = &proof.intent.as_ref().ok_or(UNAVAILABLE)?.record;
            if !record_matches_finish(record, request) {
                return Err(SUBMISSION_CONFLICT);
            }
            if proof.mode() == PrivateToolOwnerFinalizationMode::ReadOnlyReconcile {
                owner.with_finalization_readback(
                    identity,
                    components,
                    &proof,
                    &request.resource_ref,
                    finish,
                )?
            } else {
                let access = owner.authorize_finalization_document_read(
                    &proof,
                    &request.resource_ref,
                    &request.store_relative_path,
                )?;
                let id = record.finalization_id.clone();
                owner.with_finalization_document(
                    identity,
                    components,
                    &access,
                    request.revision,
                    &request.body_sha256,
                    &id,
                    |_document, existing| {
                        if existing
                            .as_ref()
                            .is_some_and(|bytes| bytes.as_slice() != proof.expected_bytes())
                        {
                            return Err(SUBMISSION_CONFLICT);
                        }
                        Ok(proof.clone())
                    },
                    finish,
                )?
            }
        } else {
            let proof = self.owner_proof(
                loan,
                PrivateToolOwnerHandoffAccessKind::Read,
                &request.resource_ref,
                &request.store_relative_path,
                "finish",
            )?;
            let access = owner.authorize_document_read(
                &proof,
                &request.resource_ref,
                &request.store_relative_path,
            )?;
            let id = {
                let lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
                lifecycle
                    .consumption
                    .as_ref()
                    .ok_or(SCOPE_MISMATCH)?
                    .finalization
                    .finalization_id
                    .clone()
            };
            owner.with_finalization_document(
                identity,
                components,
                &access,
                request.revision,
                &request.body_sha256,
                &id,
                |document, existing| {
                    self.prepare_live_finalization(loan, request, document, existing)
                },
                finish,
            )?
        };
        self.release_owner_resources(loan, finished)
    }

    fn prepare_live_finalization(
        &self,
        loan: &Arc<RuntimeLoan>,
        request: &PrivateToolOwnerFinishRequest,
        document: ComponentUserDataDocumentReadback,
        existing: Option<Vec<u8>>,
    ) -> Result<PrivateToolOwnerFinalizationProof, &'static str> {
        let body: Value = serde_json::from_slice(&document.bytes).map_err(|_| INVALID)?;
        let delivery: PersistentDeliveryBinding = serde_json::from_value(
            body.pointer(&request.delivery_pointer)
                .cloned()
                .ok_or(INVALID)?,
        )
        .map_err(|_| INVALID)?;
        validate_store_peers(&loan.handoff, &request.store_relative_path)?;
        let mut lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
        if lifecycle.closing || lifecycle.fully_released || lifecycle.finalization.is_some() {
            return Err(PENDING);
        }
        let receipt = lifecycle.consumption.as_ref().ok_or(SCOPE_MISMATCH)?;
        let ack_request = lifecycle
            .acknowledgement_request
            .as_ref()
            .ok_or(SCOPE_MISMATCH)?;
        let ack_response = lifecycle
            .acknowledgement_response
            .as_ref()
            .ok_or("llm.workbench.private_tool.acknowledgement_unconfirmed")?;
        validate_delivery(receipt, &delivery, ack_request, ack_response)?;
        if receipt.resource_ref != request.resource_ref
            || receipt.store_relative_path != request.store_relative_path
        {
            return Err(SCOPE_MISMATCH);
        }
        let actual_binding: PersistentConsumptionBinding = serde_json::from_value(
            body.pointer(&receipt.binding_pointer)
                .cloned()
                .ok_or(INVALID)?,
        )
        .map_err(|_| INVALID)?;
        if actual_binding != receipt.binding {
            return Err(SCOPE_MISMATCH);
        }
        ensure_store_settled(
            &lifecycle,
            &request.resource_ref,
            &request.store_relative_path,
        )?;
        if lifecycle
            .writes
            .values()
            .any(|write| write.state != WriteState::Applied)
        {
            return Err(UNKNOWN_WRITE);
        }
        if self
            .broker
            .status(&loan.caller, loan.handle.loan_id())?
            .phase
            != crate::private_tool_host::PrivateToolLoanPhase::Released
        {
            return Err("llm.workbench.private_tool.execution_not_retired");
        }
        let record = OwnerBusinessFinalization {
            format: RECORD_FORMAT.to_owned(),
            version: 1,
            state: RECORD_STATE.to_owned(),
            finalization_id: receipt.finalization.finalization_id.clone(),
            receipt_ref: String::new(),
            receipt_sha256: String::new(),
            runtime_evidence: "original_runtime".to_owned(),
            consumption_receipt: receipt.clone(),
            acknowledgement_request: ack_request.clone(),
            acknowledgement_response: ack_response.clone(),
            delivery: FinalizationDelivery {
                resource_ref: request.resource_ref.clone(),
                store_relative_path: request.store_relative_path.clone(),
                revision: document.revision,
                body_sha256: document.body_sha256,
                head_sha256: document.head_sha256,
                head_pair_sha256: document.head_pair_sha256,
                size_bytes: document.size_bytes,
                binding_pointer: receipt.binding_pointer.clone(),
                delivery_pointer: request.delivery_pointer.clone(),
            },
            runtime_release: "unattested".to_owned(),
        }
        .seal()?;
        let (record, bytes) = match existing {
            Some(bytes) => {
                let existing = OwnerBusinessFinalization::from_bytes(&bytes)?;
                if !same_business_record(&existing, &record)
                    || !record_matches_finish(&existing, request)
                {
                    return Err(SUBMISSION_CONFLICT);
                }
                (existing, bytes)
            }
            None => {
                let bytes = record.bytes()?;
                (record, bytes)
            }
        };
        let intent = Arc::new(PublicationIntent {
            record,
            bytes,
            progress: Mutex::new(PublicationProgress {
                attempted: false,
                confirmed: false,
            }),
        });
        let proof = PrivateToolOwnerFinalizationProof {
            state: Arc::downgrade(&loan.handoff),
            caller: loan.caller.clone(),
            authority_id: loan.handle.loan_id().to_owned(),
            resource_ref: request.resource_ref.clone(),
            store_relative_path: request.store_relative_path.clone(),
            intent: Some(intent),
        };
        lifecycle.closing = true;
        lifecycle.finalization = Some(proof.clone());
        Ok(proof)
    }
}

fn same_business_record(
    left: &OwnerBusinessFinalization,
    right: &OwnerBusinessFinalization,
) -> bool {
    left.finalization_id == right.finalization_id
        && left.consumption_receipt == right.consumption_receipt
        && left.acknowledgement_request == right.acknowledgement_request
        && left.acknowledgement_response == right.acknowledgement_response
        && left.delivery.resource_ref == right.delivery.resource_ref
        && left.delivery.store_relative_path == right.delivery.store_relative_path
        && left.delivery.binding_pointer == right.delivery.binding_pointer
        && left.delivery.delivery_pointer == right.delivery.delivery_pointer
}
fn record_matches_finish(
    record: &OwnerBusinessFinalization,
    request: &PrivateToolOwnerFinishRequest,
) -> bool {
    record.delivery.resource_ref == request.resource_ref
        && record.delivery.store_relative_path == request.store_relative_path
        && record.delivery.revision == request.revision
        && record.delivery.body_sha256 == request.body_sha256
        && record.delivery.delivery_pointer == request.delivery_pointer
}
fn finished_matches_request(finished: &Value, request: &PrivateToolOwnerFinishRequest) -> bool {
    finished.get("resource_ref").and_then(Value::as_str) == Some(&request.resource_ref)
        && finished.get("store_relative_path").and_then(Value::as_str)
            == Some(&request.store_relative_path)
        && finished.get("revision").and_then(Value::as_u64) == Some(request.revision)
        && finished.get("body_sha256").and_then(Value::as_str) == Some(&request.body_sha256)
        && finished.get("delivery_pointer").and_then(Value::as_str)
            == Some(&request.delivery_pointer)
}
fn finished_receipt(
    request: &PrivateToolOwnerFinishRequest,
    record: &OwnerBusinessFinalization,
) -> Result<Value, &'static str> {
    let unsigned = json!({"schema_version":"1.0","loan_id":request.loan_id,"resource_ref":request.resource_ref,
        "store_relative_path":request.store_relative_path,"revision":record.delivery.revision,
        "body_sha256":record.delivery.body_sha256,"head_pair_sha256":record.delivery.head_pair_sha256,
        "delivery_pointer":request.delivery_pointer,"consumption_receipt_ref":record.consumption_receipt.receipt_ref,
        "acknowledged_at_unix_ms":record.acknowledgement_response["acknowledged_at_unix_ms"],
        "business_finalization":record});
    let hash = pdi_relay_canonical_sha256(&unsigned).map_err(|_| INVALID)?;
    let mut finished = unsigned;
    finished["receipt_ref"] = json!(format!("private-owner-finished:{hash}"));
    finished["receipt_sha256"] = json!(hash);
    finished["fully_released"] = json!(false);
    Ok(finished)
}
fn validate_delivery(
    receipt: &OwnerConsumptionReceipt,
    delivery: &PersistentDeliveryBinding,
    ack_request: &Value,
    ack_response: &Value,
) -> Result<(), &'static str> {
    validate_consumption_receipt(receipt)?;
    validate_ack_pair(receipt, ack_request, ack_response)?;
    if delivery.schema_version != "1.0"
        || delivery.consumption_receipt_ref != receipt.receipt_ref
        || delivery.consumption_receipt_sha256 != receipt.receipt_sha256
        || ack_request
            .get("caller_idempotency_key")
            .and_then(Value::as_str)
            != Some(&delivery.ack_key)
        || delivery.report_ref != receipt.binding.report_ref
        || delivery.disposition != receipt.binding.disposition
        || ack_response
            .get("acknowledged_at_unix_ms")
            .and_then(Value::as_u64)
            != Some(delivery.acknowledged_at_unix_ms)
    {
        return Err(SCOPE_MISMATCH);
    }
    Ok(())
}

#[cfg(test)]
#[path = "owner_finalization_tests.rs"]
mod tests;
