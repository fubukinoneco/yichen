//! Caller-side receipts for the original private-tool Attempt. This is not a
//! budget authority, tool scheduler, or cross-process recovery journal.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use yichen_contracts::pdi_relay_canonical_sha256;

use crate::private_tool_host::{
    NativeResultAuthority, PrivateToolBinding, PrivateToolCall, PrivateToolHost,
    PrivateToolResourceAccessKind,
};

const INVALID: &str = "llm.workbench.private_tool.invalid_measurement";
const CONFLICT: &str = "llm.workbench.private_tool.measurement_conflict";
const UNAVAILABLE: &str = "llm.workbench.private_tool.measurement_unavailable";
const ABSENT: &str = "llm.workbench.private_tool.measurement_absent";
const AUTHORITY: &str = "host:private-tools.native-json.v1";
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

const FRAMEWORK_DIMENSIONS: [&str; 16] = [
    "wall_time_ms",
    "active_time_ms",
    "tool_cost_units",
    "search_queries",
    "page_reads",
    "site_rate_units",
    "model_retries",
    "tool_retries",
    "protocol_corrections",
    "main_lease_ms",
    "child_lease_ms",
    "artifact_bytes",
    "model_projection_bytes",
    "ui_projection_bytes",
    "step_working_set_bytes",
    "database_write_bytes",
];

/// No Deserialize: a component cannot claim that its arbitrary handler was
/// reviewed. The native composition owner must pin the exact reviewed binding.
#[derive(Clone, Debug, Serialize, PartialEq, Eq, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum PrivateToolMeasurementBoundary {
    #[default]
    UnobservedExtensions,
    ReviewedLocalUserDataV1 {
        binding: PrivateToolBinding,
        review_ref: String,
    },
    ReviewedLocalReadonlyInputV1 {
        binding: PrivateToolBinding,
        review_ref: String,
    },
    ReviewedNativeTaskDraftV1 {
        binding: PrivateToolBinding,
        review_ref: String,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrivateToolDomainError {
    pub(crate) code: String,
    pub(crate) message: String,
    pub(crate) retryable: bool,
    pub(crate) details: BTreeMap<String, Value>,
    pub(crate) cause_ref: Option<String>,
}

/// Only domain facts. Execution, effect, clocks, authority and measurements are
/// deliberately absent; accepting those from domain JSON would forge evidence.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrivateToolDomainOutcome {
    pub(crate) status: String,
    pub(crate) disposition: String,
    pub(crate) retryable: bool,
    pub(crate) retry_after_unix_ms: Option<u64>,
    pub(crate) result: Value,
    pub(crate) error: Option<PrivateToolDomainError>,
}

impl PrivateToolDomainOutcome {
    fn validate(&self) -> Result<(), &'static str> {
        if !matches!(
            self.status.as_str(),
            "succeeded" | "failed" | "cancelled" | "outcome_unknown"
        ) || !bounded(&self.disposition, 192)
            || self
                .retry_after_unix_ms
                .is_some_and(|value| value > MAX_SAFE_INTEGER)
            || (self.status == "succeeded"
                && !matches!(
                    self.disposition.as_str(),
                    "applied" | "replayed" | "validation_failed" | "revision_conflict"
                ))
            || self
                .result
                .as_object()
                .is_some_and(|result| result.contains_key("workbench_canonical_artifacts"))
        {
            return Err(INVALID);
        }
        if let Some(error) = &self.error
            && (!reference(&error.code)
                || !bounded(&error.message, 8192)
                || error
                    .cause_ref
                    .as_ref()
                    .is_some_and(|value| !reference(value)))
        {
            return Err(INVALID);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub(crate) struct PrivateToolMeasurementReceipt {
    schema_version: &'static str,
    call: Value,
    domain: PrivateToolDomainOutcome,
    host: Value,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PrivateToolIoKind {
    Read,
    List,
    AtomicReplace,
}

/// These are observations from native I/O, not renderer-supplied measurements.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum PrivateToolIoOutcome {
    Read { bytes: u64 },
    Listed { encoded_bytes: u64 },
    Committed { bytes: u64 },
    NoEffect,
    OutcomeUnknown,
}

#[derive(Clone)]
pub(crate) struct PrivateToolIoToken {
    inner: Arc<Mutex<MeasurementState>>,
    key: AttemptKey,
    call: Value,
    sequence: u64,
}

#[derive(Clone, Debug, Serialize)]
struct IoRecord {
    sequence: u64,
    kind: PrivateToolIoKind,
    resource_ref: String,
    relative_path: String,
    input_bytes: u64,
    outcome: Option<PrivateToolIoOutcome>,
}

type AttemptKey = (String, String, String);

struct Attempt {
    call: Value,
    boundary: PrivateToolMeasurementBoundary,
    started: Instant,
    started_at_unix_ms: u64,
    operations: BTreeMap<u64, IoRecord>,
    next_sequence: u64,
    terminal: Option<(u64, u64)>,
    domain: Option<PrivateToolDomainOutcome>,
    receipt: Option<PrivateToolMeasurementReceipt>,
    draft_io: Option<RecordedTaskDraftIo>,
}

pub(crate) struct RecordedTaskDraftIo {
    pub(crate) written_bytes: u64,
    pub(crate) committed: bool,
    pub(crate) input_media_bytes: u64,
}

pub(crate) fn start_task_draft_measurement() -> Result<(Instant, u64), &'static str> {
    Ok((Instant::now(), unix_ms()?))
}

/// The broker alone uses this for an admitted native draft Attempt. Its own
/// pending record retains the invariant; no renderer measurement claim exists.
pub(crate) fn task_draft_host_result(
    call: &PrivateToolCall,
    binding: &PrivateToolBinding,
    start: (Instant, u64),
    domain: PrivateToolDomainOutcome,
    draft_io: Option<RecordedTaskDraftIo>,
) -> Result<Value, &'static str> {
    domain.validate()?;
    let call = serde_json::to_value(call).map_err(|_| INVALID)?;
    let boundary = PrivateToolMeasurementBoundary::ReviewedNativeTaskDraftV1 {
        binding: binding.clone(),
        review_ref: "private-tools.native-task-draft.bounded-local.v1".to_owned(),
    };
    validate_boundary(&boundary, &call)?;
    let mut attempt = Attempt {
        call, boundary, started: start.0, started_at_unix_ms: start.1,
        operations: BTreeMap::new(), next_sequence: 1, terminal: None,
        domain: None, receipt: None, draft_io,
    };
    let receipt = make_receipt(&mut attempt, domain)?;
    let mut host = receipt.host;
    host["result"] = receipt.domain.result;
    host["disposition"] = json!(receipt.domain.disposition);
    host["retryable"] = json!(receipt.domain.retryable);
    host["retry_after_unix_ms"] = json!(receipt.domain.retry_after_unix_ms);
    host["error"] = json!(receipt.domain.error);
    Ok(host)
}

#[derive(Default)]
struct MeasurementState {
    attempts: HashMap<AttemptKey, Attempt>,
}

#[derive(Clone, Default)]
pub(crate) struct PrivateToolMeasurements {
    inner: Arc<Mutex<MeasurementState>>,
}

impl PrivateToolMeasurements {
    /// The native broker verifies the complete call and active original
    /// Attempt. A repeated measurement claim never authorizes another execute.
    pub(crate) fn begin(
        &self,
        broker: &PrivateToolHost,
        authority: &NativeResultAuthority,
        call: &Value,
        boundary: PrivateToolMeasurementBoundary,
    ) -> Result<Value, &'static str> {
        broker.claim_call(authority, call)?;
        {
            let state = self.inner.lock().map_err(|_| UNAVAILABLE)?;
            if let Some(attempt) = state.attempts.get(&call_key(call)?) {
                assert_call(attempt, call)?;
                return begin_existing(attempt);
            }
        }
        let access_kind = if matches!(
            boundary,
            PrivateToolMeasurementBoundary::ReviewedLocalReadonlyInputV1 { .. }
        ) {
            PrivateToolResourceAccessKind::ReadonlyExecute
        } else {
            PrivateToolResourceAccessKind::Write
        };
        let proof = broker.authorize_resource_access(authority, call, access_kind)?;
        broker.with_resource_access(&proof, || self.begin_verified(call, boundary))
    }

    fn begin_verified(
        &self,
        call: &Value,
        boundary: PrivateToolMeasurementBoundary,
    ) -> Result<Value, &'static str> {
        validate_boundary(&boundary, call)?;
        let key = call_key(call)?;
        let mut state = self.inner.lock().map_err(|_| UNAVAILABLE)?;
        if let Some(attempt) = state.attempts.get(&key) {
            assert_call(attempt, call)?;
            if attempt.boundary != boundary {
                return Err(CONFLICT);
            }
            return begin_existing(attempt);
        }
        state.attempts.insert(
            key,
            Attempt {
                call: call.clone(),
                boundary,
                started: Instant::now(),
                started_at_unix_ms: unix_ms()?,
                operations: BTreeMap::new(),
                next_sequence: 1,
                terminal: None,
                domain: None,
                receipt: None,
                draft_io: None,
            },
        );
        Ok(json!({"state": "started"}))
    }

    /// The runtime must obtain native resource authority before this method,
    /// record before any possible I/O, and finish before returning its IPC ACK.
    pub(crate) fn begin_io(
        &self,
        call: &Value,
        kind: PrivateToolIoKind,
        resource_ref: &str,
        relative_path: &str,
        input_bytes: u64,
    ) -> Result<PrivateToolIoToken, &'static str> {
        if !reference(resource_ref)
            || relative_path.is_empty()
            || input_bytes > MAX_SAFE_INTEGER
            || (kind != PrivateToolIoKind::AtomicReplace && input_bytes != 0)
        {
            return Err(INVALID);
        }
        let key = call_key(call)?;
        let mut state = self.inner.lock().map_err(|_| UNAVAILABLE)?;
        let attempt = state.attempts.get_mut(&key).ok_or(ABSENT)?;
        assert_call(attempt, call)?;
        if attempt.terminal.is_some() {
            return Err(CONFLICT);
        }
        if matches!(
            attempt.boundary,
            PrivateToolMeasurementBoundary::ReviewedLocalReadonlyInputV1 { .. }
        ) && (kind == PrivateToolIoKind::AtomicReplace || attempt.domain.is_some())
        {
            return Err(CONFLICT);
        }
        let sequence = attempt.next_sequence;
        attempt.next_sequence = sequence.checked_add(1).ok_or(UNAVAILABLE)?;
        attempt.operations.insert(
            sequence,
            IoRecord {
                sequence,
                kind,
                resource_ref: resource_ref.to_owned(),
                relative_path: relative_path.to_owned(),
                input_bytes,
                outcome: None,
            },
        );
        Ok(PrivateToolIoToken {
            inner: Arc::clone(&self.inner),
            key,
            call: call.clone(),
            sequence,
        })
    }

    pub(crate) fn finish_io(
        &self,
        token: PrivateToolIoToken,
        outcome: PrivateToolIoOutcome,
    ) -> Result<(), &'static str> {
        if !Arc::ptr_eq(&self.inner, &token.inner) {
            return Err(CONFLICT);
        }
        let mut state = self.inner.lock().map_err(|_| UNAVAILABLE)?;
        let attempt = state.attempts.get_mut(&token.key).ok_or(ABSENT)?;
        assert_call(attempt, &token.call)?;
        let operation = attempt.operations.get_mut(&token.sequence).ok_or(ABSENT)?;
        let valid = match (&outcome, operation.kind) {
            (PrivateToolIoOutcome::Read { bytes }, PrivateToolIoKind::Read) => {
                *bytes <= MAX_SAFE_INTEGER
            }
            (PrivateToolIoOutcome::Listed { encoded_bytes }, PrivateToolIoKind::List) => {
                *encoded_bytes <= MAX_SAFE_INTEGER
            }
            (PrivateToolIoOutcome::Committed { bytes }, PrivateToolIoKind::AtomicReplace) => {
                *bytes == operation.input_bytes
            }
            (PrivateToolIoOutcome::NoEffect | PrivateToolIoOutcome::OutcomeUnknown, _) => true,
            _ => false,
        };
        if !valid {
            return Err(INVALID);
        }
        if let Some(previous) = &operation.outcome {
            return if *previous == outcome {
                Ok(())
            } else {
                Err(CONFLICT)
            };
        }
        operation.outcome = Some(outcome);
        if let Some(domain) = attempt.domain.clone() {
            update_receipt(attempt, domain)?;
        }
        Ok(())
    }

    pub(crate) fn complete(
        &self,
        broker: &PrivateToolHost,
        authority: &NativeResultAuthority,
        call: &Value,
        domain: PrivateToolDomainOutcome,
    ) -> Result<PrivateToolMeasurementReceipt, &'static str> {
        broker.claim_call(authority, call)?;
        self.complete_verified(call, domain)
    }

    /// A completion snapshot is not proof that accepted native I/O returned.
    /// Unknown effect/measurement values are allowed once that real work left;
    /// this is not an additional budget or business-success predicate.
    pub(crate) fn completion_io_settled(&self, call: &Value) -> Result<bool, &'static str> {
        let state = self.inner.lock().map_err(|_| UNAVAILABLE)?;
        let Some(attempt) = state.attempts.get(&call_key(call)?) else {
            return Ok(false);
        };
        assert_call(attempt, call)?;
        Ok(attempt.domain.is_some()
            && attempt
                .operations
                .values()
                .all(|operation| operation.outcome.is_some()))
    }

    fn complete_verified(
        &self,
        call: &Value,
        domain: PrivateToolDomainOutcome,
    ) -> Result<PrivateToolMeasurementReceipt, &'static str> {
        domain.validate()?;
        let mut state = self.inner.lock().map_err(|_| UNAVAILABLE)?;
        let attempt = state.attempts.get_mut(&call_key(call)?).ok_or(ABSENT)?;
        assert_call(attempt, call)?;
        if attempt.terminal.is_some() {
            if attempt.domain.as_ref() != Some(&domain) {
                return Err(CONFLICT);
            }
            return attempt.receipt.clone().ok_or(UNAVAILABLE);
        }
        update_receipt(attempt, domain)
    }

    /// Reconciliation reads the original measurement journal only. It does not
    /// execute the domain handler, retry I/O, or infer an unacknowledged commit.
    pub(crate) fn reconcile(
        &self,
        broker: &PrivateToolHost,
        authority: &NativeResultAuthority,
        call: &Value,
    ) -> Result<Option<PrivateToolMeasurementReceipt>, &'static str> {
        broker.claim_call(authority, call)?;
        self.reconcile_verified(call)
    }

    fn reconcile_verified(
        &self,
        call: &Value,
    ) -> Result<Option<PrivateToolMeasurementReceipt>, &'static str> {
        let state = self.inner.lock().map_err(|_| UNAVAILABLE)?;
        let Some(attempt) = state.attempts.get(&call_key(call)?) else {
            return Ok(None);
        };
        assert_call(attempt, call)?;
        Ok(attempt.receipt.clone())
    }

    /// Only call after the original broker has positively retired this loan.
    /// Unknown liability itself is neither a release proof nor a release veto.
    pub(crate) fn forget_loan(&self, loan_id: &str) -> Result<(), &'static str> {
        self.inner
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .attempts
            .retain(|key, _| key.0 != loan_id);
        Ok(())
    }
}

fn update_receipt(
    attempt: &mut Attempt,
    domain: PrivateToolDomainOutcome,
) -> Result<PrivateToolMeasurementReceipt, &'static str> {
    let previous = attempt.receipt.clone();
    if previous
        .as_ref()
        .is_some_and(|receipt| receipt.host["outcome_known"] == true && receipt.domain != domain)
    {
        return Err(CONFLICT);
    }
    let next = make_receipt(attempt, domain)?;
    if let Some(previous) = previous {
        if previous.host["outcome_known"] == next.host["outcome_known"]
            && previous.domain != next.domain
        {
            return Err(CONFLICT);
        }
        if previous.host["outcome_known"] == next.host["outcome_known"]
            && previous.host["cumulative_usage"] == next.host["cumulative_usage"]
            && previous.domain == next.domain
        {
            return Ok(previous);
        }
    }
    attempt.domain = Some(next.domain.clone());
    attempt.receipt = Some(next.clone());
    Ok(next)
}

fn make_receipt(
    attempt: &mut Attempt,
    domain: PrivateToolDomainOutcome,
) -> Result<PrivateToolMeasurementReceipt, &'static str> {
    let reviewed = matches!(
        attempt.boundary,
        PrivateToolMeasurementBoundary::ReviewedLocalUserDataV1 { .. }
            | PrivateToolMeasurementBoundary::ReviewedLocalReadonlyInputV1 { .. }
            | PrivateToolMeasurementBoundary::ReviewedNativeTaskDraftV1 { .. }
    );
    let mut committed = 0u64;
    let mut commits = 0u64;
    let mut io_bytes = 0u64;
    let mut writes_unknown = false;
    let mut io_unknown = false;
    let mut pending = false;
    for operation in attempt.operations.values() {
        io_bytes = add(io_bytes, operation.input_bytes)?;
        match &operation.outcome {
            Some(PrivateToolIoOutcome::Read { bytes }) => io_bytes = add(io_bytes, *bytes)?,
            Some(PrivateToolIoOutcome::Listed { encoded_bytes }) => {
                io_bytes = add(io_bytes, *encoded_bytes)?
            }
            Some(PrivateToolIoOutcome::Committed { bytes }) => {
                committed = add(committed, *bytes)?;
                commits = add(commits, 1)?;
            }
            Some(PrivateToolIoOutcome::NoEffect) => {}
            Some(PrivateToolIoOutcome::OutcomeUnknown) | None => {
                io_unknown = true;
                writes_unknown |= operation.kind == PrivateToolIoKind::AtomicReplace;
                pending |= operation.outcome.is_none();
            }
        }
    }
    if matches!(attempt.boundary, PrivateToolMeasurementBoundary::ReviewedNativeTaskDraftV1 { .. }) {
        match &attempt.draft_io {
            Some(io) => {
                committed = add(committed, io.written_bytes)?;
                io_bytes = add(io_bytes, add(io.written_bytes, io.input_media_bytes)?)?;
                commits = add(commits, if io.committed { 1 } else { 0 })?;
            }
            None => {
                io_unknown = true;
                writes_unknown = true;
            }
        }
    }
    let correctable = matches!(
        domain.disposition.as_str(),
        "validation_failed" | "revision_conflict"
    );
    let business_unknown = !reviewed
        || domain.status == "outcome_unknown"
        || writes_unknown
        || pending
        || (correctable && commits > 0);
    // An unknown is a snapshot, not a claim that execution ended. In particular
    // it must retain a genuinely unresolved timing/effect dimension for B06.
    if !business_unknown && attempt.terminal.is_none() {
        attempt.terminal = Some((
            unix_ms()?,
            measured_ms(attempt.started.elapsed().as_millis())?,
        ));
    }
    let completed_at = attempt.terminal.map_or_else(unix_ms, |value| Ok(value.0))?;
    let elapsed = attempt.terminal.map(|value| value.1);
    let logical_bytes = add(
        add(
            encoded_len(&attempt.call["request"]["arguments"])?,
            io_bytes,
        )?,
        encoded_len(&domain.result)?,
    )?;
    let mut usage = serde_json::Map::new();
    for dimension in FRAMEWORK_DIMENSIONS {
        let observed = match dimension {
            "wall_time_ms" | "active_time_ms" => elapsed,
            "tool_cost_units" => {
                if reviewed {
                    Some(1)
                } else {
                    None
                }
            }
            "step_working_set_bytes" => {
                if reviewed && !io_unknown {
                    Some(logical_bytes)
                } else {
                    None
                }
            }
            "database_write_bytes" => {
                if reviewed && !writes_unknown {
                    Some(committed)
                } else {
                    None
                }
            }
            _ => {
                if reviewed {
                    Some(0)
                } else {
                    None
                }
            }
        };
        usage.insert(
            dimension.to_owned(),
            match observed {
                Some(value) => json!({"state": "known", "value": value}),
                None => json!({"state": "unknown", "value": null}),
            },
        );
    }
    let measurement_unknown = usage.values().any(|value| value["state"] == "unknown");
    let key = call_key(&attempt.call)?;
    let identity_digest = digest(&json!([key.0, key.1, key.2]))?;
    let receipt_ref = format!("private-tool-receipt:{identity_digest}");
    let mut source = json!({
        "schema_version": "1.0", "call": attempt.call, "domain": domain,
        "boundary": attempt.boundary, "started_at_unix_ms": attempt.started_at_unix_ms,
        "operations": attempt.operations.values().collect::<Vec<_>>(),
        "completed_at_unix_ms": completed_at, "elapsed_ms": elapsed,
    });
    if let Some(io) = &attempt.draft_io {
        source["draft_io"] = json!({"written_bytes": io.written_bytes,
            "committed": io.committed, "input_media_bytes": io.input_media_bytes});
    }
    let mut provenance = json!({
        "schema_version": "1.0", "authority_ref": AUTHORITY, "source_kind": "package_host_receipt",
        "source_receipt_ref": receipt_ref, "source_receipt_sha256": digest(&source)?,
        "attempt_ref": attempt.call["request"]["attempt_ref"], "generation": attempt.call["request"]["generation"],
        "method_ref": match &attempt.boundary {
            PrivateToolMeasurementBoundary::ReviewedLocalUserDataV1 { .. } => "private-tools.native-user-data.logical.v1",
            PrivateToolMeasurementBoundary::ReviewedLocalReadonlyInputV1 { .. } => "private-tools.native-readonly-input.logical.v1",
            PrivateToolMeasurementBoundary::ReviewedNativeTaskDraftV1 { .. } => "private-tools.native-task-draft.logical.v1",
            PrivateToolMeasurementBoundary::UnobservedExtensions => "private-tools.native-observed-io.partial.v1",
        },
        "measured_at_unix_ms": completed_at, "cumulative": true,
    });
    provenance["provenance_sha256"] = Value::String(digest(&provenance)?);
    let effect = if business_unknown {
        Value::Null
    } else {
        Value::Bool(commits > 0)
    };
    let host = json!({
        "attempt_ref": attempt.call["request"]["attempt_ref"],
        "result_ref": format!("private-tool-result:{identity_digest}"),
        "status": if business_unknown { "outcome_unknown" } else { &domain.status },
        "executed": if business_unknown { Value::Null } else { Value::Bool(true) },
        "effect": effect,
        "effect_ref": if !business_unknown && commits > 0 { Some(format!("private-tool-effect:{identity_digest}")) } else { None },
        "outcome_known": !business_unknown,
        "receipt_ref": receipt_ref,
        "responsibility_receipt_ref": if business_unknown { Some(&receipt_ref) } else { None },
        "measurement_responsibility_receipt_ref": if measurement_unknown { Some(&receipt_ref) } else { None },
        "cumulative_usage": usage, "measurement_provenance": [provenance],
        "completed_at_unix_ms": completed_at,
    });
    Ok(PrivateToolMeasurementReceipt {
        schema_version: "1.0",
        call: attempt.call.clone(),
        domain,
        host,
    })
}

fn begin_existing(attempt: &Attempt) -> Result<Value, &'static str> {
    Ok(match &attempt.receipt {
        Some(receipt) => json!({"state": "completed", "receipt": receipt}),
        None => json!({"state": "pending"}),
    })
}

fn call_key(call: &Value) -> Result<AttemptKey, &'static str> {
    let field = |value: &Value| {
        value
            .as_str()
            .filter(|value| bounded(value, 192))
            .map(str::to_owned)
            .ok_or(INVALID)
    };
    Ok((
        field(&call["loan_id"])?,
        field(&call["request"]["execution_id"])?,
        field(&call["request"]["attempt_ref"])?,
    ))
}

fn assert_call(attempt: &Attempt, call: &Value) -> Result<(), &'static str> {
    if attempt.call == *call {
        Ok(())
    } else {
        Err(CONFLICT)
    }
}

fn validate_boundary(
    boundary: &PrivateToolMeasurementBoundary,
    call: &Value,
) -> Result<(), &'static str> {
    if let PrivateToolMeasurementBoundary::ReviewedLocalUserDataV1 {
        binding,
        review_ref,
    }
    | PrivateToolMeasurementBoundary::ReviewedLocalReadonlyInputV1 {
        binding,
        review_ref,
    }
    | PrivateToolMeasurementBoundary::ReviewedNativeTaskDraftV1 {
        binding,
        review_ref,
    } = boundary
    {
        let request = &call["request"];
        if !reference(review_ref)
            || request["package_id"] != binding.package_id
            || request["package_version"] != binding.package_version
            || request["package_digest"] != binding.package_digest
            || request["handler_ref"] != binding.handler_ref
            || request["host_operation"] != binding.host_operation
            || call["declaration"]["bindings"]
                .as_array()
                .is_none_or(|bindings| {
                    serde_json::to_value(binding)
                        .map_or(true, |binding| !bindings.contains(&binding))
                })
        {
            return Err(CONFLICT);
        }
    }
    if call["request"]["operation"] != "execute"
        || call["request"]["arguments"].as_object().is_none()
        || call["request"]["generation"]
            .as_u64()
            .is_none_or(|value| value == 0 || value > MAX_SAFE_INTEGER)
    {
        return Err(INVALID);
    }
    Ok(())
}

fn bounded(value: &str, max: usize) -> bool {
    !value.is_empty() && value.chars().count() <= max
}
fn reference(value: &str) -> bool {
    bounded(value, 192)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:@/-".contains(&byte))
}
fn add(left: u64, right: u64) -> Result<u64, &'static str> {
    left.checked_add(right)
        .filter(|value| *value <= MAX_SAFE_INTEGER)
        .ok_or(UNAVAILABLE)
}
fn measured_ms(value: u128) -> Result<u64, &'static str> {
    u64::try_from(value)
        .ok()
        .filter(|value| *value <= MAX_SAFE_INTEGER)
        .ok_or(UNAVAILABLE)
}
fn unix_ms() -> Result<u64, &'static str> {
    measured_ms(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| UNAVAILABLE)?
            .as_millis(),
    )
}
fn encoded_len(value: &impl Serialize) -> Result<u64, &'static str> {
    u64::try_from(serde_json::to_vec(value).map_err(|_| INVALID)?.len()).map_err(|_| UNAVAILABLE)
}
fn digest(value: &impl Serialize) -> Result<String, &'static str> {
    pdi_relay_canonical_sha256(value).map_err(|_| INVALID)
}

#[cfg(test)]
#[path = "private_tool_measurements_tests.rs"]
mod tests;
