//! Private preparation, source reopening and exact SQLite cache retirement.
//! Task state and expiry remain in the original canonical journal.
use super::*;
use serde::{Deserialize, Serialize};
use yichen_contracts::{UnifiedTransferIdentity, UnifiedTransferState, validate_transfer_sha256};
use yichen_transfer::{CanonicalTransferTask, CanonicalTransferTerminalReason};
use yichen_transfer::core::DISCONNECTION_RETENTION_MS;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AppearanceUploadPreparationSource {
    pub identity: UnifiedTransferIdentity,
    pub actor: TransferActor,
    pub source: TransferObjectRef,
    pub total_bytes: u64,
    pub chunk_bytes: u32,
    pub expected_sha256: String,
    pub request_sha256: String,
}

impl AppearanceUploadPreparationSource {
    fn validate(&self) -> Result<(), CoreError> {
        self.identity.validate().map_err(|_| CoreError::InvalidContract)?;
        self.actor.validate().map_err(|_| CoreError::InvalidContract)?;
        self.source.validate().map_err(|_| CoreError::InvalidContract)?;
        validate_transfer_sha256(&self.request_sha256).map_err(|_| CoreError::InvalidContract)?;
        validate_transfer_sha256(&self.expected_sha256).map_err(|_| CoreError::InvalidContract)?;
        if self.source.domain != DOMAIN || self.source.version != self.expected_sha256
            || self.chunk_bytes == 0 || self.chunk_bytes > 1_048_576 || self.total_bytes > MAX_ASSET_BYTES
            || self.total_bytes.div_ceil(u64::from(self.chunk_bytes)) > 65_536 {
            return Err(CoreError::InvalidContract);
        }
        Ok(())
    }
}

/// Captured only from the actual manifest/provider and held source at Enqueue.
/// This is immutable metadata, not a session, file capability or progress row.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AppearancePublishedSourceBinding {
    pub member: String,
    pub version: String,
    pub asset: ServerPixelRoomAssetMetadata,
    pub owner_member: String,
    pub native_device: String,
    pub storage_owner: String,
}

impl AppearancePublishedSourceBinding {
    fn validate(&self, descriptor: &UnifiedTransferDescriptor) -> Result<(), CoreError> {
        descriptor.validate().map_err(|_| CoreError::InvalidContract)?;
        self.asset.validate().map_err(|_| CoreError::InvalidContract)?;
        TransferActor::LocalCaller { caller_id: self.storage_owner.clone(), device_id: self.native_device.clone() }
            .validate().map_err(|_| CoreError::InvalidContract)?;
        if self.member.is_empty() || self.version.is_empty() || self.owner_member.is_empty()
            || descriptor.direction != TransferDirection::Download || descriptor.source.domain != DOMAIN
            || descriptor.source.version != self.asset.sha256 || descriptor.total_bytes != self.asset.byte_length
            || descriptor.expected_sha256.as_ref() != Some(&self.asset.sha256)
            || self.asset.byte_length > MAX_ASSET_BYTES || self.asset.owner_member_id != self.member {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
}

pub(crate) struct AppearanceExpiredTaskEvidence {
    descriptor: UnifiedTransferDescriptor,
    actor: TransferActor,
    staging_id: String,
    request_sha256: String,
    personal_binding: Option<yichen_contracts::PersonalAppearanceTransferBinding>,
}

impl AppearanceExpiredTaskEvidence {
    /// The composition must hold the original actual-idle/task boundary while
    /// reading this terminal row and retiring its stage. No member permission
    /// is inferred from this resource-only proof.
    pub(crate) fn from_trusted_expired_task(task: &CanonicalTransferTask) -> Result<Self, CoreError> {
        task.descriptor.validate().map_err(|_| CoreError::InvalidContract)?;
        task.actor.validate().map_err(|_| CoreError::InvalidContract)?;
        validate_transfer_sha256(&task.request_sha256).map_err(|_| CoreError::InvalidContract)?;
        if task.descriptor.direction != TransferDirection::Upload || task.descriptor.sink.domain != DOMAIN
            || task.progress.state != UnifiedTransferState::Failed
            || task.terminal_reason != Some(CanonicalTransferTerminalReason::DisconnectedExpired)
            || task.revision == 0 || task.disconnected_at_unix_ms.is_none()
            || task.receiver_acceptance.is_some() || task.receipt.is_some() {
            return Err(CoreError::InvalidState);
        }
        let personal_binding=match &task.purpose {
            Some(yichen_transfer::CanonicalTransferPurpose::PersonalAppearance(binding))=>{
                binding.validate_task(&task.descriptor,&task.actor).map_err(|_|CoreError::Conflict)?;Some(binding.clone())},
            _=>None,
        };
        Ok(Self { descriptor: task.descriptor.clone(), actor: task.actor.clone(),
            staging_id: task.staging_id.clone(), request_sha256: task.request_sha256.clone(),personal_binding })
    }
}

/// Native-only observations of this exact local receiver. A short completed
/// HTTP request, ticket, query or another device's liveness is not an input.
pub(crate) enum AppearanceReceiverConnection {
    Disconnected,
    Recovering,
    ManuallyPaused,
    ResumedByUser,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AppearanceRetirementReceipt {
    pub staging_id: String,
    pub retired_at_unix_ms: u64,
}

impl AppearanceCache {
    /// The caller confirmed the original journal's immutable claim first. The
    /// source-wide unique operation is never split into actor-specific stages.
    pub(crate) fn prepare_upload_asset(self: &Arc<Self>, intent: &AppearanceUploadPreparationSource,
        member: &str, version: &str, asset_id: &str, native_device: &str, storage_owner: &str,
        now: u64) -> Result<AppearanceTransferPreparation, CoreError> {
        intent.validate()?;
        if now == 0 || !matches!(&intent.actor, TransferActor::ServerMember { member_id, .. } if member_id == member) {
            return Err(CoreError::Conflict);
        }
        let mut connection = self.open().map_err(map_error)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| CoreError::StorageUnavailable)?;
        let original: Option<(String, String)> = tx.query_row(
            "SELECT staging_id,upload_intent_json FROM unified_asset_staging WHERE scope=?1 AND upload_operation_id=?2",
            params![intent.identity.source_id,intent.identity.idempotency_key], |row| Ok((row.get(0)?,row.get(1)?)))
            .optional().map_err(|_| CoreError::StorageUnavailable)?;
        if let Some((staging_id, encoded)) = original {
            if decode::<AppearanceUploadPreparationSource>(&encoded)? != *intent { return Err(CoreError::Conflict); }
            let stored = stored_preparation(&tx, &staging_id)?;
            check_upload_selection(&stored, intent, member, version, asset_id, native_device, storage_owner)?;
            return Ok(preparation_from_stored(self, staging_id, stored));
        }
        let has_receipt: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM unified_asset_receipts WHERE source_id=?1 AND idempotency_key=?2)",
            params![intent.identity.source_id,intent.identity.idempotency_key], |row| row.get(0)).map_err(|_| CoreError::StorageUnavailable)?;
        if has_receipt { return Err(CoreError::Conflict); }
        let prepared = prepare_asset_in(&tx, self, &intent.identity.source_id, member, version, asset_id,
            native_device, storage_owner, now)?;
        let stored = stored_preparation(&tx, &prepared.staging_id)?;
        check_upload_selection(&stored, intent, member, version, asset_id, native_device, storage_owner)?;
        tx.execute("UPDATE unified_asset_staging SET upload_operation_id=?2,upload_intent_json=?3 WHERE staging_id=?1",
            params![prepared.staging_id,intent.identity.idempotency_key,encode(intent)?]).map_err(|_| CoreError::Conflict)?;
        tx.commit().map_err(|_| CoreError::EffectUncertain)?;
        Ok(prepared)
    }

    pub(crate) fn register_appearance_source_checkpoint(&self, descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext, request_sha256: &str, binding: &AppearancePublishedSourceBinding,
        source: &dyn TransferSource, guard: &dyn AuthorizationGuard, now: u64) -> Result<(), CoreError> {
        binding.validate(descriptor)?;
        context.validate().map_err(|_| CoreError::InvalidContract)?;
        validate_transfer_sha256(request_sha256).map_err(|_| CoreError::InvalidContract)?;
        if context.source_id != descriptor.identity.source_id || now == 0 { return Err(CoreError::Conflict); }
        guard.authorize(context, descriptor, AuthorizationPoint::Enqueue)?;
        let expected = SourceSnapshot { object: descriptor.source.clone(), total_bytes: descriptor.total_bytes };
        if source.describe()? != expected { return Err(CoreError::Conflict); }
        guard.authorize(context, descriptor, AuthorizationPoint::Enqueue)?;
        let mut connection = self.open().map_err(map_error)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| CoreError::StorageUnavailable)?;
        tx.execute("INSERT INTO unified_asset_source_checkpoints(source_id,operation_id,transfer_id,descriptor_json,actor_json,request_sha256,binding_json,created_ms)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT DO NOTHING",
            params![descriptor.identity.source_id,descriptor.identity.idempotency_key,descriptor.identity.transfer_id,
                encode(descriptor)?,encode(&context.actor)?,request_sha256,encode(binding)?,now]).map_err(|_| CoreError::Conflict)?;
        let original = source_checkpoint_in(&tx, descriptor, &context.actor, request_sha256,
            &binding.native_device, &binding.storage_owner)?;
        if original != *binding { return Err(CoreError::Conflict); }
        // No callback reenters PG/A1 while the SQLite write transaction is held.
        tx.commit().map_err(|_| CoreError::EffectUncertain)
    }

    pub(crate) fn lookup_appearance_source_checkpoint(&self, descriptor: &UnifiedTransferDescriptor,
        actor: &TransferActor, request_sha256: &str, native_device: &str, storage_owner: &str)
        -> Result<AppearancePublishedSourceBinding, CoreError> {
        source_checkpoint_in(&self.open().map_err(map_error)?, descriptor, actor, request_sha256, native_device, storage_owner)
    }

    /// Only the already-terminal canonical proof decides a Host stage's
    /// retirement. The Host does not run a competing SQLite task clock.
    pub(crate) fn retire_expired_appearance_upload(&self, evidence: &AppearanceExpiredTaskEvidence,
        native_device: &str, storage_owner: &str, now: u64) -> Result<AppearanceRetirementReceipt, CoreError> {
        if now == 0 { return Err(CoreError::InvalidContract); }
        let mut connection = self.open().map_err(map_error)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| CoreError::StorageUnavailable)?;
        if let Some(binding)=&evidence.personal_binding {
            let (scope,device,owner,descriptor,context,original_binding,request,retired):(String,String,String,String,String,String,String,Option<u64>)=
                tx.query_row("SELECT scope,native_device,storage_owner,descriptor_json,context_json,asset_json,upload_intent_json,retired_ms
                    FROM unified_asset_staging WHERE staging_id=?1",[&evidence.staging_id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,
                        row.get(4)?,row.get(5)?,row.get(6)?,row.get(7)?))).map_err(|_|CoreError::Conflict)?;
            let context:AuthenticatedTransferContext=decode(&context)?;
            if scope!=evidence.descriptor.identity.source_id||device!=native_device||owner!=storage_owner
                ||decode::<UnifiedTransferDescriptor>(&descriptor)?!=evidence.descriptor
                ||context.actor!=evidence.actor||context.source_id!=scope||request!=evidence.request_sha256
                ||decode::<yichen_contracts::PersonalAppearanceTransferBinding>(&original_binding)?!=*binding {return Err(CoreError::Conflict);}
            ensure_no_accepted_effect(&tx,&evidence.staging_id,Some(&evidence.descriptor))?;
            let receipt=retire_stage_in(&tx,&evidence.staging_id,retired,now)?;
            tx.commit().map_err(|_|CoreError::EffectUncertain)?;return Ok(receipt);
        }
        let stored = stored_preparation_metadata(&tx, &evidence.staging_id)?;
        if stored.scope != evidence.descriptor.identity.source_id || stored.native_device != native_device
            || stored.storage_owner != storage_owner || stored.descriptor.as_ref() != Some(&evidence.descriptor)
            || stored.context.as_ref().is_none_or(|context| context.actor != evidence.actor
                || context.source_id != evidence.descriptor.identity.source_id) {
            return Err(CoreError::Conflict);
        }
        if let Some(intent) = upload_intent_in(&tx, &evidence.staging_id)? {
            if intent.identity != evidence.descriptor.identity || intent.actor != evidence.actor
                || intent.request_sha256 != evidence.request_sha256 { return Err(CoreError::Conflict); }
        }
        ensure_no_accepted_effect(&tx, &evidence.staging_id, Some(&evidence.descriptor))?;
        let receipt = retire_stage_in(&tx, &evidence.staging_id, stored.retired_at_unix_ms, now)?;
        tx.commit().map_err(|_| CoreError::EffectUncertain)?;
        Ok(receipt)
    }

    pub(crate) fn observe_appearance_receiver_connection(&self, expected: &AppearanceReceiverIntake,
        native_scope: &str, native_device: &str, storage_owner: &str,
        observation: AppearanceReceiverConnection, now: u64) -> Result<(), CoreError> {
        let mut connection = self.open().map_err(map_error)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| CoreError::StorageUnavailable)?;
        let original = checked_native_intake(&tx, expected, native_scope, native_device, storage_owner)?;
        if original.retired_at_unix_ms.is_some() { return Err(CoreError::Expired); }
        ensure_no_accepted_effect(&tx, &original.staging_id, original.descriptor.as_ref())?;
        let last: u64 = tx.query_row("SELECT coalesce(last_progress_ms,created_ms) FROM unified_asset_receiver_intakes
            WHERE native_scope=?1 AND source_id=?2 AND operation_id=?3",
            params![native_scope,original.source_id,original.operation_id], |row| row.get(0)).map_err(|_| CoreError::StorageUnavailable)?;
        if now < last { return Err(CoreError::Conflict); }
        let update = match observation {
            AppearanceReceiverConnection::Disconnected => "disconnected_ms=coalesce(disconnected_ms,?4)",
            AppearanceReceiverConnection::Recovering => return Ok(()),
            AppearanceReceiverConnection::ManuallyPaused => "manual_pause=1",
            AppearanceReceiverConnection::ResumedByUser => "manual_pause=0",
        };
        // All variants share a fixed statement shape; only this private enum
        // supplies the SQL fragment, never data from a request.
        let sql = format!("UPDATE unified_asset_receiver_intakes SET {update}
            WHERE native_scope=?1 AND source_id=?2 AND operation_id=?3 AND ?4>=0");
        tx.execute(&sql, params![native_scope,original.source_id,original.operation_id,now]).map_err(|_| CoreError::StorageUnavailable)?;
        tx.commit().map_err(|_| CoreError::EffectUncertain)
    }

    /// Persist before sending PrepareReceiverCommit. A lost reply must not make
    /// an original accepted/unknown effect eligible for offline cache expiry.
    pub(crate) fn mark_appearance_receiver_commit_requested(&self, expected: &AppearanceReceiverIntake,
        descriptor: &UnifiedTransferDescriptor, context: &AuthenticatedTransferContext, now: u64) -> Result<(), CoreError> {
        let mut connection = self.open().map_err(map_error)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| CoreError::StorageUnavailable)?;
        let original = checked_native_intake(&tx, expected, &expected.native_scope, &expected.native_device, &expected.storage_owner)?;
        if original.retired_at_unix_ms.is_some() { return Err(CoreError::Expired); }
        if original.descriptor.as_ref() != Some(descriptor) || original.context.as_ref() != Some(context) || now == 0 {
            return Err(CoreError::Conflict);
        }
        stored_preparation(&tx, &original.staging_id)?;
        tx.execute("UPDATE unified_asset_receiver_intakes SET commit_requested_ms=coalesce(commit_requested_ms,?4)
            WHERE native_scope=?1 AND source_id=?2 AND operation_id=?3",
            params![original.native_scope,original.source_id,original.operation_id,now]).map_err(|_| CoreError::StorageUnavailable)?;
        tx.commit().map_err(|_| CoreError::EffectUncertain)
    }

    /// An offline client retires only its original private receiver, based on
    /// that row's continuous loss facts. The source need not be online.
    pub(crate) fn retire_disconnected_appearance_receiver(&self, expected: &AppearanceReceiverIntake,
        native_scope: &str, native_device: &str, storage_owner: &str, now: u64)
        -> Result<AppearanceRetirementReceipt, CoreError> {
        let mut connection = self.open().map_err(map_error)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| CoreError::StorageUnavailable)?;
        let original = checked_native_intake(&tx, expected, native_scope, native_device, storage_owner)?;
        let stored = stored_preparation_metadata(&tx, &original.staging_id)?;
        if stored.native_device != native_device || stored.storage_owner != storage_owner
            || stored.object != original.object || stored.asset != original.asset
            || stored.scope != format!("received:{}", original.source_id)
            || stored.descriptor != original.descriptor || stored.context != original.context {
            return Err(CoreError::Conflict);
        }
        ensure_no_accepted_effect(&tx, &original.staging_id, original.descriptor.as_ref())?;
        if let Some(retired) = original.retired_at_unix_ms {
            if stored.retired_at_unix_ms != Some(retired) { return Err(CoreError::Conflict); }
            return Ok(AppearanceRetirementReceipt { staging_id: original.staging_id, retired_at_unix_ms: retired });
        }
        let (disconnected, manual): (Option<u64>,bool) = tx.query_row("SELECT disconnected_ms,manual_pause
            FROM unified_asset_receiver_intakes WHERE native_scope=?1 AND source_id=?2 AND operation_id=?3",
            params![native_scope,original.source_id,original.operation_id], |row| Ok((row.get(0)?,row.get(1)?))).map_err(|_| CoreError::StorageUnavailable)?;
        if manual || disconnected.is_none_or(|since| now < since.saturating_add(DISCONNECTION_RETENTION_MS)) {
            return Err(CoreError::InvalidState);
        }
        let receipt = retire_stage_in(&tx, &original.staging_id, stored.retired_at_unix_ms, now)?;
        tx.execute("UPDATE unified_asset_receiver_intakes SET retired_ms=?4
            WHERE native_scope=?1 AND source_id=?2 AND operation_id=?3",
            params![native_scope,original.source_id,original.operation_id,receipt.retired_at_unix_ms]).map_err(|_| CoreError::StorageUnavailable)?;
        tx.commit().map_err(|_| CoreError::EffectUncertain)?;
        Ok(receipt)
    }
}

fn check_upload_selection(stored: &StoredPreparation, intent: &AppearanceUploadPreparationSource,
    member: &str, version: &str, asset_id: &str, native_device: &str, storage_owner: &str) -> Result<(), CoreError> {
    if stored.scope != intent.identity.source_id || stored.member != member || stored.version != version
        || stored.asset.asset_id != asset_id || stored.native_device != native_device || stored.storage_owner != storage_owner
        || stored.asset.byte_length != intent.total_bytes || stored.asset.sha256 != intent.expected_sha256 {
        Err(CoreError::Conflict)
    } else { Ok(()) }
}

fn preparation_from_stored(cache: &Arc<AppearanceCache>, staging_id: String, stored: StoredPreparation)
    -> AppearanceTransferPreparation {
    AppearanceTransferPreparation { cache: cache.clone(), staging_id, object: stored.object,
        asset: stored.asset, native_device: stored.native_device, storage_owner: stored.storage_owner }
}

fn upload_intent_in(connection: &Connection, staging: &str) -> Result<Option<AppearanceUploadPreparationSource>, CoreError> {
    let encoded: Option<String> = connection.query_row("SELECT upload_intent_json FROM unified_asset_staging WHERE staging_id=?1",
        [staging], |row| row.get(0)).optional().map_err(|_| CoreError::StorageUnavailable)?.flatten();
    encoded.as_deref().map(decode).transpose()
}

pub(super) fn check_upload_intent(connection: &Connection, staging: &str,
    descriptor: &UnifiedTransferDescriptor, context: &AuthenticatedTransferContext) -> Result<(), CoreError> {
    let Some(intent) = upload_intent_in(connection, staging)? else { return Ok(()); };
    intent.validate()?;
    if descriptor.direction != TransferDirection::Upload || descriptor.identity != intent.identity
        || context.actor != intent.actor || descriptor.source != intent.source || descriptor.total_bytes != intent.total_bytes
        || descriptor.chunk_bytes != intent.chunk_bytes || descriptor.expected_sha256.as_ref() != Some(&intent.expected_sha256) {
        return Err(CoreError::Conflict);
    }
    Ok(())
}

fn source_checkpoint_in(connection: &Connection, descriptor: &UnifiedTransferDescriptor, actor: &TransferActor,
    digest: &str, native_device: &str, storage_owner: &str) -> Result<AppearancePublishedSourceBinding, CoreError> {
    descriptor.validate().map_err(|_| CoreError::InvalidContract)?;
    actor.validate().map_err(|_| CoreError::InvalidContract)?;
    validate_transfer_sha256(digest).map_err(|_| CoreError::InvalidContract)?;
    let raw: Option<(String,String,String,String)> = connection.query_row("SELECT descriptor_json,actor_json,request_sha256,binding_json
        FROM unified_asset_source_checkpoints WHERE source_id=?1 AND operation_id=?2",
        params![descriptor.identity.source_id,descriptor.identity.idempotency_key], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)))
        .optional().map_err(|_| CoreError::StorageUnavailable)?;
    let (original, original_actor, original_digest, binding) = raw.ok_or(CoreError::SourceUnavailable)?;
    let binding: AppearancePublishedSourceBinding = decode(&binding)?;
    binding.validate(descriptor)?;
    if decode::<UnifiedTransferDescriptor>(&original)? != *descriptor || decode::<TransferActor>(&original_actor)? != *actor
        || original_digest != digest || binding.native_device != native_device || binding.storage_owner != storage_owner {
        return Err(CoreError::Conflict);
    }
    Ok(binding)
}

fn checked_native_intake(connection: &Connection, expected: &AppearanceReceiverIntake,
    native_scope: &str, native_device: &str, storage_owner: &str) -> Result<AppearanceReceiverIntake, CoreError> {
    if expected.native_scope != native_scope || expected.native_device != native_device || expected.storage_owner != storage_owner {
        return Err(CoreError::AuthorizationDenied);
    }
    let original = receiver_intake_in(connection, native_scope, &expected.source_id, &expected.operation_id)?.ok_or(CoreError::InvalidState)?;
    if original.native_device != native_device || original.storage_owner != storage_owner || original.staging_id != expected.staging_id
        || original.object != expected.object || original.asset != expected.asset || original.member != expected.member
        || original.version != expected.version || expected.descriptor.as_ref().is_some_and(|old| Some(old) != original.descriptor.as_ref()) {
        return Err(CoreError::Conflict);
    }
    Ok(original)
}

pub(in crate::pixel_ai_appearance_cache) fn ensure_no_accepted_effect(connection: &Connection, staging: &str, descriptor: Option<&UnifiedTransferDescriptor>) -> Result<(), CoreError> {
    let uncertain: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM unified_asset_receiver_intakes
        WHERE staging_id=?1 AND (acceptance_json IS NOT NULL OR commit_requested_ms IS NOT NULL))",
        [staging], |row| row.get(0)).map_err(|_| CoreError::StorageUnavailable)?;
    if uncertain { return Err(CoreError::EffectUncertain); }
    if let Some(descriptor) = descriptor {
        let committed: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM unified_asset_receipts WHERE source_id=?1 AND transfer_id=?2)",
            params![descriptor.identity.source_id,descriptor.identity.transfer_id], |row| row.get(0)).map_err(|_| CoreError::StorageUnavailable)?;
        if committed { return Err(CoreError::InvalidState); }
    }
    Ok(())
}

pub(in crate::pixel_ai_appearance_cache) fn retire_stage_in(connection: &Connection, staging: &str, retired: Option<u64>, now: u64) -> Result<AppearanceRetirementReceipt, CoreError> {
    if let Some(retired) = retired {
        return Ok(AppearanceRetirementReceipt { staging_id: staging.into(), retired_at_unix_ms: retired });
    }
    connection.execute("UPDATE unified_asset_staging SET retired_ms=?2 WHERE staging_id=?1 AND retired_ms IS NULL",
        params![staging,now]).map_err(|_| CoreError::StorageUnavailable)?;
    connection.execute("DELETE FROM unified_asset_chunks WHERE staging_id=?1", [staging]).map_err(|_| CoreError::StorageUnavailable)?;
    Ok(AppearanceRetirementReceipt { staging_id: staging.into(), retired_at_unix_ms: now })
}

pub(super) fn record_receiver_progress(connection: &Connection, staging: &str, now: u64) -> Result<(), CoreError> {
    let later: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM unified_asset_receiver_intakes
        WHERE staging_id=?1 AND coalesce(last_progress_ms,created_ms)>?2)", params![staging,now], |row| row.get(0)).map_err(|_| CoreError::StorageUnavailable)?;
    if later { return Err(CoreError::Conflict); }
    connection.execute("UPDATE unified_asset_receiver_intakes SET disconnected_ms=NULL,last_progress_ms=?2
        WHERE staging_id=?1 AND retired_ms IS NULL", params![staging,now]).map_err(|_| CoreError::StorageUnavailable)?;
    Ok(())
}

