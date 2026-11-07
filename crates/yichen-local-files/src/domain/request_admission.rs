use super::{BoundEntry, LocalFileManager, TrustedFileActor, validate_operation};
use crate::{FileError, hex, storage::StoredIntent};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    LocalFileDirectoryBindingReceipt, LocalFileDirectoryBindingRequest,
    LocalFileDirectoryCatalogState, LocalFileEffectReceipt, LocalFileEffectState,
    LocalFileMutationRequest,
};

pub(super) type RequestAttempt<T> = Result<T, RequestAttemptFailure>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RequestPhase {
    Unclassified,
    Qualification,
    IndependentPermissionMaintenance,
    OwnPrepare,
    OrderedEffect,
}

#[derive(Debug)]
pub(super) struct RequestAttemptFailure {
    error: FileError,
    phase: RequestPhase,
    original_receipt: Option<LocalFileEffectReceipt>,
}

impl From<FileError> for RequestAttemptFailure {
    fn from(error: FileError) -> Self {
        Self::at(RequestPhase::Unclassified, error)
    }
}

impl RequestAttemptFailure {
    pub(super) fn at(phase: RequestPhase, error: FileError) -> Self {
        Self { error, phase, original_receipt: None }
    }

    pub(super) fn original(error: FileError, receipt: LocalFileEffectReceipt) -> Self {
        Self { error, phase: RequestPhase::Unclassified, original_receipt: Some(receipt) }
    }

    pub(super) fn error(self) -> FileError { self.error }

    fn before_own_prepare(&self) -> bool {
        self.phase == RequestPhase::Qualification && self.original_receipt.is_none()
            && matches!(self.error, FileError::InvalidRequest | FileError::Denied | FileError::NotFound
                | FileError::StaleReference | FileError::Conflict | FileError::Unavailable
                | FileError::LimitExceeded | FileError::SourceUnsupported | FileError::SourceUnavailable)
    }
}

pub(super) fn in_phase<T>(phase: RequestPhase, result: Result<T, FileError>) -> RequestAttempt<T> {
    result.map_err(|error| RequestAttemptFailure::at(phase, error))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RejectedRequestKind { Mutation, DirectoryBinding }

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RejectedRequest {
    version: u8,
    kind: RejectedRequestKind,
    operation_id: String,
    request_digest: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RejectedPayload { request_admission: RejectedRequest }

fn rejected_intent<T: Serialize>(actor: &str, operation: &str, request: &T,
    kind: RejectedRequestKind, failure: &RequestAttemptFailure) -> Result<StoredIntent, FileError> {
    if !failure.before_own_prepare() { return Err(failure.error); }
    validate_operation(operation)?;
    let digest = hex(&Sha256::digest(serde_json::to_vec(request).map_err(|_| FileError::InvalidRequest)?));
    let payload = serde_json::to_value(RejectedPayload { request_admission: RejectedRequest {
        version: 1, kind, operation_id: operation.into(), request_digest: digest.clone(),
    } }).map_err(|_| FileError::StorageIntegrity)?;
    Ok(StoredIntent {
        actor_binding: actor.into(), operation_id: operation.into(), request_digest: digest,
        payload, state: LocalFileEffectState::Rejected, accepted_sequence: None,
        receipt: Some(LocalFileEffectReceipt { operation_id: operation.into(),
            state: LocalFileEffectState::Rejected, accepted_sequence: None,
            failure: Some(crate::storage::error_failure(failure.error)), entry: None, recycle_id: None }),
    })
}

fn intent_receipt(intent: &StoredIntent) -> Result<LocalFileEffectReceipt, FileError> {
    match &intent.receipt {
        Some(receipt) if receipt.operation_id == intent.operation_id && receipt.state == intent.state
            && receipt.accepted_sequence == intent.accepted_sequence
            && (!matches!(receipt.state, LocalFileEffectState::Rejected | LocalFileEffectState::Restored | LocalFileEffectState::Partial)
                || receipt.failure.is_some()) => Ok(receipt.clone()),
        Some(_) => Err(FileError::StorageIntegrity),
        None if matches!(intent.state, LocalFileEffectState::Applied | LocalFileEffectState::Restored
            | LocalFileEffectState::Rejected | LocalFileEffectState::Partial) => Err(FileError::StorageIntegrity),
        None => Ok(LocalFileEffectReceipt { operation_id: intent.operation_id.clone(), state: intent.state,
            accepted_sequence: intent.accepted_sequence, failure: None, entry: None, recycle_id: None }),
    }
}

fn admission_rejection(intent: &StoredIntent, kind: RejectedRequestKind)
    -> Result<Option<LocalFileEffectReceipt>, FileError> {
    if intent.payload.get("request_admission").is_none() { return Ok(None); }
    let payload: RejectedPayload = serde_json::from_value(intent.payload.clone())
        .map_err(|_| FileError::StorageIntegrity)?;
    let marker = payload.request_admission;
    if marker.version != 1 || marker.kind != kind || marker.operation_id != intent.operation_id
        || marker.request_digest != intent.request_digest || marker.request_digest.len() != 64
        || !marker.request_digest.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || intent.state != LocalFileEffectState::Rejected || intent.accepted_sequence.is_some() {
        return Err(FileError::StorageIntegrity);
    }
    validate_operation(&marker.operation_id).map_err(|_| FileError::StorageIntegrity)?;
    let receipt = intent_receipt(intent)?;
    if receipt.failure.is_none() || receipt.entry.is_some() || receipt.recycle_id.is_some() {
        return Err(FileError::StorageIntegrity);
    }
    Ok(Some(receipt))
}

pub(super) fn directory_binding_rejection(intent: &StoredIntent)
    -> Result<Option<LocalFileDirectoryBindingReceipt>, FileError> {
    Ok(admission_rejection(intent, RejectedRequestKind::DirectoryBinding)?.map(|effect|
        LocalFileDirectoryBindingReceipt { effect, catalog_state: LocalFileDirectoryCatalogState::Pending,
            target: None }))
}

impl LocalFileManager {
    pub(super) fn receipt_move_qualification_refusal(&self, actor: &TrustedFileActor,
        request: &LocalFileMutationRequest, error: FileError) -> Result<LocalFileEffectReceipt, FileError> {
        self.check_actor(actor)?;
        let failure = RequestAttemptFailure::at(RequestPhase::Qualification, error);
        let rejected = rejected_intent(&actor.task_owner(), &request.operation_id, request,
            RejectedRequestKind::Mutation, &failure)?;
        let stored = self.persist_request_rejection(&rejected)?;
        Ok(Self::receipt_view(actor, intent_receipt(&stored)?))
    }
    pub(super) fn resolve_mutation_attempt(&self, actor: &TrustedFileActor, reference: &str,
        now: u64) -> RequestAttempt<BoundEntry> {
        self.check_actor(actor)?;
        let registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
        let lease = in_phase(RequestPhase::Qualification,
            registry.entries.get(reference).ok_or(FileError::Denied))?;
        if lease.actor != actor.binding() {
            return Err(RequestAttemptFailure::at(RequestPhase::Qualification, FileError::Denied));
        }
        if lease.expires <= now {
            return Err(RequestAttemptFailure::at(RequestPhase::Qualification, FileError::StaleReference));
        }
        let entry = lease.entry.clone();
        drop(registry);
        self.recheck_mutation_entry_bindings(actor, &[&entry])?;
        Ok(entry)
    }

    pub(super) fn replay_request_attempt(actor: &TrustedFileActor, intent: &StoredIntent)
        -> RequestAttempt<LocalFileEffectReceipt> {
        admission_rejection(intent, RejectedRequestKind::Mutation)?;
        let receipt = intent_receipt(intent)?;
        Self::replay_outcome(actor, receipt.clone())
            .map_err(|error| RequestAttemptFailure::original(error, receipt))
    }

    fn persist_request_rejection(&self, rejected: &StoredIntent) -> Result<StoredIntent, FileError> {
        // The helper returns a concurrent original row untouched, never a
        // fabricated rejection inferred from an earlier absent lookup.
        let stored = self.store.reject_unprepared(rejected).map_err(|error| match error {
            FileError::Conflict => FileError::Conflict,
            _ => FileError::IntakeUncertain,
        })?;
        if stored.actor_binding != rejected.actor_binding || stored.operation_id != rejected.operation_id
            || stored.request_digest != rejected.request_digest {
            return Err(FileError::IntakeUncertain);
        }
        Ok(stored)
    }

    /// Native-owner IPC projection. The existing Rust mutation error contract
    /// remains on `mutate`; this entry returns a persisted request refusal.
    pub fn mutate_receipted(&self, actor: &TrustedFileActor, request: &LocalFileMutationRequest,
        now: u64) -> Result<LocalFileEffectReceipt, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        match self.mutate_attempt(actor, request, now, None) {
            Ok(receipt) => Ok(receipt),
            Err(failure) if failure.original_receipt.is_some() => {
                Ok(Self::receipt_view(actor, failure.original_receipt.ok_or(FileError::StorageIntegrity)?))
            }
            Err(failure) if failure.before_own_prepare() => {
                let rejected = rejected_intent(&actor.task_owner(), &request.operation_id, request,
                    RejectedRequestKind::Mutation, &failure)?;
                let stored = self.persist_request_rejection(&rejected)?;
                Ok(Self::receipt_view(actor, intent_receipt(&stored)?))
            }
            Err(failure) => Err(failure.error()),
        }
    }

    /// Authenticated host projections use a qualified A1 snapshot, never a
    /// wire-supplied actor or the native owner's receipt-returning entry.
    pub fn mutate_authenticated_member_receipted(&self, actor: &TrustedFileActor,
        request: &LocalFileMutationRequest, now: u64)
        -> Result<LocalFileEffectReceipt, FileError> {
        self.check_actor(actor)?;
        if !matches!(actor, TrustedFileActor::ServerMember { .. }) { return Err(FileError::Denied); }
        let snapshot = self.authorization.action_snapshot(actor)?.ok_or(FileError::Unavailable)?;
        match self.mutate_attempt(actor, request, now, Some(snapshot.as_ref())) {
            Ok(receipt) => Ok(Self::receipt_view(actor, receipt)),
            Err(failure) if failure.original_receipt.is_some() => {
                Ok(Self::receipt_view(actor, failure.original_receipt.ok_or(FileError::StorageIntegrity)?))
            }
            Err(failure) if failure.before_own_prepare() => {
                let rejected = rejected_intent(&actor.task_owner(), &request.operation_id, request,
                    RejectedRequestKind::Mutation, &failure)?;
                let stored = self.persist_request_rejection(&rejected)?;
                Ok(Self::receipt_view(actor, intent_receipt(&stored)?))
            }
            Err(failure) if failure.phase == RequestPhase::OrderedEffect => {
                // This is a query of the original FIFO result, not a second
                // admission or a fabricated zero-effect refusal.
                let stored = self.store.load(&actor.task_owner(), &request.operation_id)
                    .map_err(|_| FileError::EffectUncertain)?.ok_or(FileError::EffectUncertain)?;
                let digest = hex(&Sha256::digest(serde_json::to_vec(request)
                    .map_err(|_| FileError::InvalidRequest)?));
                if stored.request_digest != digest { return Err(FileError::Conflict); }
                if stored.receipt.is_none() && stored.accepted_sequence.is_none() {
                    return Err(failure.error());
                }
                Ok(Self::receipt_view(actor, intent_receipt(&stored)?))
            }
            Err(failure) => Err(failure.error()),
        }
    }

    /// Independent permission-maintenance failures are not converted into a
    /// claim that directory registration, or the whole call, had zero effect.
    pub fn register_directory_binding_receipted(&self, actor: &TrustedFileActor,
        request: &LocalFileDirectoryBindingRequest, now: u64)
        -> Result<LocalFileDirectoryBindingReceipt, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        match self.register_directory_binding_attempt(actor, request, now) {
            Ok(receipt) => Ok(receipt),
            Err(failure) if failure.before_own_prepare() => {
                let rejected = rejected_intent(&actor.task_owner(), &request.operation_id, request,
                    RejectedRequestKind::DirectoryBinding, &failure)?;
                let stored = self.persist_request_rejection(&rejected)?;
                if let Some(receipt) = directory_binding_rejection(&stored)? { return Ok(receipt); }
                // A competing original registration owns this operation. Its
                // catalog state is looked up; no synthetic binding is returned.
                self.lookup_directory_binding(actor, &request.operation_id)?.ok_or(FileError::IntakeUncertain)
            }
            Err(failure) => Err(failure.error()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{LocalFileEffectFailure, LocalFileMutation};

    fn mutation() -> LocalFileMutationRequest {
        LocalFileMutationRequest { operation_id: "rejected.mutation".into(), mutation: LocalFileMutation::Mkdir {
            parent_ref: "owner-reference".into(), name: "invalid/name".into() } }
    }

    fn binding() -> LocalFileDirectoryBindingRequest {
        LocalFileDirectoryBindingRequest { operation_id: "rejected.binding".into(), directory_ref: "owner-reference".into(),
            expected_revision: "current-revision".into(), display_name: "".into() }
    }

    fn binding_rejection() -> StoredIntent {
        let request = binding();
        rejected_intent("owner", &request.operation_id, &request, RejectedRequestKind::DirectoryBinding,
            &RequestAttemptFailure::at(RequestPhase::Qualification, FileError::InvalidRequest)).unwrap()
    }

    #[test]
    fn only_typed_own_request_qualification_can_be_receipted() {
        for error in [FileError::InvalidRequest, FileError::Denied, FileError::NotFound, FileError::StaleReference,
            FileError::Conflict, FileError::Unavailable, FileError::LimitExceeded] {
            assert!(RequestAttemptFailure::at(RequestPhase::Qualification, error).before_own_prepare());
            for phase in [RequestPhase::Unclassified, RequestPhase::IndependentPermissionMaintenance,
                RequestPhase::OwnPrepare, RequestPhase::OrderedEffect] {
                assert!(!RequestAttemptFailure::at(phase, error).before_own_prepare());
            }
        }
        for error in [FileError::StorageUnavailable, FileError::StorageIntegrity,
            FileError::IntakeUncertain, FileError::EffectUncertain] {
            assert!(!RequestAttemptFailure::at(RequestPhase::Qualification, error).before_own_prepare());
        }
    }

    #[test]
    fn rejected_marker_is_bounded_and_original_digest_has_no_synthetic_sequence() {
        let request = mutation();
        let intent = rejected_intent("owner", &request.operation_id, &request, RejectedRequestKind::Mutation,
            &RequestAttemptFailure::at(RequestPhase::Qualification, FileError::InvalidRequest)).unwrap();
        assert_eq!(intent.request_digest, hex(&Sha256::digest(serde_json::to_vec(&request).unwrap())));
        let receipt = admission_rejection(&intent, RejectedRequestKind::Mutation).unwrap().unwrap();
        assert_eq!(receipt.failure, Some(LocalFileEffectFailure::InvalidRequest));
        assert_eq!(receipt.accepted_sequence, None);
        assert_eq!(intent.payload.as_object().unwrap().len(), 1);
        assert!(intent.payload.to_string().len() < 512);
        assert!(!intent.payload.to_string().contains("owner-reference"));
        assert!(!intent.payload.to_string().contains("invalid/name"));
    }

    #[test]
    fn binding_rejection_has_no_fictitious_target_or_catalog_ack() {
        let projected = directory_binding_rejection(&binding_rejection()).unwrap().unwrap();
        assert_eq!(projected.effect.state, LocalFileEffectState::Rejected);
        assert_eq!(projected.effect.accepted_sequence, None);
        assert_eq!(projected.catalog_state, LocalFileDirectoryCatalogState::Pending);
        assert_eq!(projected.target, None);
    }

    #[test]
    fn malformed_or_nonterminal_marker_is_not_a_known_rejection() {
        for state in [LocalFileEffectState::Prepared, LocalFileEffectState::EffectStarted,
            LocalFileEffectState::BackupMoved, LocalFileEffectState::Applied, LocalFileEffectState::Restored,
            LocalFileEffectState::Partial, LocalFileEffectState::ReconcileRequired] {
            let mut intent = binding_rejection(); intent.state = state;
            assert!(directory_binding_rejection(&intent).is_err());
        }
        for change in 0..9 {
            let mut intent = binding_rejection();
            match change {
                0 => intent.accepted_sequence = Some(1),
                1 => intent.request_digest = "0".repeat(64),
                2 => intent.payload["request_admission"]["operation_id"] = "different".into(),
                3 => intent.payload["request_admission"]["version"] = 2.into(),
                4 => intent.payload["request_admission"]["kind"] = "mutation".into(),
                5 => intent.payload["extra"] = true.into(),
                6 => intent.receipt.as_mut().unwrap().failure = None,
                7 => intent.receipt.as_mut().unwrap().accepted_sequence = Some(1),
                _ => intent.receipt.as_mut().unwrap().operation_id = "different".into(),
            }
            assert!(directory_binding_rejection(&intent).is_err(), "mutation {change}");
        }
        let mut intent = binding_rejection(); intent.payload = serde_json::json!({"directory_binding": {}});
        assert_eq!(directory_binding_rejection(&intent).unwrap(), None);
    }

    #[test]
    fn concurrent_original_pending_projection_never_becomes_rejected() {
        let mut intent = binding_rejection(); intent.state = LocalFileEffectState::Prepared; intent.receipt = None;
        for sequence in [None, Some(17)] {
            intent.accepted_sequence = sequence;
            let receipt = intent_receipt(&intent).unwrap();
            assert_eq!(receipt.state, LocalFileEffectState::Prepared);
            assert_eq!(receipt.accepted_sequence, sequence);
            assert_eq!(receipt.failure, None);
        }
        intent.state = LocalFileEffectState::ReconcileRequired;
        assert_eq!(intent_receipt(&intent).unwrap().state, LocalFileEffectState::ReconcileRequired);
    }

    #[test]
    fn known_partial_is_an_original_terminal_receipt_not_an_admission_refusal() {
        let actor = TrustedFileActor::ServerMember { workspace_id: "workspace".into(), session_id: "session".into(),
            member_id: "member".into(), device_id: "device".into(), connection_epoch: 1 };
        let mut original = binding_rejection();
        original.payload = serde_json::json!({"cross_volume_file_move":{}});
        original.state = LocalFileEffectState::Partial;
        original.accepted_sequence = Some(19);
        let receipt = original.receipt.as_mut().unwrap();
        receipt.state = LocalFileEffectState::Partial;
        receipt.accepted_sequence = Some(19);
        receipt.failure = Some(LocalFileEffectFailure::Conflict);
        assert_eq!(LocalFileManager::replay_request_attempt(&actor, &original).unwrap().state,
            LocalFileEffectState::Partial);
        assert!(admission_rejection(&original, RejectedRequestKind::Mutation).unwrap().is_none());
        original.receipt = None;
        assert_eq!(intent_receipt(&original), Err(FileError::StorageIntegrity));
    }

    #[test]
    fn member_projection_keeps_original_fifo_sequence_and_redacts_private_receipt() {
        let actor = TrustedFileActor::ServerMember { workspace_id: "workspace".into(),
            session_id: "session".into(), member_id: "member".into(), device_id: "device".into(),
            connection_epoch: 1 };
        let mut intent = binding_rejection();
        intent.payload = serde_json::json!({"source": null, "action": "delete"});
        intent.accepted_sequence = Some(24);
        let receipt = intent.receipt.as_mut().unwrap();
        receipt.accepted_sequence = Some(24);
        receipt.failure = Some(LocalFileEffectFailure::Denied);
        receipt.recycle_id = Some("private-recycle-provenance".into());
        let projected = LocalFileManager::receipt_view(&actor, intent_receipt(&intent).unwrap());
        assert_eq!(projected.state, LocalFileEffectState::Rejected);
        assert_eq!(projected.accepted_sequence, Some(24));
        assert_eq!(projected.failure, Some(LocalFileEffectFailure::Denied));
        assert_eq!(projected.recycle_id, None);
        assert_eq!(admission_rejection(&intent, RejectedRequestKind::Mutation).unwrap(), None);
    }
}
