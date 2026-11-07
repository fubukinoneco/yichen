//! Continuous interruption and retirement facts remain in the original task.
//! These are trusted journal ports, not substitutes for current authorization.
use super::*;

pub use crate::core::DISCONNECTION_RETENTION_MS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanonicalTransferTerminalReason {
    DisconnectedExpired,
}

impl CanonicalTransferTerminalReason {
    pub fn code(self) -> &'static str {
        match self { Self::DisconnectedExpired => "transfer.disconnected_expired" }
    }
}

pub(crate) fn interruption_after_progress(old: &CanonicalTransferTask, progress: &TransferSessionProgress,
    added_chunk: Option<&VerifiedTransferChunk>, receipt: Option<&TransferCommitReceipt>, now: u64) -> Option<u64> {
    if progress.state == UnifiedTransferState::Paused || receipt.is_some() || added_chunk.is_some() {
        None
    } else if progress.state == UnifiedTransferState::Disconnected {
        old.disconnected_at_unix_ms.or(Some(now))
    } else {
        old.disconnected_at_unix_ms
    }
}

pub(super) fn ordinary_unfinished(task: &CanonicalTransferTask) -> bool {
    task.receiver_acceptance.is_none() && task.receipt.is_none() && task.terminal_reason.is_none()
        && matches!(task.progress.state, UnifiedTransferState::Queued | UnifiedTransferState::Admitted
            | UnifiedTransferState::Transferring | UnifiedTransferState::Disconnected)
}

pub(super) fn due(task: &CanonicalTransferTask, now: u64) -> bool {
    ordinary_unfinished(task) && task.disconnected_at_unix_ms.is_some_and(|first|
        now.checked_sub(first).is_some_and(|elapsed| elapsed >= DISCONNECTION_RETENTION_MS))
}

fn validate_loss_time(since: u64, now: u64, last_activity: u64, ordered_range: bool) -> Result<(), CoreError> {
    if since == 0 || !ordered_range && since > now { return Err(CoreError::InvalidContract); }
    if !ordered_range && since < last_activity { return Err(CoreError::Conflict); }
    Ok(())
}

fn connection_success_clears(task: &CanonicalTransferTask, observed_at: u64, now: u64) -> Result<bool, CoreError> {
    if observed_at == 0 || observed_at > now { return Err(CoreError::InvalidContract); }
    if !ordinary_unfinished(task) { return Err(CoreError::InvalidState); }
    Ok(task.disconnected_at_unix_ms.is_some_and(|since| observed_at >= since))
}

impl PostgresTransferStore {
    pub fn conversation_media_connection_candidates(&self,after_sequence:u64,limit:u32)->Result<Vec<CanonicalTransferTask>,CoreError>{
        if !(1..=32).contains(&limit){return Err(CoreError::LimitExceeded);}
        let after=database_u64(after_sequence)?;
        self.client.lock().map_err(|_|CoreError::StorageUnavailable)?.query(
            "SELECT * FROM yichen_transfer.canonical_tasks WHERE accepted_sequence>$1
             AND purpose_json->>'kind'='conversation_media' AND cache_retired_at_unix_ms IS NULL
             AND (receiver_acceptance_json IS NULL AND terminal_reason IS NULL
                  AND progress_json->>'state' IN ('queued','admitted','transferring','disconnected')
               OR terminal_reason='disconnected_expired' AND progress_json->>'state'='failed'
                  AND receipt_json IS NULL AND receiver_acceptance_json IS NULL
               OR progress_json->>'state'='completed' AND receipt_json IS NOT NULL
               OR progress_json->>'state' IN ('failed','cancelled','revoked') AND receipt_json IS NULL AND receiver_acceptance_json IS NULL)
             ORDER BY accepted_sequence LIMIT $2",&[&after,&i64::from(limit)]).map_err(storage_error)?
            .into_iter().map(parse_task).collect()
    }
    /// The original host owner scans only this exact Personal appearance
    /// purpose. Source namespaces remain per-task immutable journal data.
    pub fn personal_appearance_connection_candidates(&self,host:&yichen_contracts::PdiHostSourceRefV1,
        after_sequence:u64,limit:u32)->Result<Vec<CanonicalTransferTask>,CoreError>{
        host.validate().map_err(|_|CoreError::InvalidContract)?;
        if !(1..=32).contains(&limit){return Err(CoreError::LimitExceeded);}
        let after=i64::try_from(after_sequence).map_err(|_|CoreError::LimitExceeded)?;
        self.client.lock().map_err(|_|CoreError::StorageUnavailable)?.query(
            "SELECT * FROM yichen_transfer.canonical_tasks WHERE accepted_sequence>$1
             AND purpose_json->>'kind'='personal_appearance'
             AND purpose_json#>>'{binding,host_source_ref,person_id}'=$2
             AND purpose_json#>>'{binding,host_source_ref,device_id}'=$3
             AND purpose_json#>>'{binding,host_source_ref,source_workspace_id}'=$4
             AND receiver_acceptance_json IS NULL AND
              (terminal_reason IS NULL AND progress_json->>'state' IN ('queued','admitted','transferring','disconnected')
               OR terminal_reason='disconnected_expired' AND progress_json->>'state'='failed'
                  AND receipt_json IS NULL AND cache_retired_at_unix_ms IS NULL)
             ORDER BY accepted_sequence LIMIT $5",
            &[&after,&host.person_id,&host.device_id,&host.source_workspace_id,&i64::from(limit)]).map_err(storage_error)?
            .into_iter().map(parse_task).collect()
    }
    /// Sparse owner pages contain ordinary tasks and terminal caches awaiting
    /// domain retirement. The latter never return to the active user queue.
    pub fn canonical_connection_candidates(&self, source: &str, after_sequence: u64, limit: u32)
        -> Result<Vec<CanonicalTransferTask>, CoreError> {
        validate_id(source)?;
        if !(1..=32).contains(&limit) { return Err(CoreError::LimitExceeded); }
        let after = i64::try_from(after_sequence).map_err(|_| CoreError::LimitExceeded)?;
        self.client.lock().map_err(|_| CoreError::StorageUnavailable)?.query(
            "SELECT * FROM yichen_transfer.canonical_tasks
             WHERE source_id=$1 AND accepted_sequence>$2 AND receiver_acceptance_json IS NULL
              AND COALESCE(purpose_json->>'kind','')<>'conversation_media'
              AND (terminal_reason IS NULL
                   AND progress_json->>'state' IN ('queued','admitted','transferring','disconnected')
                OR terminal_reason='disconnected_expired' AND progress_json->>'state'='failed'
                   AND receipt_json IS NULL AND cache_retired_at_unix_ms IS NULL)
             ORDER BY accepted_sequence LIMIT $3",
            &[&source, &after, &i64::from(limit)]).map_err(storage_error)?
            .into_iter().map(parse_task).collect()
    }

    /// `since` is an observed interruption, not updated_at or session expiry.
    /// The actual owner coordinates this CAS with its task range/activity lock.
    pub fn disconnect_canonical_task(&self, identity: &UnifiedTransferIdentity,
        actor: &TransferActor, expected_revision: u64, since: u64, now: u64)
        -> Result<CanonicalTransferTask, CoreError> {
        self.disconnect_task_observation(identity, actor, expected_revision, since, now, None)
    }

    /// Only the real range owner may supply this observation, after fencing its
    /// original context/event order through actual-idle and the task CAS. UTC
    /// records the loss; it cannot order a range success against a later loss.
    pub fn disconnect_canonical_task_after_range(&self, identity: &UnifiedTransferIdentity,
        context: &AuthenticatedTransferContext, expected_revision: u64, observed_at_unix_ms: u64, now: u64)
        -> Result<CanonicalTransferTask, CoreError> {
        context.validate().map_err(|_| CoreError::InvalidContract)?;
        self.disconnect_task_observation(identity, &context.actor, expected_revision,
            observed_at_unix_ms, now, Some(context))
    }

    fn disconnect_task_observation(&self, identity: &UnifiedTransferIdentity,
        actor: &TransferActor, expected_revision: u64, since: u64, now: u64,
        ordered_range: Option<&AuthenticatedTransferContext>) -> Result<CanonicalTransferTask, CoreError> {
        identity.validate().map_err(|_| CoreError::InvalidContract)?;
        actor.validate().map_err(|_| CoreError::InvalidContract)?;
        validate_loss_time(since, now, 0, ordered_range.is_some())?;
        let mut client = self.client.lock().map_err(|_| CoreError::StorageUnavailable)?;
        let mut tx = client.transaction().map_err(storage_error)?;
        let old = load_task(&mut tx, identity, true)?.ok_or(CoreError::Conflict)?;
        if old.actor != *actor || old.revision != expected_revision { return Err(CoreError::Conflict); }
        if let Some(context) = ordered_range { validate_binding(&old, context)?; }
        if !ordinary_unfinished(&old) { return Err(CoreError::InvalidState); }
        validate_loss_time(since, now, old.last_activity_at_unix_ms, ordered_range.is_some())?;
        if old.progress.state == UnifiedTransferState::Disconnected && old.disconnected_at_unix_ms.is_some() {
            return Ok(old);
        }
        let mut progress = old.progress.clone(); progress.state = UnifiedTransferState::Disconnected;
        validate_update(&old, &progress, old.sent_bytes, None, None)?;
        let first = database_u64(old.disconnected_at_unix_ms.unwrap_or(since))?;
        let next = database_u64(old.revision.checked_add(1).ok_or(CoreError::LimitExceeded)?)?;
        tx.execute("UPDATE yichen_transfer.canonical_tasks SET progress_json=$3,revision=$4,
                    disconnected_at_unix_ms=$5,updated_at_unix_ms=$6 WHERE source_id=$1 AND transfer_id=$2",
            &[&identity.source_id, &identity.transfer_id, &json(&progress)?, &next, &first, &database_u64(now)?])
            .map_err(storage_error)?;
        tx.execute("UPDATE yichen_transfer.task_tickets SET revoked=true WHERE source_id=$1 AND transfer_id=$2",
            &[&identity.source_id, &identity.transfer_id]).map_err(storage_error)?;
        let updated = load_task(&mut tx, identity, false)?.ok_or(CoreError::StorageUnavailable)?;
        tx.commit().map_err(storage_error)?;
        Ok(updated)
    }

    /// Returns finite original task candidates. The owner rechecks actual
    /// callback/worker ownership and exact device loss before making any CAS.
    pub fn interrupted_canonical_tasks(&self, source: &str, now: u64, limit: u32)
        -> Result<Vec<CanonicalTransferTask>, CoreError> {
        validate_id(source)?;
        if !(1..=64).contains(&limit) { return Err(CoreError::LimitExceeded); }
        let threshold = i64::try_from(now.saturating_sub(DISCONNECTION_RETENTION_MS))
            .map_err(|_| CoreError::LimitExceeded)?;
        let rows = self.client.lock().map_err(|_| CoreError::StorageUnavailable)?.query(
            "SELECT * FROM yichen_transfer.canonical_tasks
             WHERE source_id=$1 AND disconnected_at_unix_ms<=$2
              AND terminal_reason IS NULL AND receiver_acceptance_json IS NULL
              AND progress_json->>'state' IN ('queued','admitted','transferring','disconnected')
             ORDER BY disconnected_at_unix_ms,accepted_sequence LIMIT $3",
            &[&source, &threshold, &i64::from(limit)]).map_err(storage_error)?;
        rows.into_iter().map(parse_task).collect()
    }

    /// Expiry and Resume use the same row revision. A Resume CAS is not a
    /// successful range and cannot erase the original continuous-loss clock.
    pub fn expire_disconnected_canonical_task(&self, identity: &UnifiedTransferIdentity,
        actor: &TransferActor, expected_revision: u64, now: u64) -> Result<CanonicalTransferTask, CoreError> {
        identity.validate().map_err(|_| CoreError::InvalidContract)?;
        actor.validate().map_err(|_| CoreError::InvalidContract)?;
        let mut client = self.client.lock().map_err(|_| CoreError::StorageUnavailable)?;
        let mut tx = client.transaction().map_err(storage_error)?;
        let old = load_task(&mut tx, identity, true)?.ok_or(CoreError::Conflict)?;
        if old.actor != *actor || old.revision != expected_revision { return Err(CoreError::Conflict); }
        if !due(&old, now) { return Err(CoreError::InvalidState); }
        let mut progress = old.progress.clone();
        progress.state = UnifiedTransferState::Failed;
        validate_update(&old, &progress, old.sent_bytes, None, None)?;
        let revision = database_u64(old.revision.checked_add(1).ok_or(CoreError::LimitExceeded)?)?;
        tx.execute("UPDATE yichen_transfer.canonical_tasks SET progress_json=$3,revision=$4,
                    terminal_reason='disconnected_expired',updated_at_unix_ms=$5
                    WHERE source_id=$1 AND transfer_id=$2",
            &[&identity.source_id, &identity.transfer_id, &json(&progress)?, &revision, &database_u64(now)?])
            .map_err(storage_error)?;
        tx.execute("UPDATE yichen_transfer.task_tickets SET revoked=true WHERE source_id=$1 AND transfer_id=$2",
            &[&identity.source_id, &identity.transfer_id]).map_err(storage_error)?;
        let updated = load_task(&mut tx, identity, false)?.ok_or(CoreError::StorageUnavailable)?;
        tx.commit().map_err(storage_error)?;
        Ok(updated)
    }

    /// Only the original owner supplies a real same-member/device workspace
    /// authentication/interaction fact under its operation exclusion. This
    /// clears the loss clock, never resumes the task or certifies any bytes.
    pub fn record_canonical_connection_success(&self, identity: &UnifiedTransferIdentity,
        actor: &TransferActor, expected_revision: u64, observed_at: u64, now: u64)
        -> Result<CanonicalTransferTask, CoreError> {
        identity.validate().map_err(|_| CoreError::InvalidContract)?;
        actor.validate().map_err(|_| CoreError::InvalidContract)?;
        let mut client = self.client.lock().map_err(|_| CoreError::StorageUnavailable)?;
        let mut tx = client.transaction().map_err(storage_error)?;
        let old = load_task(&mut tx, identity, true)?.ok_or(CoreError::Conflict)?;
        if old.actor != *actor || old.revision != expected_revision { return Err(CoreError::Conflict); }
        if !connection_success_clears(&old, observed_at, now)? { return Ok(old); }
        let next = database_u64(old.revision.checked_add(1).ok_or(CoreError::LimitExceeded)?)?;
        tx.execute("UPDATE yichen_transfer.canonical_tasks SET disconnected_at_unix_ms=NULL,revision=$3,
                    updated_at_unix_ms=$4 WHERE source_id=$1 AND transfer_id=$2",
            &[&identity.source_id, &identity.transfer_id, &next, &database_u64(now)?]).map_err(storage_error)?;
        let updated = load_task(&mut tx, identity, false)?.ok_or(CoreError::StorageUnavailable)?;
        tx.commit().map_err(storage_error)?;
        Ok(updated)
    }

    /// A successful real range/receiver observation, not Query, keepalive,
    /// ticket renewal or Resume acceptance. The caller retains its real range
    /// activity and current authorization through this tail.
    pub fn record_canonical_range_success(&self, identity: &UnifiedTransferIdentity,
        context: &AuthenticatedTransferContext, revision: u64, now: u64) -> Result<CanonicalTransferTask, CoreError> {
        identity.validate().map_err(|_| CoreError::InvalidContract)?;
        let mut client = self.client.lock().map_err(|_| CoreError::StorageUnavailable)?;
        let mut tx = client.transaction().map_err(storage_error)?;
        let old = load_task(&mut tx, identity, true)?.ok_or(CoreError::Conflict)?;
        validate_binding(&old, context)?;
        if old.revision != revision { return Err(CoreError::Conflict); }
        if !ordinary_unfinished(&old) || !matches!(old.progress.state,
            UnifiedTransferState::Admitted | UnifiedTransferState::Transferring) { return Err(CoreError::InvalidState); }
        let next = database_u64(old.revision.checked_add(1).ok_or(CoreError::LimitExceeded)?)?;
        tx.execute("UPDATE yichen_transfer.canonical_tasks SET disconnected_at_unix_ms=NULL,revision=$3,
                    updated_at_unix_ms=$4,last_activity_at_unix_ms=$5 WHERE source_id=$1 AND transfer_id=$2",
            &[&identity.source_id, &identity.transfer_id, &next, &database_u64(now)?,
              &database_u64(old.last_activity_at_unix_ms.max(now))?]).map_err(storage_error)?;
        let updated = load_task(&mut tx, identity, false)?.ok_or(CoreError::StorageUnavailable)?;
        tx.commit().map_err(storage_error)?;
        Ok(updated)
    }

    /// Only the trusted owner calls this after fresh Resume/source authority.
    /// The technical lease changes neither original request/descriptor nor any
    /// issued ticket expiry. A due interruption cannot be revived by a lease.
    pub fn renew_canonical_task_lease(&self, identity: &UnifiedTransferIdentity,
        context: &AuthenticatedTransferContext, revision: u64, expiry: u64, now: u64)
        -> Result<CanonicalTransferTask, CoreError> {
        identity.validate().map_err(|_| CoreError::InvalidContract)?;
        let mut client = self.client.lock().map_err(|_| CoreError::StorageUnavailable)?;
        let mut tx = client.transaction().map_err(storage_error)?;
        let old = load_task(&mut tx, identity, true)?.ok_or(CoreError::Conflict)?;
        validate_binding(&old, context)?;
        if old.revision != revision { return Err(CoreError::Conflict); }
        if old.receiver_acceptance.is_some() || old.receipt.is_some() || old.terminal_reason.is_some()
            || !matches!(old.progress.state, UnifiedTransferState::Queued | UnifiedTransferState::Admitted
                | UnifiedTransferState::Transferring | UnifiedTransferState::Paused | UnifiedTransferState::Disconnected) {
            return Err(CoreError::InvalidState);
        }
        if due(&old, now) { return Err(CoreError::Expired); }
        if expiry <= now || expiry < old.expires_at_unix_ms { return Err(CoreError::InvalidContract); }
        if expiry == old.expires_at_unix_ms { return Ok(old); }
        let next = database_u64(old.revision.checked_add(1).ok_or(CoreError::LimitExceeded)?)?;
        tx.execute("UPDATE yichen_transfer.canonical_tasks SET expires_at_unix_ms=$3,revision=$4,
                    updated_at_unix_ms=$5 WHERE source_id=$1 AND transfer_id=$2",
            &[&identity.source_id, &identity.transfer_id, &database_u64(expiry)?, &next, &database_u64(now)?])
            .map_err(storage_error)?;
        let updated = load_task(&mut tx, identity, false)?.ok_or(CoreError::StorageUnavailable)?;
        tx.commit().map_err(storage_error)?;
        Ok(updated)
    }

    /// Physical cleanup is a domain action completed before this marker. An
    /// unfinished or unknown effect can never be made cleanup-eligible here.
    pub fn mark_canonical_cache_retired(&self, identity: &UnifiedTransferIdentity, revision: u64, now: u64)
        -> Result<CanonicalTransferTask, CoreError> {
        identity.validate().map_err(|_| CoreError::InvalidContract)?;
        let mut client = self.client.lock().map_err(|_| CoreError::StorageUnavailable)?;
        let mut tx = client.transaction().map_err(storage_error)?;
        let old = load_task(&mut tx, identity, true)?.ok_or(CoreError::Conflict)?;
        if old.revision != revision { return Err(CoreError::Conflict); }
        if !old.conversation_media_staging_retirement_eligible() && (old.terminal_reason != Some(CanonicalTransferTerminalReason::DisconnectedExpired)
            || old.progress.state != UnifiedTransferState::Failed || old.receiver_acceptance.is_some() || old.receipt.is_some()) {
            return Err(CoreError::InvalidState);
        }
        if old.cache_retired_at_unix_ms.is_some() { return Ok(old); }
        let next = database_u64(old.revision.checked_add(1).ok_or(CoreError::LimitExceeded)?)?;
        tx.execute("UPDATE yichen_transfer.canonical_tasks SET cache_retired_at_unix_ms=$3,revision=$4,
                    updated_at_unix_ms=$3 WHERE source_id=$1 AND transfer_id=$2",
            &[&identity.source_id, &identity.transfer_id, &database_u64(now)?, &next]).map_err(storage_error)?;
        let updated = load_task(&mut tx, identity, false)?.ok_or(CoreError::StorageUnavailable)?;
        tx.commit().map_err(storage_error)?;
        Ok(updated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{TransferChecksumAlgorithm, TransferDirection, TransferObjectRef};

    #[test]
    fn ordered_range_clock_does_not_change_the_passive_observation_contract() {
        assert_eq!(validate_loss_time(90, 90, 100, false), Err(CoreError::Conflict));
        assert_eq!(validate_loss_time(100, 90, 100, false), Err(CoreError::InvalidContract));
        assert_eq!(validate_loss_time(90, 90, 100, true), Ok(()));
        assert_eq!(validate_loss_time(100, 90, 100, true), Ok(()));
        assert_eq!(validate_loss_time(0, 90, 100, true), Err(CoreError::InvalidContract));
    }

    fn task(state: UnifiedTransferState) -> CanonicalTransferTask {
        CanonicalTransferTask {
            descriptor: UnifiedTransferDescriptor {
                identity: UnifiedTransferIdentity { protocol_version: 1, source_id: "source".into(), transfer_id: "task".into(), idempotency_key: "operation".into() },
                direction: TransferDirection::Upload,
                source: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "source".into(), version: "1".into(), binding_generation: 1 },
                sink: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "sink".into(), version: "1".into(), binding_generation: 1 },
                total_bytes: 8, chunk_bytes: 4, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None,
            }, actor: TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() }, request_sha256: "a".repeat(64), purpose: None,
            receiver_intent: None, receiver_acceptance: None, staging_id: "stage".into(), expires_at_unix_ms: 1000,
            progress: TransferSessionProgress { state, verified_bytes: 0, verified_chunk_count: 0, verified_sha256: None },
            visibility: TaskVisibility::Shared, display_name: None, accepted_sequence: 1, revision: 1, sent_bytes: 0, receipt: None,
            userdata_finalization: None,
            created_at_unix_ms: 1, updated_at_unix_ms: 2, disconnected_at_unix_ms: Some(10), terminal_reason: None, cache_retired_at_unix_ms: None,
            last_activity_at_unix_ms: 2,
        }
    }

    #[test]
    fn recovery_acceptance_keeps_continuous_window_and_manual_pause_is_not_auto_expiry() {
        let old = task(UnifiedTransferState::Disconnected);
        let mut recovery = old.progress.clone(); recovery.state = UnifiedTransferState::Admitted;
        assert_eq!(interruption_after_progress(&old, &recovery, None, None, 20), Some(10));
        let mut resumed = old.clone(); resumed.progress = recovery;
        assert!(due(&resumed, 10 + DISCONNECTION_RETENTION_MS));
        assert!(!due(&resumed, 9 + DISCONNECTION_RETENTION_MS));
        assert_eq!(interruption_after_progress(&old, &old.progress, None, None, 50), Some(10));
        let mut manual = old.clone(); manual.progress.state = UnifiedTransferState::Paused;
        assert!(!due(&manual, 10 + DISCONNECTION_RETENTION_MS));
        assert_eq!(interruption_after_progress(&old, &manual.progress, None, None, 50), None);
        let verified = VerifiedTransferChunk { offset: 0, length: 4, sha256: "b".repeat(64) };
        assert_eq!(interruption_after_progress(&old, &resumed.progress, Some(&verified), None, 50), None);
        for state in [UnifiedTransferState::Verifying, UnifiedTransferState::Committing, UnifiedTransferState::EffectUncertain,
            UnifiedTransferState::Completed, UnifiedTransferState::Failed, UnifiedTransferState::Cancelled, UnifiedTransferState::Revoked] {
            assert!(!due(&task(state), 10 + DISCONNECTION_RETENTION_MS));
        }
    }

    #[test]
    fn actual_workspace_success_clears_only_its_original_ordinary_loss_clock_without_resuming_bytes() {
        let original = task(UnifiedTransferState::Disconnected);
        assert_eq!(connection_success_clears(&original, 9, 20), Ok(false));
        assert_eq!(connection_success_clears(&original, 10, 20), Ok(true));
        assert_eq!(connection_success_clears(&original, 11, 20), Ok(true));
        assert_eq!(connection_success_clears(&original, 0, 20), Err(CoreError::InvalidContract));
        assert_eq!(connection_success_clears(&original, 21, 20), Err(CoreError::InvalidContract));
        let mut cleared = original.clone(); cleared.disconnected_at_unix_ms = None;
        assert_eq!(connection_success_clears(&cleared, 11, 20), Ok(false));
        assert!(!due(&cleared, 10 + DISCONNECTION_RETENTION_MS));
        assert_eq!(cleared.progress, original.progress);
        assert_eq!(cleared.sent_bytes, original.sent_bytes);
        for state in [UnifiedTransferState::Paused, UnifiedTransferState::Committing,
            UnifiedTransferState::EffectUncertain, UnifiedTransferState::Completed,
            UnifiedTransferState::Cancelled, UnifiedTransferState::Failed, UnifiedTransferState::Revoked] {
            assert_eq!(connection_success_clears(&task(state), 11, 20), Err(CoreError::InvalidState));
        }
    }
}
