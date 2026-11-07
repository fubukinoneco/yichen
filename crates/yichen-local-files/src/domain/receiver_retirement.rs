use super::*;
use yichen_transfer::core::DISCONNECTION_RETENTION_MS;
use crate::{DownloadPreparationState, receiver_lifecycle::{ConnectionUpdate, StoredReceiverLifecycle}};

mod cancellation;
pub use cancellation::HostCancelledReceiverEvidence;

/// Read by trusted native composition only. This is neither a task ledger nor
/// a deletion grant; the domain still checks its original stage and effect.
pub struct ReceiverRetirementBinding {
    pub original_operation_id: String,
    pub staging_id: String,
    pub descriptor: Option<UnifiedTransferDescriptor>,
    pub upload_source: Option<UploadPreparationSource>,
    pub download_source: Option<DownloadPreparationSource>,
}

/// Construct only after reading the original terminal canonical row under the
/// trusted Host task boundary. Never deserialize or accept this from a caller.
pub struct HostExpiredReceiverEvidence {
    descriptor: UnifiedTransferDescriptor,
    actor: TransferActor,
    staging_id: String,
    request_sha256: String,
    revision: u64,
    disconnected_at_unix_ms: u64,
    last_activity_at_unix_ms: u64,
}
impl HostExpiredReceiverEvidence {
    /// The private Host adapter must have proved Failed/DisconnectedExpired,
    /// no acceptance/commit receipt and no live range before invoking this.
    pub fn from_trusted_expired_task(descriptor: UnifiedTransferDescriptor, actor: TransferActor,
        staging_id: String, request_sha256: String, revision: u64,
        disconnected_at_unix_ms: u64, last_activity_at_unix_ms: u64) -> Result<Self, FileError> {
        descriptor.validate().map_err(|_| FileError::InvalidRequest)?;
        actor.validate().map_err(|_| FileError::InvalidRequest)?;
        validate_operation(&staging_id)?;
        validate_transfer_sha256(&request_sha256).map_err(|_| FileError::InvalidRequest)?;
        if descriptor.direction != TransferDirection::Upload || revision == 0
            || disconnected_at_unix_ms == 0 || disconnected_at_unix_ms < last_activity_at_unix_ms {
            return Err(FileError::Conflict);
        }
        Ok(Self { descriptor, actor, staging_id, request_sha256, revision,
            disconnected_at_unix_ms, last_activity_at_unix_ms })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeReceiverConnectionState {
    Disconnected,
    Recovering,
    ManuallyPaused,
}

pub enum ReceiverRetirementEvidence {
    HostUpload(HostExpiredReceiverEvidence),
    Cancelled(HostCancelledReceiverEvidence),
    /// Read the original local receive intent and actual channel state. No
    /// online Host Query is required to retire the owner's unfinished cache.
    NativeDownload { source: DownloadPreparationSource, connection: NativeReceiverConnectionState },
}

pub trait UnfinishedReceiverRetirementAuthority: Send + Sync {
    /// Hold the existing per-task/current-source boundary through this one
    /// metadata-only callback. It must not enter native IO, FIFO or Host maps.
    fn with_current_receiver(&self, expected: &ReceiverRetirementBinding,
        decision: &mut dyn FnMut(&ReceiverRetirementEvidence) -> Result<(), FileError>)
        -> Result<(), FileError>;
}

#[derive(Debug, Clone)]
pub struct ReceiverRetirementReceipt {
    pub original_operation_id: String,
    pub staging_id: String,
    pub state: DownloadPreparationState,
    pub first_disconnected_at_unix_ms: Option<u64>,
    pub manually_paused: bool,
    pub lifecycle_revision: u64,
    pub retirement_operation_id: Option<String>,
    /// Retired with no receipt only bars new receive work. Applied belongs to
    /// the separate exact cache retirement effect, never the original commit.
    pub receipt: Option<LocalFileEffectReceipt>,
}

fn due(first: Option<u64>, manual_pause: bool, now: u64) -> bool {
    !manual_pause && first.is_some_and(|first| first > 0 && now.checked_sub(first)
        .is_some_and(|elapsed| elapsed >= DISCONNECTION_RETENTION_MS))
}

fn decode_receiver(record: &StoredReceiverLifecycle) -> Result<(ReceiverRetirementBinding, StagingBinding), FileError> {
    let (upload_source, download_source, binding) = if record.preparation.plan.get("kind").is_some() {
        let (plan, binding) = upload_preparation::decode(&record.preparation)?;
        (Some(plan.source), None, binding)
    } else {
        let (plan, binding) = download_preparation::decode(&record.preparation)?;
        (None, Some(plan.source), binding)
    };
    let binding = binding.ok_or(FileError::EffectUncertain)?;
    if binding.owner_binding != record.actor_binding || binding.operation_id != record.original_operation
        || binding.stage_creation_time.is_none_or(|birth| birth <= 0)
        || binding.stage_name != format!("stage-{}", record.preparation.staging_id)
        || record.revision == 0 {
        return Err(FileError::StorageIntegrity);
    }
    match &binding.destination {
        SinkDestination::BoundRoot(bound) if bound.root.private_control.is_some() => {}
        SinkDestination::NativeOwnerSelectedDestination(selected)
            if upload_source.is_none() && download_source.is_some() => selected.validate()?,
        _ => return Err(FileError::StorageIntegrity),
    }
    let descriptor = record.preparation.descriptor.clone().map(serde_json::from_value::<UnifiedTransferDescriptor>)
        .transpose().map_err(|_| FileError::StorageIntegrity)?;
    if let Some(descriptor) = &descriptor {
        if descriptor.sink != binding.sink_object || descriptor.identity.idempotency_key != record.original_operation {
            return Err(FileError::StorageIntegrity);
        }
        if let Some(source) = &upload_source { source.check_descriptor(descriptor)?; }
        if let Some(source) = &download_source { source.check_object(descriptor)?; }
    } else if record.preparation.state == DownloadPreparationState::Bound {
        return Err(FileError::StorageIntegrity);
    }
    Ok((ReceiverRetirementBinding { original_operation_id: record.original_operation.clone(),
        staging_id: record.preparation.staging_id.clone(), descriptor, upload_source, download_source }, binding))
}

fn evidence_update(expected: &ReceiverRetirementBinding, owner: &TrustedFileActor,
    evidence: &ReceiverRetirementEvidence, record: &StoredReceiverLifecycle, now: u64, retire: bool)
    -> Result<ConnectionUpdate, FileError> {
    match evidence {
        ReceiverRetirementEvidence::Cancelled(actual) => actual.retirement_update(expected, owner, retire),
        ReceiverRetirementEvidence::HostUpload(actual) => {
            let source = expected.upload_source.as_ref().ok_or(FileError::Conflict)?;
            if expected.download_source.is_some() || expected.descriptor.as_ref() != Some(&actual.descriptor)
                || actual.actor != source.actor || actual.request_sha256 != source.request_sha256
                || actual.staging_id != expected.staging_id || actual.revision == 0
                || actual.disconnected_at_unix_ms < actual.last_activity_at_unix_ms
                || !due(Some(actual.disconnected_at_unix_ms), false, now) {
                return Err(FileError::Conflict);
            }
            source.check_descriptor(&actual.descriptor)?;
            Ok(ConnectionUpdate::HostExpired { first: actual.disconnected_at_unix_ms })
        }
        ReceiverRetirementEvidence::NativeDownload { source, connection } => {
            if expected.upload_source.is_some() || expected.download_source.as_ref() != Some(source) {
                return Err(FileError::Conflict);
            }
            source.check_owner(owner)?;
            if retire && (*connection != NativeReceiverConnectionState::Disconnected
                || !due(record.disconnected_at, record.manually_paused, now)) {
                return Err(FileError::Conflict);
            }
            Ok(match connection {
                NativeReceiverConnectionState::Disconnected => ConnectionUpdate::Disconnected,
                NativeReceiverConnectionState::Recovering => ConnectionUpdate::Recovering,
                NativeReceiverConnectionState::ManuallyPaused => ConnectionUpdate::ManuallyPaused,
            })
        }
    }
}

impl LocalFileManager {
    fn owned_receiver(&self, owner: &TrustedFileActor, operation: &str, staging: &str)
        -> Result<(StoredReceiverLifecycle, ReceiverRetirementBinding, StagingBinding), FileError> {
        self.check_actor(owner)?;
        if !owner.is_local_owner() { return Err(FileError::Denied); }
        validate_operation(operation)?;
        validate_operation(staging)?;
        let record = self.store.receiver_lifecycle(staging, operation)?;
        let (expected, binding) = decode_receiver(&record)?;
        // Current native-owner qualification, not the possibly revoked member's
        // grant. Only its own application cache is eligible for this operation.
        self.qualify_receiver_owner(owner, &binding)?;
        Ok((record, expected, binding))
    }

    fn retirement_view(&self, record: &StoredReceiverLifecycle) -> Result<ReceiverRetirementReceipt, FileError> {
        let receipt = record.retirement_effect.as_ref().map(|operation| {
            self.store.load(&record.actor_binding, operation).map(|intent| intent.map(|intent| {
                intent.receipt.unwrap_or(LocalFileEffectReceipt { operation_id: intent.operation_id,
                    state: intent.state, accepted_sequence: intent.accepted_sequence, failure: None,
                    entry: None, recycle_id: None })
            }))
        }).transpose()?.flatten();
        Ok(ReceiverRetirementReceipt { original_operation_id: record.original_operation.clone(),
            staging_id: record.preparation.staging_id.clone(), state: record.preparation.state,
            first_disconnected_at_unix_ms: record.disconnected_at, manually_paused: record.manually_paused,
            lifecycle_revision: record.revision, retirement_operation_id: record.retirement_effect.clone(), receipt })
    }

    pub fn lookup_receiver_retirement(&self, owner: &TrustedFileActor, operation: &str, staging: &str)
        -> Result<ReceiverRetirementReceipt, FileError> {
        let (record, _, _) = self.owned_receiver(owner, operation, staging)?;
        self.retirement_view(&record)
    }

    pub fn observe_receiver_connection(&self, owner: &TrustedFileActor, operation: &str, staging: &str,
        authority: &dyn UnfinishedReceiverRetirementAuthority, now: u64) -> Result<ReceiverRetirementReceipt, FileError> {
        let started = std::time::Instant::now();
        let (record, expected, binding) = self.owned_receiver(owner, operation, staging)?;
        if record.preparation.state == DownloadPreparationState::Retired { return self.retirement_view(&record); }
        let mut updated = None;
        authority.with_current_receiver(&expected, &mut |evidence| {
            if updated.is_some() { return Err(FileError::Conflict); }
            let now = elapsed_now(now, started);
            let update = evidence_update(&expected, owner, evidence, &record, now, false)?;
            updated = Some(self.store.receiver_connection_decision(&record, update, now, None)?);
            Ok(())
        })?;
        self.qualify_receiver_owner(owner, &binding)?;
        self.retirement_view(&updated.ok_or(FileError::Denied)?)
    }

    /// The original task boundary covers only the metadata decision. Exclusive
    /// native admission and the existing file FIFO are entered after it is gone.
    pub fn retire_unfinished_receiver(&self, owner: &TrustedFileActor, operation: &str, staging: &str,
        authority: &dyn UnfinishedReceiverRetirementAuthority, now: u64) -> Result<ReceiverRetirementReceipt, FileError> {
        let started = std::time::Instant::now();
        let (record, expected, binding) = self.owned_receiver(owner, operation, staging)?;
        let retired = if record.preparation.state == DownloadPreparationState::Retired {
            record
        } else {
            let effect_id = token()?;
            let payload = serde_json::json!({"receiver_retirement": {"original_operation":operation,
                "stage":staging,"storage_owner":self.host.owner_person_id},"binding":binding});
            let mut decided = None;
            authority.with_current_receiver(&expected, &mut |evidence| {
                if decided.is_some() { return Err(FileError::Conflict); }
                let now = elapsed_now(now, started);
                let update = evidence_update(&expected, owner, evidence, &record, now, true)?;
                decided = Some(self.store.receiver_connection_decision(&record, update, now, Some((&effect_id, &payload)))?);
                Ok(())
            })?;
            decided.ok_or(FileError::Denied)?
        };
        self.dispatch_receiver_retirement(owner, &retired, &binding)?;
        self.retirement_view(&self.store.receiver_lifecycle(staging, operation)?)
    }

    fn dispatch_receiver_retirement(&self, owner: &TrustedFileActor, retired: &StoredReceiverLifecycle,
        binding: &StagingBinding) -> Result<(), FileError> {
        let operation = retired.retirement_effect.as_ref().ok_or(FileError::EffectUncertain)?;
        let payload = retired.retirement_intent.as_ref().ok_or(FileError::EffectUncertain)?;
        if payload.get("binding") != Some(&serde_json::to_value(binding).map_err(|_| FileError::StorageIntegrity)?) {
            return Err(FileError::StorageIntegrity);
        }
        if let Some(intent) = self.store.load(&retired.actor_binding, operation)? {
            if intent.receipt.is_some() { return Ok(()); }
            if intent.state != LocalFileEffectState::Prepared { return Err(FileError::EffectUncertain); }
        }
        let mut selected_held = None;
        let root = match &binding.destination {
            SinkDestination::BoundRoot(bound) => {
                let root = self.root(&bound.root.root_id)?;
                check_retirement_root(&root, bound)?;
                Some(root)
            }
            SinkDestination::NativeOwnerSelectedDestination(selected) => {
                selected_held = Some(self.open_selected_destination_for_retirement(owner, selected)?);
                None
            }
        };
        // A live writer refuses here, before preparing or admitting any effect.
        // The Retired decision and its fixed original ID remain queryable.
        let mut held = if let Some(selected) = &selected_held {
            selected.private.open_owned_staging(OsStr::new(&binding.stage_name), binding.stage_identity.into(),
                binding.stage_creation_time.ok_or(FileError::StorageIntegrity)?, binding.total_bytes)?
        } else {
            self.open_private(root.as_ref().ok_or(FileError::StorageIntegrity)?)?.open_owned_staging(
                OsStr::new(&binding.stage_name), binding.stage_identity.into(),
                binding.stage_creation_time.ok_or(FileError::StorageIntegrity)?, binding.total_bytes)?
        };
        check_staging_entity(binding, held.snapshot()?.into())?;
        let intent = self.store.prepare(&StoredIntent { actor_binding: retired.actor_binding.clone(),
            operation_id: operation.clone(), request_digest: hex(&Sha256::digest(
                serde_json::to_vec(payload).map_err(|_| FileError::StorageIntegrity)?)), payload: payload.clone(),
            state: LocalFileEffectState::Prepared, receipt: None, accepted_sequence: None })?;
        if intent.receipt.is_some() { return Ok(()); }
        if intent.state != LocalFileEffectState::Prepared { return Err(FileError::EffectUncertain); }
        self.with_ordered_file_effect(owner, &intent, |admitted| self.authorization.fenced_effect(owner, &[], &mut || {
            self.store.with_effect_transaction(|tx| {
                if let Some(root) = &root { root_lock(tx, &root.root_id)?; }
                if let Some(selected) = &selected_held {
                    if let PrivateControlLocation::BoundRoot { root_id, .. } = &selected.reservation.location {
                        root_lock(tx, root_id)?;
                    }
                }
                let _effect = self.effect.lock().map_err(|_| FileError::Unavailable)?;
                if let Some(root) = &root {
                    check_retirement_root(&PostgresLocalFileStore::load_root(tx, &root.root_id)?, binding.bound()?)?;
                } else {
                    self.check_selected_destination_held(owner, binding.destination.selected().ok_or(FileError::StorageIntegrity)?,
                        selected_held.as_ref().ok_or(FileError::StorageIntegrity)?, None)?;
                }
                let current = self.store.receiver_lifecycle(&retired.preparation.staging_id, &retired.original_operation)?;
                if current.preparation.state != DownloadPreparationState::Retired
                    || current.retirement_effect.as_ref() != Some(operation)
                    || current.retirement_intent.as_ref() != Some(payload) || current.completed {
                    return Err(FileError::Conflict);
                }
                let actual: StoredSnapshot = held.snapshot()?.into();
                check_staging_entity(binding, actual)?;
                self.store.start_effect(admitted, &serde_json::json!({"retirement":payload,"actual":actual}))?;
                held.remove_owned().map_err(|_| FileError::EffectUncertain)?;
                let receipt = LocalFileEffectReceipt { operation_id: admitted.operation_id.clone(),
                    state: LocalFileEffectState::Applied, accepted_sequence: admitted.accepted_sequence,
                    failure: None, entry: None, recycle_id: None };
                PostgresLocalFileStore::finish(tx, admitted, &receipt,
                    &serde_json::json!({"retirement":payload,"removed":actual}))?;
                Ok(receipt)
            })
        }))?;
        Ok(())
    }

    fn qualify_receiver_owner(&self, owner: &TrustedFileActor, binding: &StagingBinding) -> Result<(), FileError> {
        match &binding.destination {
            SinkDestination::BoundRoot(bound) => self.authorization.authorize(owner,
                &self.target(&bound.root, &bound.parent), ServerFileAction::CreateFile).map(|_| ()),
            SinkDestination::NativeOwnerSelectedDestination(_) => self.qualify_selected_source_owner(owner).map(|_| ()),
        }
    }
}

fn check_retirement_root(current: &RootBinding, binding: &BoundSinkDestination) -> Result<(), FileError> {
    qualify_writable_root(current)?;
    if current.root_id != binding.root.root_id || current.identity != binding.root.identity
        || current.security_generation != binding.root.security_generation
        || current.private_control.is_none() || current.private_control != binding.root.private_control
        || current.network != binding.root.network || current.trusted_source_utf16 != binding.root.trusted_source_utf16 {
        return Err(FileError::StaleReference);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn receiver_loss_is_continuous_and_manual_pause_never_ages_out() {
        assert!(!due(Some(10), false, 9 + DISCONNECTION_RETENTION_MS));
        assert!(due(Some(10), false, 10 + DISCONNECTION_RETENTION_MS));
        assert!(!due(Some(10), true, 10 + DISCONNECTION_RETENTION_MS));
        assert!(!due(None, false, u64::MAX));
        assert!(!due(Some(10), false, 9));
    }
}
