use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    BrowserServiceCommandPayload, BrowserServiceCommandResult, BrowserServiceDisposition,
    BrowserServiceLeaseRef, BrowserServiceOperationCorrelationRef, BrowserServiceOperationSnapshot,
    BrowserServiceOperationState, BrowserServiceReceiptRef, CommandEnvelope,
    CommandResponseEnvelope, IdempotencyResultOrigin, validate_browser_service_command,
};

use super::PersonRuntime;
use super::mapping::{
    EmptyHostResult, HostResult, empty_result, in_progress_response, navigation_disposition,
    policy_disposition, previous_attempt_outcome_unknown_response, response, session_disposition,
};
use crate::browser_service::admission::BrowserServiceAdmittedCaller;
use crate::browser_service::navigation;
use crate::browser_service::operation_store::{
    BrowserOperationBegin, BrowserOperationHandle, BrowserOperationIdentity,
    BrowserOperationJournalEntry, BrowserOperationState, BrowserOperationStoreError,
};
use crate::browser_service::sessions::PageCommand;
use crate::browser_service::settings::{BrowserSiteOperation, BrowserSitePolicySnapshot};
use crate::ipc;

const MAX_TRACKED_OPERATIONS: usize = 256;
const MAX_STATUS_OPERATIONS: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct OperationKey {
    authority_namespace: String,
    subject_ref: String,
    caller_generation: u64,
    correlation_ref: String,
}

#[derive(Clone)]
struct ActiveOperation {
    lease: Option<BrowserServiceLeaseRef>,
    cancelled: Arc<AtomicBool>,
}

#[derive(Clone)]
struct RecentOperation {
    lease: Option<BrowserServiceLeaseRef>,
    snapshot: BrowserServiceOperationSnapshot,
    sequence: u64,
}

#[derive(Default)]
struct RegistryState {
    invalidated: bool,
    sequence: u64,
    active: BTreeMap<OperationKey, ActiveOperation>,
    recent: BTreeMap<OperationKey, RecentOperation>,
}

#[derive(Default)]
pub(super) struct OperationRegistry {
    state: Mutex<RegistryState>,
}

impl OperationRegistry {
    fn begin(
        &self,
        caller: &BrowserServiceAdmittedCaller,
        lease: Option<&BrowserServiceLeaseRef>,
    ) -> Result<(OperationKey, Arc<AtomicBool>), &'static str> {
        let key = operation_key(caller);
        let mut state = self
            .state
            .lock()
            .map_err(|_| "browser_service.operation_state_unavailable")?;
        if state.invalidated {
            return Err("browser_service.host_invalidated");
        }
        if state.active.contains_key(&key) {
            return Err("browser_service.operation_in_progress");
        }
        if state.active.len() >= MAX_TRACKED_OPERATIONS {
            return Err("browser_service.operation_capacity_reached");
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        state.active.insert(
            key.clone(),
            ActiveOperation {
                lease: lease.cloned(),
                cancelled: Arc::clone(&cancelled),
            },
        );
        Ok((key, cancelled))
    }

    fn abandon(&self, key: &OperationKey) {
        if let Ok(mut state) = self.state.lock() {
            state.active.remove(key);
        }
    }

    fn finish(
        &self,
        key: &OperationKey,
        disposition: BrowserServiceDisposition,
        receipt_ref: BrowserServiceReceiptRef,
    ) -> Result<(), &'static str> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "browser_service.operation_state_unavailable")?;
        let active = state
            .active
            .remove(key)
            .ok_or("browser_service.operation_state_unavailable")?;
        if state.invalidated {
            return Ok(());
        }
        state.sequence = state.sequence.saturating_add(1);
        let sequence = state.sequence;
        let operation = BrowserServiceOperationCorrelationRef::new(key.correlation_ref.clone())
            .map_err(|_| "browser_service.operation_state_unavailable")?;
        state.recent.insert(
            key.clone(),
            RecentOperation {
                lease: active.lease,
                snapshot: BrowserServiceOperationSnapshot {
                    operation,
                    state: BrowserServiceOperationState::Settled,
                    disposition: Some(disposition),
                    receipt_ref: Some(receipt_ref),
                },
                sequence,
            },
        );
        while state.recent.len() > MAX_TRACKED_OPERATIONS {
            let Some(oldest) = state
                .recent
                .iter()
                .min_by_key(|(_, operation)| operation.sequence)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            state.recent.remove(&oldest);
        }
        Ok(())
    }

    pub(super) fn invalidate(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.invalidated = true;
            for operation in state.active.values() {
                operation.cancelled.store(true, Ordering::Release);
            }
            state.recent.clear();
        }
    }

    pub(super) fn ensure_valid(&self) -> Result<(), &'static str> {
        let state = self
            .state
            .lock()
            .map_err(|_| "browser_service.operation_state_unavailable")?;
        if state.invalidated {
            Err("browser_service.host_invalidated")
        } else {
            Ok(())
        }
    }

    pub(super) fn cancel(
        &self,
        caller: &BrowserServiceAdmittedCaller,
        target: &BrowserServiceOperationCorrelationRef,
    ) -> Result<Option<BrowserServiceOperationSnapshot>, &'static str> {
        let key = target_key(caller, target);
        let state = self
            .state
            .lock()
            .map_err(|_| "browser_service.operation_state_unavailable")?;
        if state.invalidated {
            return Err("browser_service.host_invalidated");
        }
        if let Some(active) = state.active.get(&key) {
            active.cancelled.store(true, Ordering::Release);
            return Ok(Some(running_snapshot(target.clone())));
        }
        Ok(state.recent.get(&key).map(|value| value.snapshot.clone()))
    }

    pub(super) fn lookup(
        &self,
        caller: &BrowserServiceAdmittedCaller,
        target: &BrowserServiceOperationCorrelationRef,
    ) -> Result<Option<BrowserServiceOperationSnapshot>, &'static str> {
        let key = target_key(caller, target);
        let state = self
            .state
            .lock()
            .map_err(|_| "browser_service.operation_state_unavailable")?;
        if state.invalidated {
            return Err("browser_service.host_invalidated");
        }
        if state.active.contains_key(&key) {
            return Ok(Some(running_snapshot(target.clone())));
        }
        Ok(state.recent.get(&key).map(|value| value.snapshot.clone()))
    }

    pub(super) fn for_lease(
        &self,
        caller: &BrowserServiceAdmittedCaller,
        lease: &BrowserServiceLeaseRef,
    ) -> Result<Vec<BrowserServiceOperationSnapshot>, &'static str> {
        let owner = operation_key(caller);
        let state = self
            .state
            .lock()
            .map_err(|_| "browser_service.operation_state_unavailable")?;
        if state.invalidated {
            return Err("browser_service.host_invalidated");
        }
        let mut snapshots = Vec::new();
        for (key, operation) in &state.active {
            if same_owner(key, &owner) && operation.lease.as_ref() == Some(lease) {
                snapshots.push(running_snapshot(
                    BrowserServiceOperationCorrelationRef::new(key.correlation_ref.clone())
                        .map_err(|_| "browser_service.operation_state_unavailable")?,
                ));
            }
        }
        for (key, operation) in &state.recent {
            if same_owner(key, &owner) && operation.lease.as_ref() == Some(lease) {
                snapshots.push(operation.snapshot.clone());
            }
        }
        snapshots.truncate(MAX_STATUS_OPERATIONS);
        Ok(snapshots)
    }
}

struct OperationGuard<'a> {
    registry: &'a OperationRegistry,
    key: OperationKey,
    finished: bool,
}

impl OperationGuard<'_> {
    fn finish(
        mut self,
        disposition: BrowserServiceDisposition,
        receipt_ref: BrowserServiceReceiptRef,
    ) -> Result<(), &'static str> {
        self.registry.finish(&self.key, disposition, receipt_ref)?;
        self.finished = true;
        Ok(())
    }
}

impl Drop for OperationGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.registry.abandon(&self.key);
        }
    }
}

pub(super) async fn run_idempotent<Request, Payload, Execute, Execution>(
    runtime: Arc<PersonRuntime>,
    caller: BrowserServiceAdmittedCaller,
    request: &CommandEnvelope<Request>,
    lease: Option<BrowserServiceLeaseRef>,
    execute: Execute,
) -> Result<CommandResponseEnvelope<Payload>, &'static str>
where
    Request: BrowserServiceCommandPayload + Serialize,
    Payload: BrowserServiceCommandResult<Request>
        + EmptyHostResult
        + HostResult
        + Clone
        + Serialize
        + DeserializeOwned,
    Execute: FnOnce(
        Arc<PersonRuntime>,
        BrowserServiceAdmittedCaller,
        BrowserServiceReceiptRef,
        Arc<AtomicBool>,
    ) -> Execution,
    Execution: Future<Output = Payload>,
{
    validate_browser_service_command(request).map_err(|_| "browser_service.command_invalid")?;
    let canonical_request =
        serde_json::to_vec(&request.payload).map_err(|_| "browser_service.command_invalid")?;
    let request_digest = format!("{:x}", Sha256::digest(&canonical_request));
    let idempotency = request
        .idempotency
        .as_ref()
        .ok_or("browser_service.idempotency_required")?;
    if idempotency.request_fingerprint != request_digest {
        return Err("browser_service.idempotency_fingerprint_mismatch");
    }
    let caller_claim = caller.claim();
    let identity = BrowserOperationIdentity {
        authority_namespace: caller_claim.authority_namespace.clone(),
        subject_ref: caller_claim.subject_ref.clone(),
        caller_generation: caller_claim.generation.get(),
        operation_correlation_ref: caller_claim.correlation_ref.as_str().to_owned(),
        operation_name: request.command.clone(),
        idempotency_key: idempotency.key.clone(),
    };
    let now = ipc::unix_time_ms().map_err(|_| "browser_service.clock_unavailable")?;
    match runtime
        .operations
        .begin(identity, &canonical_request, &request_digest, now)
    {
        Ok(BrowserOperationBegin::Replay(replayed)) => {
            let receipt = BrowserServiceReceiptRef::new(replayed.receipt_ref.clone())
                .map_err(|_| "browser_service.operation_record_invalid")?;
            let data = match replayed.response {
                Some(bytes) => serde_json::from_slice::<Payload>(&bytes)
                    .map_err(|_| "browser_service.operation_record_invalid")?,
                None if replayed.disposition == BrowserServiceDisposition::OutcomeUnknown => {
                    return previous_attempt_outcome_unknown_response(request);
                }
                None => return Err("browser_service.operation_record_invalid"),
            };
            if data.context().disposition != replayed.disposition
                || data.context().receipt_ref.as_ref() != Some(&receipt)
            {
                return Err("browser_service.operation_record_invalid");
            }
            response(request, data, Some(IdempotencyResultOrigin::Reused))
        }
        Ok(BrowserOperationBegin::InProgress) => in_progress_response(request),
        Err(BrowserOperationStoreError::RequestMismatch) => {
            Err("browser_service.idempotency_request_mismatch")
        }
        Err(BrowserOperationStoreError::CapacityReached) => {
            Err("browser_service.operation_store_capacity_reached")
        }
        Err(_) => Err("browser_service.operation_store_unavailable"),
        Ok(BrowserOperationBegin::Started(handle)) => {
            let (key, cancelled) = match runtime.activity.begin(&caller, lease.as_ref()) {
                Ok(active) => active,
                Err(_) => {
                    let receipt = super::mapping::new_receipt_ref()?;
                    let data: Payload =
                        empty_result(BrowserServiceDisposition::Failed, receipt.clone());
                    let encoded = serde_json::to_vec(&data)
                        .map_err(|_| "browser_service.response_invalid")?;
                    let completed_at =
                        ipc::unix_time_ms().map_err(|_| "browser_service.clock_unavailable")?;
                    runtime
                        .operations
                        .settle(
                            &handle,
                            BrowserServiceDisposition::Failed,
                            receipt.as_str(),
                            Some(&encoded),
                            completed_at,
                        )
                        .map_err(|_| "browser_service.operation_store_unavailable")?;
                    return response(request, data, Some(IdempotencyResultOrigin::Executed));
                }
            };
            let guard = OperationGuard {
                registry: &runtime.activity,
                key,
                finished: false,
            };
            let receipt = super::mapping::new_receipt_ref()?;
            let data = match caller.check_operation(&cancelled) {
                Ok(()) => execute(Arc::clone(&runtime), caller, receipt.clone(), cancelled).await,
                Err(disposition) => empty_result(disposition, receipt.clone()),
            };
            if data.context().receipt_ref.as_ref() != Some(&receipt) {
                return Err(mark_outcome_unknown(
                    runtime.as_ref(),
                    &handle,
                    guard,
                    receipt,
                    now,
                ));
            }
            let encoded = match serde_json::to_vec(&data) {
                Ok(encoded) => encoded,
                Err(_) => {
                    return Err(mark_outcome_unknown(
                        runtime.as_ref(),
                        &handle,
                        guard,
                        receipt,
                        now,
                    ));
                }
            };
            let prepared_response = match response(
                request,
                data.clone(),
                Some(IdempotencyResultOrigin::Executed),
            ) {
                Ok(response) => response,
                Err(_) => {
                    return Err(mark_outcome_unknown(
                        runtime.as_ref(),
                        &handle,
                        guard,
                        receipt,
                        now,
                    ));
                }
            };
            let completed_at = ipc::unix_time_ms().unwrap_or(now);
            if runtime
                .operations
                .settle(
                    &handle,
                    data.context().disposition,
                    receipt.as_str(),
                    Some(&encoded),
                    completed_at,
                )
                .is_err()
            {
                return Err(mark_outcome_unknown(
                    runtime.as_ref(),
                    &handle,
                    guard,
                    receipt,
                    completed_at,
                ));
            }
            guard.finish(data.context().disposition, receipt)
                .map_err(|_| "browser_service.outcome_unknown")?;
            Ok(prepared_response)
        }
    }
}

fn mark_outcome_unknown(
    runtime: &PersonRuntime,
    handle: &BrowserOperationHandle,
    guard: OperationGuard<'_>,
    receipt: BrowserServiceReceiptRef,
    fallback_completed_at_unix_ms: u64,
) -> &'static str {
    let completed_at = ipc::unix_time_ms().unwrap_or(fallback_completed_at_unix_ms);
    let _ = runtime.operations.settle(
        handle,
        BrowserServiceDisposition::OutcomeUnknown,
        receipt.as_str(),
        None,
        completed_at,
    );
    let _ = guard.finish(BrowserServiceDisposition::OutcomeUnknown, receipt);
    "browser_service.outcome_unknown"
}

pub(super) async fn run_read<Request, Payload, Execute, Execution>(
    runtime: Arc<PersonRuntime>,
    caller: BrowserServiceAdmittedCaller,
    request: &CommandEnvelope<Request>,
    lease: Option<BrowserServiceLeaseRef>,
    execute: Execute,
) -> Result<CommandResponseEnvelope<Payload>, &'static str>
where
    Request: BrowserServiceCommandPayload,
    Payload: BrowserServiceCommandResult<Request> + EmptyHostResult,
    Execute: FnOnce(
        Arc<PersonRuntime>,
        BrowserServiceAdmittedCaller,
        BrowserServiceReceiptRef,
        Arc<AtomicBool>,
    ) -> Execution,
    Execution: Future<Output = Payload>,
{
    validate_browser_service_command(request).map_err(|_| "browser_service.command_invalid")?;
    let (key, cancelled) = runtime.activity.begin(&caller, lease.as_ref())?;
    let guard = OperationGuard {
        registry: &runtime.activity,
        key,
        finished: false,
    };
    let receipt = super::mapping::new_receipt_ref()?;
    let data = match caller.check_operation(&cancelled) {
        Ok(()) => execute(Arc::clone(&runtime), caller, receipt.clone(), cancelled).await,
        Err(disposition) => empty_result(disposition, receipt.clone()),
    };
    if data.context().receipt_ref.as_ref() != Some(&receipt) {
        return Err("browser_service.response_invalid");
    }
    let prepared_response = response(request, data, None)?;
    let disposition = match &prepared_response.outcome {
        yichen_contracts::CommandOutcome::Succeeded { data } => data.context().disposition,
        yichen_contracts::CommandOutcome::Failed { .. } => BrowserServiceDisposition::Failed,
    };
    guard.finish(disposition, receipt)?;
    Ok(prepared_response)
}

pub(super) fn access_failure<Request, Payload>(
    request: &CommandEnvelope<Request>,
    failure: super::HostAccessFailure,
) -> Result<CommandResponseEnvelope<Payload>, &'static str>
where
    Request: BrowserServiceCommandPayload + Serialize,
    Payload: BrowserServiceCommandResult<Request> + EmptyHostResult,
{
    validate_browser_service_command(request).map_err(|_| "browser_service.command_invalid")?;
    if let Some(idempotency) = &request.idempotency {
        let canonical =
            serde_json::to_vec(&request.payload).map_err(|_| "browser_service.command_invalid")?;
        if format!("{:x}", Sha256::digest(canonical)) != idempotency.request_fingerprint {
            return Err("browser_service.idempotency_fingerprint_mismatch");
        }
    }
    let data: Payload = empty_result(
        super::mapping::access_disposition(failure),
        super::mapping::new_receipt_ref()?,
    );
    response(
        request,
        data,
        request
            .idempotency
            .as_ref()
            .map(|_| IdempotencyResultOrigin::Executed),
    )
}

pub(super) fn journal_snapshot(
    runtime: &PersonRuntime,
    caller: &BrowserServiceAdmittedCaller,
    target: &BrowserServiceOperationCorrelationRef,
) -> Result<Option<BrowserServiceOperationSnapshot>, &'static str> {
    if let Some(snapshot) = runtime.activity.lookup(caller, target)? {
        return Ok(Some(snapshot));
    }
    let caller = caller.claim();
    runtime
        .operations
        .find_by_caller_correlation(
            &caller.authority_namespace,
            &caller.subject_ref,
            caller.generation.get(),
            target.as_str(),
        )
        .map_err(|_| "browser_service.operation_store_unavailable")?
        .map(journal_entry_snapshot)
        .transpose()
}

fn journal_entry_snapshot(
    entry: BrowserOperationJournalEntry,
) -> Result<BrowserServiceOperationSnapshot, &'static str> {
    let operation =
        BrowserServiceOperationCorrelationRef::new(entry.identity.operation_correlation_ref)
            .map_err(|_| "browser_service.operation_record_invalid")?;
    match (entry.state, entry.disposition, entry.receipt_ref) {
        (BrowserOperationState::Running, None, None) => Ok(running_snapshot(operation)),
        (_, Some(disposition), Some(receipt_ref)) => Ok(BrowserServiceOperationSnapshot {
            operation,
            state: BrowserServiceOperationState::Settled,
            disposition: Some(disposition),
            receipt_ref: Some(
                BrowserServiceReceiptRef::new(receipt_ref)
                    .map_err(|_| "browser_service.operation_record_invalid")?,
            ),
        }),
        _ => Err("browser_service.operation_record_invalid"),
    }
}

fn operation_key(caller: &BrowserServiceAdmittedCaller) -> OperationKey {
    let caller = caller.claim();
    OperationKey {
        authority_namespace: caller.authority_namespace.clone(),
        subject_ref: caller.subject_ref.clone(),
        caller_generation: caller.generation.get(),
        correlation_ref: caller.correlation_ref.as_str().to_owned(),
    }
}

fn target_key(
    caller: &BrowserServiceAdmittedCaller,
    target: &BrowserServiceOperationCorrelationRef,
) -> OperationKey {
    let mut key = operation_key(caller);
    key.correlation_ref = target.as_str().to_owned();
    key
}

fn same_owner(left: &OperationKey, right: &OperationKey) -> bool {
    left.authority_namespace == right.authority_namespace
        && left.subject_ref == right.subject_ref
        && left.caller_generation == right.caller_generation
}

fn running_snapshot(
    operation: BrowserServiceOperationCorrelationRef,
) -> BrowserServiceOperationSnapshot {
    BrowserServiceOperationSnapshot {
        operation,
        state: BrowserServiceOperationState::Running,
        disposition: None,
        receipt_ref: None,
    }
}

/// Rebind the actual page after taking its original command lock. Only close
/// may omit a site decision, so revoked sites remain cleanable by their owner.
#[allow(clippy::too_many_arguments, reason = "Validate the exact page, owner, operation and current policy together.")]
pub(super) fn recheck_locked_page(
    app: &tauri::AppHandle,
    runtime: &PersonRuntime,
    caller: &BrowserServiceAdmittedCaller,
    lease: &BrowserServiceLeaseRef,
    expected: &PageCommand,
    cancelled: &AtomicBool,
    site: Option<BrowserSiteOperation>,
) -> Result<(PageCommand, u64), BrowserServiceDisposition> {
    navigation::check_current_owner(app, &runtime.surfaces, caller, cancelled)
        .map_err(|error| navigation_disposition(&error))?;
    if site.is_some() && let Some(scope) = caller.conversation_scope() {
        scope.check_current_beichen(app).map_err(|_| BrowserServiceDisposition::Cancelled)?;
    }
    let now = ipc::unix_time_ms().map_err(|_| BrowserServiceDisposition::BackendUnavailable)?;
    let page = runtime.sessions.recheck_page_command(caller, lease, expected, now)
        .map_err(session_disposition)?;
    if let Some(operation) = site {
        let meta = page.last_meta.as_ref().ok_or(BrowserServiceDisposition::BackendUnavailable)?;
        current_site_policy(runtime, &meta.url, operation)?;
    }
    caller.check_operation(cancelled)?;
    Ok((page, now))
}

pub(super) fn current_site_policy(
    runtime: &PersonRuntime, url: &str, operation: BrowserSiteOperation,
) -> Result<BrowserSitePolicySnapshot, BrowserServiceDisposition> {
    let policies = runtime.policies.snapshot().map_err(|_| BrowserServiceDisposition::BackendUnavailable)?;
    if let Some(disposition) = policy_disposition(policies.decision_for_url(url, operation)) {
        return Err(disposition);
    }
    Ok(policies)
}

pub(super) fn require_document_generation(
    expected: &PageCommand, current: &PageCommand,
) -> Result<(), BrowserServiceDisposition> {
    if expected.document_generation != current.document_generation {
        return Err(BrowserServiceDisposition::StaleGeneration);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser_service::admission::{
        BrowserServiceAdmissionIssuer, BrowserServiceAuthenticatedCaller,
        BrowserServiceCommandSlice,
    };
    use yichen_contracts::{
        BrowserServiceCallerAuthorityRef, BrowserServiceGeneration,
        BrowserServiceOperationCorrelationRef,
    };

    fn admitted_caller(
        subject: &str,
        correlation: &str,
        generation: u64,
    ) -> BrowserServiceAdmittedCaller {
        let issuer = BrowserServiceAdmissionIssuer::default();
        let authorization = issuer.issue(
            BrowserServiceAuthenticatedCaller::from_test_parts(
                "caller.service",
                subject,
                correlation,
                generation,
            )
            .expect("authenticated caller"),
            BrowserServiceCommandSlice::Cancel,
        );
        let claim = BrowserServiceCallerAuthorityRef {
            authority_namespace: "caller.service".to_owned(),
            subject_ref: subject.to_owned(),
            correlation_ref: BrowserServiceOperationCorrelationRef::new(correlation)
                .expect("correlation"),
            generation: BrowserServiceGeneration::new(generation).expect("generation"),
        };
        issuer
            .admit(&authorization, &claim, BrowserServiceCommandSlice::Cancel)
            .expect("admitted caller")
    }

    #[test]
    fn cancellation_is_owner_scoped_and_guard_drop_releases_the_registry_entry() {
        let registry = OperationRegistry::default();
        let owner = admitted_caller("subject-a", "operation-a", 3);
        let other = admitted_caller("subject-b", "operation-b", 3);
        let target =
            BrowserServiceOperationCorrelationRef::new("operation-a").expect("operation target");
        let (key, cancelled) = registry.begin(&owner, None).expect("begin operation");
        let guard = OperationGuard {
            registry: &registry,
            key,
            finished: false,
        };

        assert!(
            registry
                .cancel(&other, &target)
                .expect("foreign cancel")
                .is_none()
        );
        assert!(!cancelled.load(Ordering::Acquire));
        assert!(
            registry
                .cancel(&owner, &target)
                .expect("owner cancel")
                .is_some()
        );
        assert!(cancelled.load(Ordering::Acquire));

        drop(guard);
        assert!(registry.lookup(&owner, &target).expect("lookup").is_none());
        let (retry_key, retry_cancelled) = registry.begin(&owner, None).expect("retry begin");
        assert!(!retry_cancelled.load(Ordering::Acquire));
        registry.abandon(&retry_key);
    }

    #[cfg(windows)]
    #[test]
    fn invocation_fence_settles_before_dispatch_and_never_replays_an_unknown_effect() {
        use crate::browser_service::admission::BrowserInvocationFence;
        use std::cell::Cell;
        use yichen_contracts::{
            BROWSER_SERVICE_ACQUIRE_OPERATION, BrowserServiceAcquireRequest, BrowserServiceAcquireResult,
            BrowserServiceRequestContext, CommandOutcome, IdempotencyContext, TraceContext,
        };

        let root = std::env::temp_dir().join(format!("yichen-browser-fence-{}", ipc::random_hex(12).unwrap()));
        std::fs::create_dir(&root).unwrap();
        let person_id = "a".repeat(64);
        let identity_directory = root.join(&person_id);
        std::fs::create_dir(&identity_directory).unwrap();
        let owner = crate::browser::BrowserContext {
            person_id,
            device_id: "test-device".to_owned(),
            identity_directory: identity_directory.canonicalize().unwrap(),
        };
        let runtime = Arc::new(PersonRuntime::open(owner).unwrap());
        let admitted = |call_id, live: Arc<AtomicBool>| {
            let caller = BrowserServiceAuthenticatedCaller::from_test_parts("caller.service", "subject-a", call_id, 1)
                .unwrap().with_invocation_fence(BrowserInvocationFence::new(u64::MAX, move || live.load(Ordering::Acquire)));
            let claim = caller.claim().clone();
            let issued = runtime.admission.issue(caller, BrowserServiceCommandSlice::Acquire);
            runtime.admission.admit(&issued, &claim, BrowserServiceCommandSlice::Acquire).unwrap()
        };
        for (call_id, live_at_admission, expected) in [
            ("operation-before", false, BrowserServiceDisposition::Cancelled),
            ("operation-after", true, BrowserServiceDisposition::OutcomeUnknown),
        ] {
            let live = Arc::new(AtomicBool::new(live_at_admission));
            let caller = admitted(call_id, Arc::clone(&live));
            let payload = BrowserServiceAcquireRequest {
                context: BrowserServiceRequestContext::current(caller.claim().clone()),
                intent: yichen_contracts::BrowserServiceAcquireIntent::StructuredReading,
            };
            let digest = format!("{:x}", Sha256::digest(serde_json::to_vec(&payload).unwrap()));
            let key = format!("{:x}", Sha256::digest(call_id.as_bytes()));
            let trace = TraceContext::root("a".repeat(32), "b".repeat(16)).unwrap();
            let command = CommandEnvelope::new(trace, call_id, BROWSER_SERVICE_ACQUIRE_OPERATION, payload).unwrap()
                .with_idempotency(IdempotencyContext::new(&key[..32], digest, BROWSER_SERVICE_ACQUIRE_OPERATION).unwrap()).unwrap();
            let dispatches = Cell::new(0);
            let dispatches_ref = &dispatches;
            let first = tauri::async_runtime::block_on(run_idempotent(
                Arc::clone(&runtime), caller, &command, None, |_, caller, receipt, flag| async move {
                    assert_eq!(caller.check_operation(&flag), Ok(()));
                    dispatches_ref.set(dispatches_ref.get() + 1);
                    live.store(false, Ordering::Release);
                    assert_eq!(caller.check_operation(&flag), Err(BrowserServiceDisposition::Cancelled));
                    empty_result::<BrowserServiceAcquireResult>(BrowserServiceDisposition::OutcomeUnknown, receipt)
                },
            )).unwrap();
            let replay = tauri::async_runtime::block_on(run_idempotent(
                Arc::clone(&runtime), admitted(call_id, Arc::new(AtomicBool::new(true))), &command, None,
                |_, _, _, _| async { panic!("journal must reconcile the original call without redispatch") },
            )).unwrap();
            let (CommandOutcome::Succeeded { data: original }, CommandOutcome::Succeeded { data: recovered }) =
                (first.outcome, replay.outcome) else { panic!("typed result with original receipt") };
            let recovered: BrowserServiceAcquireResult = recovered;
            assert_eq!(original.context, recovered.context);
            assert_eq!(original.context.disposition, expected);
            assert_eq!(original.context.outcome_known, expected != BrowserServiceDisposition::OutcomeUnknown);
            assert_eq!(dispatches.get(), usize::from(live_at_admission));
        }
        drop(runtime);
        std::fs::remove_dir_all(root).unwrap();
    }
}
