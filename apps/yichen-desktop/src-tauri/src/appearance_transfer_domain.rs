//! Byte-domain staging and receipts for the existing appearance cache. There
//! is no task state/queue here, and committing a blob never activates a manifest.
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::sync::Arc;
use yichen_contracts::{
    AuthenticatedTransferContext, ServerPixelRoomAssetMetadata, TransferActor,
    TransferCommitReceipt, TransferCommitStatus, TransferDirection, TransferObjectRef,
    TransferReceiverCommitAcceptance, UnifiedTransferDescriptor, VerifiedTransferChunk,
};
use yichen_transfer::core::{
    AuthorizationGuard, AuthorizationPoint, CommitRequest, CoreError, SourceSnapshot, TransferSink,
    TransferSource,
};
use yichen_transfer::integrity::sha256;

use super::{AppearanceCache, CACHE_MAX_BYTES, insert_blob, load_manifest, verify_blob};

const DOMAIN: &str = "pixel.appearance";
const MAX_STAGES: u32 = 128;
const MAX_ASSET_BYTES: u64 = 1_400_000;

#[path = "appearance_transfer_lifecycle.rs"]
pub(super) mod lifecycle;
pub(crate) use lifecycle::{AppearanceUploadPreparationSource, AppearancePublishedSourceBinding,
    AppearanceExpiredTaskEvidence, AppearanceReceiverConnection, AppearanceRetirementReceipt};

pub(crate) struct AppearanceTransferPreparation {
    cache: Arc<AppearanceCache>,
    pub staging_id: String,
    pub object: TransferObjectRef,
    pub asset: ServerPixelRoomAssetMetadata,
    native_device: String,
    storage_owner: String,
}

#[derive(Clone)]
pub(crate) struct AppearanceReceiverIntake {
    pub native_scope: String,
    pub source_id: String,
    pub operation_id: String,
    pub member: String,
    pub version: String,
    pub asset: ServerPixelRoomAssetMetadata,
    pub native_device: String,
    pub storage_owner: String,
    pub staging_id: String,
    pub object: TransferObjectRef,
    pub descriptor: Option<UnifiedTransferDescriptor>,
    pub context: Option<AuthenticatedTransferContext>,
    pub acceptance: Option<TransferReceiverCommitAcceptance>,
    pub retired_at_unix_ms: Option<u64>,
}

pub(crate) struct AppearanceTransferSink {
    preparation: AppearanceTransferPreparation,
    descriptor: UnifiedTransferDescriptor,
    context: AuthenticatedTransferContext,
    guard: Arc<dyn AuthorizationGuard + Send + Sync>,
    commit_fence: Option<Arc<dyn AppearanceCommitFence>>,
}

pub(crate) trait AppearanceCommitFence: Send + Sync {
    /// The trusted composition holds its current membership/device fence for
    /// this local blob+receipt effect. The callback cannot reenter authorization.
    fn with_commit(
        &self,
        context: &AuthenticatedTransferContext,
        descriptor: &UnifiedTransferDescriptor,
        effect: &mut dyn FnMut() -> Result<TransferCommitReceipt, CoreError>,
    ) -> Result<TransferCommitReceipt, CoreError>;
}

pub(crate) struct AppearanceBlobSource {
    cache: Arc<AppearanceCache>,
    asset: ServerPixelRoomAssetMetadata,
    object: TransferObjectRef,
}

pub(crate) struct AppearanceReceiptLookup {
    cache: Arc<AppearanceCache>,
    descriptor: UnifiedTransferDescriptor,
    actor: TransferActor,
    storage_owner: String,
    guard: Arc<dyn AuthorizationGuard + Send + Sync>,
}

struct StoredPreparation {
    scope: String,
    member: String,
    version: String,
    asset: ServerPixelRoomAssetMetadata,
    native_device: String,
    storage_owner: String,
    object: TransferObjectRef,
    descriptor: Option<UnifiedTransferDescriptor>,
    context: Option<AuthenticatedTransferContext>,
    retired_at_unix_ms: Option<u64>,
}

impl AppearanceCache {
    pub(crate) fn receiver_intake(
        &self, native_scope: &str, source_id: &str, operation_id: &str,
    ) -> Result<Option<AppearanceReceiverIntake>, CoreError> {
        receiver_intake_in(&self.open().map_err(map_error)?, native_scope, source_id, operation_id)
    }
    pub(crate) fn transfer_asset_binding(
        &self,
        staging_id: &str,
        descriptor: &UnifiedTransferDescriptor,
        actor: &TransferActor,
    ) -> Result<(String, String, String), CoreError> {
        let connection = self.open().map_err(map_error)?;
        let stored = stored_preparation(&connection, staging_id)?;
        if stored.scope != descriptor.identity.source_id
            || stored.descriptor.as_ref() != Some(descriptor)
            || stored.context.as_ref().is_none_or(|context| &context.actor != actor)
        {
            return Err(CoreError::Conflict);
        }
        Ok((stored.member, stored.version, stored.asset.asset_id))
    }
    pub(crate) fn with_published_appearance_version<T>(
        &self,
        workspace: &str,
        member: &str,
        version: &str,
        accept: impl FnOnce() -> Result<T, CoreError>,
    ) -> Result<T, CoreError> {
        let mut connection = self.open().map_err(map_error)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| CoreError::StorageUnavailable)?;
        let current: Option<String> = tx.query_row("SELECT version FROM active WHERE scope=?1 AND member=?2",
            params![workspace, member], |row| row.get(0)).optional().map_err(|_| CoreError::StorageUnavailable)?;
        if current.as_deref() != Some(version) { return Err(CoreError::Conflict); }
        let result = accept()?;
        tx.commit().map_err(|_| CoreError::EffectUncertain)?;
        Ok(result)
    }
    /// Native composition supplies the actual captured target owner/device and
    /// selected manifest. The wire cannot select a database path or native owner.
    pub(crate) fn prepare_transfer_asset(
        self: &Arc<Self>,
        scope: &str,
        member: &str,
        version: &str,
        asset_id: &str,
        native_device: &str,
        storage_owner: &str,
        now: u64,
    ) -> Result<AppearanceTransferPreparation, CoreError> {
        let mut connection = self.open().map_err(map_error)?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| CoreError::StorageUnavailable)?;
        let prepared = prepare_asset_in(&tx, self, scope, member, version, asset_id,
            native_device, storage_owner, now)?;
        tx.commit().map_err(|_| CoreError::StorageUnavailable)?;
        Ok(prepared)
    }

    /// A local physical intake survives loss of the source enqueue ACK. It has
    /// no queue/state machine and cannot substitute a fresh stage on recovery.
    pub(crate) fn prepare_receiver_asset(
        self: &Arc<Self>, native_scope: &str, source_id: &str, operation_id: &str,
        member: &str, version: &str, asset_id: &str, native_device: &str,
        storage_owner: &str, now: u64,
    ) -> Result<AppearanceReceiverIntake, CoreError> {
        yichen_contracts::UnifiedTransferIdentity { protocol_version: 1, source_id: source_id.into(),
            transfer_id: "receiver-intake".into(), idempotency_key: operation_id.into() }
            .validate().map_err(|_| CoreError::InvalidContract)?;
        if native_scope.is_empty() || native_scope.len() > 128 || !native_scope.is_ascii() {
            return Err(CoreError::InvalidContract);
        }
        let mut connection = self.open().map_err(map_error)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| CoreError::StorageUnavailable)?;
        if let Some(intake) = receiver_intake_in(&tx, native_scope, source_id, operation_id)? {
            if intake.member != member || intake.version != version || intake.asset.asset_id != asset_id
                || intake.native_device != native_device || intake.storage_owner != storage_owner {
                return Err(CoreError::Conflict);
            }
            if intake.retired_at_unix_ms.is_some() { return Err(CoreError::Expired); }
            return Ok(intake);
        }
        let count: u32 = tx.query_row("SELECT count(*) FROM unified_asset_receiver_intakes i JOIN unified_asset_staging s ON s.staging_id=i.staging_id WHERE s.retired_ms IS NULL", [], |row| row.get(0))
            .map_err(|_| CoreError::StorageUnavailable)?;
        if count >= MAX_STAGES { return Err(CoreError::LimitExceeded); }
        let preparation = prepare_asset_in(&tx, self, &format!("received:{source_id}"), member, version,
            asset_id, native_device, storage_owner, now)?;
        tx.execute("INSERT INTO unified_asset_receiver_intakes(native_scope,source_id,operation_id,member,version,asset_json,native_device,storage_owner,staging_id,object_json,created_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![native_scope,source_id,operation_id,member,version,encode(&preparation.asset)?,native_device,storage_owner,preparation.staging_id,encode(&preparation.object)?,now])
            .map_err(|_| CoreError::StorageUnavailable)?;
        let intake = receiver_intake_in(&tx, native_scope, source_id, operation_id)?.ok_or(CoreError::StorageUnavailable)?;
        tx.commit().map_err(|_| CoreError::StorageUnavailable)?;
        Ok(intake)
    }

    pub(crate) fn bind_receiver_intake(
        self: &Arc<Self>, intake: &AppearanceReceiverIntake, descriptor: UnifiedTransferDescriptor,
        context: AuthenticatedTransferContext, guard: Arc<dyn AuthorizationGuard + Send + Sync>,
    ) -> Result<AppearanceTransferSink, CoreError> {
        descriptor.validate().map_err(|_| CoreError::InvalidContract)?;
        context.validate().map_err(|_| CoreError::InvalidContract)?;
        if descriptor.identity.source_id != intake.source_id || descriptor.identity.idempotency_key != intake.operation_id
            || descriptor.direction != TransferDirection::Download || descriptor.sink != intake.object
            || descriptor.source.domain != DOMAIN || descriptor.source.version != intake.asset.sha256
            || descriptor.expected_sha256.as_ref() != Some(&intake.asset.sha256) || descriptor.total_bytes != intake.asset.byte_length
            || context.source_id != intake.source_id || descriptor.total_bytes.div_ceil(u64::from(descriptor.chunk_bytes)) > 65_536
            || !matches!(&context.actor, TransferActor::ServerMember { device_id, .. } if *device_id == intake.native_device) {
            return Err(CoreError::Conflict);
        }
        let point = if intake.descriptor.is_some() { AuthorizationPoint::Resume } else { AuthorizationPoint::Enqueue };
        guard.authorize(&context, &descriptor, point)?;
        let mut connection = self.open().map_err(map_error)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| CoreError::StorageUnavailable)?;
        let original = receiver_intake_in(&tx, &intake.native_scope, &intake.source_id, &intake.operation_id)?.ok_or(CoreError::Conflict)?;
        if original.retired_at_unix_ms.is_some() { return Err(CoreError::Expired); }
        if original.staging_id != intake.staging_id || original.descriptor.as_ref().is_some_and(|old| *old != descriptor)
            || original.context.as_ref().is_some_and(|old| old.actor != context.actor || old.source_id != context.source_id)
            || original.acceptance.is_some() {
            return Err(CoreError::Conflict);
        }
        let stored = stored_preparation(&tx, &intake.staging_id)?;
        if stored.native_device != intake.native_device || stored.storage_owner != intake.storage_owner
            || stored.scope != format!("received:{}", intake.source_id) || stored.member != intake.member
            || stored.version != intake.version || stored.asset != intake.asset || stored.object != intake.object
            || stored.descriptor.as_ref().is_some_and(|old| *old != descriptor)
            || stored.context.as_ref().is_some_and(|old| old.actor != context.actor || old.source_id != context.source_id) {
            return Err(CoreError::Conflict);
        }
        tx.execute("UPDATE unified_asset_staging SET descriptor_json=?2,context_json=?3 WHERE staging_id=?1",
            params![intake.staging_id,encode(&descriptor)?,encode(&context)?]).map_err(|_| CoreError::StorageUnavailable)?;
        tx.execute("UPDATE unified_asset_receiver_intakes SET descriptor_json=?4,context_json=?5 WHERE native_scope=?1 AND source_id=?2 AND operation_id=?3",
            params![intake.native_scope,intake.source_id,intake.operation_id,encode(&descriptor)?,encode(&context)?]).map_err(|_| CoreError::StorageUnavailable)?;
        tx.commit().map_err(|_| CoreError::StorageUnavailable)?;
        Ok(AppearanceTransferSink { preparation: AppearanceTransferPreparation { cache: self.clone(), staging_id: intake.staging_id.clone(),
            object: intake.object.clone(), asset: intake.asset.clone(), native_device: intake.native_device.clone(), storage_owner: intake.storage_owner.clone() },
            descriptor, context, guard, commit_fence: None })
    }

    pub(crate) fn record_receiver_acceptance(
        &self, intake: &AppearanceReceiverIntake, acceptance: &TransferReceiverCommitAcceptance,
    ) -> Result<(), CoreError> {
        acceptance.validate().map_err(|_| CoreError::InvalidContract)?;
        let mut connection = self.open().map_err(map_error)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| CoreError::StorageUnavailable)?;
        let original = receiver_intake_in(&tx, &intake.native_scope, &intake.source_id, &intake.operation_id)?.ok_or(CoreError::Conflict)?;
        if original.retired_at_unix_ms.is_some() { return Err(CoreError::Expired); }
        let claims = &acceptance.claims;
        if original.descriptor.as_ref() != Some(&claims.descriptor) || original.context.as_ref() != Some(&claims.context)
            || claims.receiver.preparation_id != original.staging_id || claims.receiver.destination != original.object
            || claims.receiver.device_id != original.native_device || claims.receiver.storage_owner != original.storage_owner
            || original.acceptance.as_ref().is_some_and(|old| old != acceptance) {
            return Err(CoreError::ReceiptMismatch);
        }
        tx.execute("UPDATE unified_asset_receiver_intakes SET acceptance_json=?4 WHERE native_scope=?1 AND source_id=?2 AND operation_id=?3",
            params![intake.native_scope,intake.source_id,intake.operation_id,encode(acceptance)?]).map_err(|_| CoreError::StorageUnavailable)?;
        tx.commit().map_err(|_| CoreError::EffectUncertain)?;
        Ok(())
    }

    /// Blob and receipt are entirely SQLite-local. An immediate transaction
    /// waits out the old writer before deciding whether this original accepted
    /// operation has committed or its still-bound stage can safely continue.
    pub(crate) fn commit_accepted_receiver(
        self: &Arc<Self>, intake: &AppearanceReceiverIntake,
        acceptance: &TransferReceiverCommitAcceptance,
        guard: Arc<dyn AuthorizationGuard + Send + Sync>,
    ) -> Result<TransferCommitReceipt, CoreError> {
        self.record_receiver_acceptance(intake, acceptance)?;
        let claims = &acceptance.claims;
        guard.authorize(&claims.context, &claims.descriptor, AuthorizationPoint::RecoverReceipt)?;
        let mut connection = self.open().map_err(map_error)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| CoreError::EffectUncertain)?;
        if let Some(receipt) = asset_receipt_in(&tx, &claims.descriptor, &claims.context, &intake.storage_owner)? {
            return Ok(receipt);
        }
        let original = receiver_intake_in(&tx, &intake.native_scope, &intake.source_id, &intake.operation_id)?.ok_or(CoreError::Conflict)?;
        if original.acceptance.as_ref() != Some(acceptance) { return Err(CoreError::Conflict); }
        let stored = stored_preparation(&tx, &original.staging_id)?;
        if stored.descriptor.as_ref() != Some(&claims.descriptor) || stored.context.as_ref() != Some(&claims.context)
            || stored.object != original.object || stored.native_device != original.native_device
            || stored.storage_owner != original.storage_owner || stored.asset != original.asset {
            return Err(CoreError::Conflict);
        }
        guard.authorize(&claims.context, &claims.descriptor, AuthorizationPoint::Commit)?;
        let sink = AppearanceTransferSink { preparation: AppearanceTransferPreparation { cache: self.clone(),
            staging_id: original.staging_id, object: original.object, asset: original.asset,
            native_device: original.native_device, storage_owner: original.storage_owner },
            descriptor: claims.descriptor.clone(), context: claims.context.clone(), guard: guard.clone(), commit_fence: None };
        let receipt = sink.commit_blob_in(&tx, &CommitRequest { descriptor: &claims.descriptor, staging_id: &intake.staging_id,
            sha256: &claims.sha256 }, &claims.context, Some(guard.as_ref()), true)?;
        tx.commit().map_err(|_| CoreError::EffectUncertain)?;
        Ok(receipt)
    }
    pub(crate) fn transfer_blob_source(
        self: &Arc<Self>,
        asset: &ServerPixelRoomAssetMetadata,
        object: TransferObjectRef,
    ) -> Result<AppearanceBlobSource, CoreError> {
        if object.domain != DOMAIN
            || object.version != asset.sha256
            || asset.byte_length > MAX_ASSET_BYTES
        {
            return Err(CoreError::Conflict);
        }
        object.validate().map_err(|_| CoreError::InvalidContract)?;
        let source = AppearanceBlobSource {
            cache: Arc::clone(self),
            asset: asset.clone(),
            object,
        };
        source.describe()?;
        Ok(source)
    }
    pub(crate) fn resume_transfer_asset(
        self: &Arc<Self>,
        staging_id: &str,
        descriptor: UnifiedTransferDescriptor,
        context: AuthenticatedTransferContext,
        actual_native_device: &str,
        actual_storage_owner: &str,
        guard: Arc<dyn AuthorizationGuard + Send + Sync>,
    ) -> Result<AppearanceTransferSink, CoreError> {
        let connection = self.open().map_err(map_error)?;
        let stored = stored_preparation(&connection, staging_id)?;
        if stored.native_device != actual_native_device
            || stored.storage_owner != actual_storage_owner
            || stored.descriptor.as_ref() != Some(&descriptor)
            || stored
                .context
                .as_ref()
                .is_none_or(|old| old.actor != context.actor || old.source_id != context.source_id)
        {
            return Err(CoreError::Conflict);
        }
        AppearanceTransferPreparation {
            cache: Arc::clone(self),
            staging_id: staging_id.into(),
            object: stored.object,
            asset: stored.asset,
            native_device: stored.native_device,
            storage_owner: stored.storage_owner,
        }
        .bind_at(descriptor, context, guard, AuthorizationPoint::Resume)
    }
    pub(crate) fn transfer_receipt_lookup(
        self: &Arc<Self>,
        descriptor: UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
        actual_storage_owner: &str,
        guard: Arc<dyn AuthorizationGuard + Send + Sync>,
    ) -> Result<AppearanceReceiptLookup, CoreError> {
        descriptor
            .validate()
            .map_err(|_| CoreError::InvalidContract)?;
        context.validate().map_err(|_| CoreError::InvalidContract)?;
        if descriptor.sink.domain != DOMAIN || descriptor.identity.source_id != context.source_id {
            return Err(CoreError::Conflict);
        }
        guard.authorize(context, &descriptor, AuthorizationPoint::RecoverReceipt)?;
        Ok(AppearanceReceiptLookup {
            cache: Arc::clone(self),
            descriptor,
            actor: context.actor.clone(),
            storage_owner: actual_storage_owner.into(),
            guard,
        })
    }
    /// Receipt-only access intentionally does not open staging. The caller
    /// checks actual native scope and current source qualification separately.
    pub(crate) fn lookup_transfer_asset_receipt(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
        actual_storage_owner: &str,
    ) -> Result<Option<TransferCommitReceipt>, CoreError> {
        context.validate().map_err(|_| CoreError::InvalidContract)?;
        if context.source_id != descriptor.identity.source_id {
            return Err(CoreError::Conflict);
        }
        let connection = self.open().map_err(map_error)?;
        asset_receipt_in(&connection, descriptor, context, actual_storage_owner)
    }
}

fn asset_receipt_in(connection: &Connection, descriptor: &UnifiedTransferDescriptor,
    context: &AuthenticatedTransferContext, actual_storage_owner: &str) -> Result<Option<TransferCommitReceipt>, CoreError> {
        let row: Option<(String,String,String,String)> = connection.query_row("SELECT descriptor_json,actor_json,storage_owner,receipt_json FROM unified_asset_receipts WHERE source_id=?1 AND transfer_id=?2",
            params![descriptor.identity.source_id,descriptor.identity.transfer_id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).optional().map_err(|_| CoreError::StorageUnavailable)?;
        let Some((original, actor, owner, receipt)) = row else {
            return Ok(None);
        };
        if decode::<UnifiedTransferDescriptor>(&original)? != *descriptor
            || decode::<TransferActor>(&actor)? != context.actor
            || owner != actual_storage_owner
        {
            return Err(CoreError::ReceiptMismatch);
        }
        let receipt: TransferCommitReceipt = decode(&receipt)?;
        receipt.validate().map_err(|_| CoreError::ReceiptMismatch)?;
        if receipt.identity != descriptor.identity
            || receipt.actor != context.actor
            || receipt.storage_owner != actual_storage_owner
            || receipt.object != descriptor.sink
            || receipt.size_bytes != descriptor.total_bytes
            || descriptor.expected_sha256.as_ref() != Some(&receipt.sha256)
            || receipt.status != TransferCommitStatus::Committed
        {
            return Err(CoreError::ReceiptMismatch);
        }
        Ok(Some(receipt))
}

fn actor_device(actor: &TransferActor) -> &str {
    match actor {
        TransferActor::LocalCaller { device_id, .. } | TransferActor::ServerMember { device_id, .. }
            | TransferActor::TrustedDevice { device_id, .. } => device_id,
    }
}

fn prepare_asset_in(
    connection: &Connection, cache: &Arc<AppearanceCache>, scope: &str, member: &str,
    version: &str, asset_id: &str, native_device: &str, storage_owner: &str, now: u64,
) -> Result<AppearanceTransferPreparation, CoreError> {
    let manifest = load_manifest(connection, scope, member, version).map_err(map_error)?;
    let asset = manifest.asset(asset_id).map_err(map_error)?.clone();
    if asset.byte_length > MAX_ASSET_BYTES { return Err(CoreError::LimitExceeded); }
    let count: u32 = connection.query_row("SELECT count(*) FROM unified_asset_staging WHERE retired_ms IS NULL", [], |row| row.get(0))
        .map_err(|_| CoreError::StorageUnavailable)?;
    if count >= MAX_STAGES { return Err(CoreError::LimitExceeded); }
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|_| CoreError::StorageUnavailable)?;
    let id: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let object = TransferObjectRef { domain: DOMAIN.into(), object_id: format!("asset-stage-{id}"),
        version: asset.sha256.clone(), binding_generation: 1 };
    object.validate().map_err(|_| CoreError::InvalidContract)?;
    TransferActor::LocalCaller { caller_id: storage_owner.into(), device_id: native_device.into() }
        .validate().map_err(|_| CoreError::InvalidContract)?;
    connection.execute("INSERT INTO unified_asset_staging (staging_id,scope,member,version,asset_json,native_device,storage_owner,object_json,created_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![id,scope,member,version,encode(&asset)?,native_device,storage_owner,encode(&object)?,now])
        .map_err(|_| CoreError::StorageUnavailable)?;
    Ok(AppearanceTransferPreparation { cache: Arc::clone(cache), staging_id: id, object, asset,
        native_device: native_device.into(), storage_owner: storage_owner.into() })
}

fn receiver_intake_in(
    connection: &Connection, native_scope: &str, source_id: &str, operation_id: &str,
) -> Result<Option<AppearanceReceiverIntake>, CoreError> {
    let raw: Option<(String,String,String,String,String,String,String,Option<String>,Option<String>,Option<String>,Option<u64>)> = connection.query_row(
        "SELECT member,version,asset_json,native_device,storage_owner,staging_id,object_json,descriptor_json,context_json,acceptance_json,retired_ms FROM unified_asset_receiver_intakes WHERE native_scope=?1 AND source_id=?2 AND operation_id=?3",
        params![native_scope,source_id,operation_id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?,row.get(7)?,row.get(8)?,row.get(9)?,row.get(10)?)))
        .optional().map_err(|_| CoreError::StorageUnavailable)?;
    let Some((member,version,asset,native_device,storage_owner,staging_id,object,descriptor,context,acceptance,retired_at_unix_ms)) = raw else { return Ok(None); };
    let asset: ServerPixelRoomAssetMetadata = decode(&asset)?;
    let object: TransferObjectRef = decode(&object)?;
    asset.validate().map_err(|_| CoreError::InvalidContract)?;
    object.validate().map_err(|_| CoreError::InvalidContract)?;
    let descriptor: Option<UnifiedTransferDescriptor> = descriptor.as_deref().map(decode).transpose()?;
    let context: Option<AuthenticatedTransferContext> = context.as_deref().map(decode).transpose()?;
    let acceptance: Option<TransferReceiverCommitAcceptance> = acceptance.as_deref().map(decode).transpose()?;
    if object.domain != DOMAIN || object.version != asset.sha256 || asset.byte_length > MAX_ASSET_BYTES
        || descriptor.is_some() != context.is_some() || acceptance.is_some() && descriptor.is_none() {
        return Err(CoreError::InvalidContract);
    }
    if let (Some(descriptor),Some(context)) = (&descriptor,&context) {
        descriptor.validate().map_err(|_| CoreError::InvalidContract)?;
        context.validate().map_err(|_| CoreError::InvalidContract)?;
        if descriptor.identity.source_id != source_id || descriptor.identity.idempotency_key != operation_id
            || descriptor.direction != TransferDirection::Download || descriptor.sink != object
            || descriptor.total_bytes != asset.byte_length || descriptor.expected_sha256.as_ref() != Some(&asset.sha256)
            || context.source_id != source_id || actor_device(&context.actor) != native_device {
            return Err(CoreError::Conflict);
        }
    }
    if let Some(acceptance) = &acceptance {
        acceptance.validate().map_err(|_| CoreError::InvalidContract)?;
        if Some(&acceptance.claims.descriptor) != descriptor.as_ref() || Some(&acceptance.claims.context) != context.as_ref()
            || acceptance.claims.receiver.preparation_id != staging_id || acceptance.claims.receiver.destination != object
            || acceptance.claims.receiver.storage_owner != storage_owner || acceptance.claims.receiver.device_id != native_device {
            return Err(CoreError::ReceiptMismatch);
        }
    }
    Ok(Some(AppearanceReceiverIntake { native_scope: native_scope.into(), source_id: source_id.into(), operation_id: operation_id.into(),
        member, version, asset, native_device, storage_owner, staging_id, object, descriptor, context, acceptance, retired_at_unix_ms }))
}

impl AppearanceTransferPreparation {
    pub(crate) fn bind(
        self,
        descriptor: UnifiedTransferDescriptor,
        context: AuthenticatedTransferContext,
        guard: Arc<dyn AuthorizationGuard + Send + Sync>,
    ) -> Result<AppearanceTransferSink, CoreError> {
        self.bind_at(descriptor, context, guard, AuthorizationPoint::Enqueue)
    }
    fn bind_at(
        self,
        descriptor: UnifiedTransferDescriptor,
        context: AuthenticatedTransferContext,
        guard: Arc<dyn AuthorizationGuard + Send + Sync>,
        point: AuthorizationPoint,
    ) -> Result<AppearanceTransferSink, CoreError> {
        descriptor
            .validate()
            .map_err(|_| CoreError::InvalidContract)?;
        context.validate().map_err(|_| CoreError::InvalidContract)?;
        if descriptor.sink != self.object
            || descriptor.total_bytes != self.asset.byte_length
            || descriptor.expected_sha256.as_ref() != Some(&self.asset.sha256)
            || context.source_id != descriptor.identity.source_id
            || descriptor
                .total_bytes
                .div_ceil(u64::from(descriptor.chunk_bytes))
                > 65_536
            || !matches!(
                descriptor.direction,
                TransferDirection::Upload | TransferDirection::Download
            )
            || descriptor.direction == TransferDirection::Download
                && !matches!(&context.actor, TransferActor::ServerMember { device_id, .. } if *device_id == self.native_device)
        {
            return Err(CoreError::Conflict);
        }
        guard.authorize(&context, &descriptor, point)?;
        let mut connection = self.cache.open().map_err(map_error)?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| CoreError::StorageUnavailable)?;
        let existing = stored_preparation(&tx, &self.staging_id)?;
        if existing.asset != self.asset
            || existing.object != self.object
            || existing.native_device != self.native_device
            || existing.storage_owner != self.storage_owner
        {
            return Err(CoreError::Conflict);
        }
        if let Some(original) = &existing.descriptor {
            if *original != descriptor {
                return Err(CoreError::Conflict);
            }
            let old = existing
                .context
                .as_ref()
                .ok_or(CoreError::InvalidContract)?;
            if old.actor != context.actor || old.source_id != context.source_id {
                return Err(CoreError::Conflict);
            }
        }
        guard.authorize(&context, &descriptor, point)?;
        lifecycle::check_upload_intent(&tx, &self.staging_id, &descriptor, &context)?;
        tx.execute("UPDATE unified_asset_staging SET descriptor_json=?2,context_json=?3 WHERE staging_id=?1", params![self.staging_id,encode(&descriptor)?,encode(&context)?]).map_err(|_| CoreError::StorageUnavailable)?;
        tx.commit().map_err(|_| CoreError::StorageUnavailable)?;
        Ok(AppearanceTransferSink {
            preparation: self,
            descriptor,
            context,
            guard,
            commit_fence: None,
        })
    }
}
impl AppearanceTransferSink {
    /// Production callers must install the exact captured native/domain fence.
    /// Legacy local/test ports remain separate and do not gain shared authority.
    pub(crate) fn with_commit_fence(mut self, fence: Arc<dyn AppearanceCommitFence>) -> Self {
        self.commit_fence = Some(fence);
        self
    }

    fn commit_blob(
        &self,
        request: &CommitRequest<'_>,
        context: &AuthenticatedTransferContext,
        legacy_guard: Option<&dyn AuthorizationGuard>,
    ) -> Result<TransferCommitReceipt, CoreError> {
        let mut connection = self.preparation.cache.open().map_err(map_error)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| CoreError::StorageUnavailable)?;
        let receipt = self.commit_blob_in(&tx, request, context, legacy_guard, false)?;
        tx.commit().map_err(|_| CoreError::EffectUncertain)?;
        Ok(receipt)
    }

    fn commit_blob_in(&self, tx: &rusqlite::Transaction<'_>, request: &CommitRequest<'_>,
        context: &AuthenticatedTransferContext, legacy_guard: Option<&dyn AuthorizationGuard>,
        authenticated: bool) -> Result<TransferCommitReceipt, CoreError> {
        self.check_row(&tx)?;
        if let Some(guard) = legacy_guard {
            guard.authorize(context, request.descriptor, AuthorizationPoint::Commit)?;
            self.guard.authorize(context, request.descriptor, AuthorizationPoint::Commit)?;
        }
        let mut bytes = Vec::with_capacity(self.preparation.asset.byte_length as usize);
        {
            let mut statement = tx.prepare("SELECT offset,bytes,authenticated_sha256 FROM unified_asset_chunks WHERE staging_id=?1 ORDER BY offset")
                .map_err(|_| CoreError::StorageUnavailable)?;
            let rows = statement.query_map([request.staging_id], |row| {
                Ok((row.get::<_, u64>(0)?, row.get::<_, Vec<u8>>(1)?, row.get::<_, Option<String>>(2)?))
            }).map_err(|_| CoreError::StorageUnavailable)?;
            for row in rows {
                let (offset, chunk, evidence) = row.map_err(|_| CoreError::StorageUnavailable)?;
                if offset != bytes.len() as u64
                    || bytes.len() + chunk.len() > self.preparation.asset.byte_length as usize
                { return Err(CoreError::Integrity); }
                if authenticated && (request.descriptor.chunk_length(offset).ok() != Some(chunk.len() as u32)
                    || evidence.as_deref() != Some(sha256(&chunk).as_str())) {
                    return Err(CoreError::Integrity);
                }
                bytes.extend(chunk);
            }
        }
        verify_blob(&self.preparation.asset, &bytes).map_err(map_error)?;
        let receipt = TransferCommitReceipt {
            identity: request.descriptor.identity.clone(),
            status: TransferCommitStatus::Committed,
            object: self.preparation.object.clone(),
            storage_owner: self.preparation.storage_owner.clone(),
            actor: context.actor.clone(),
            size_bytes: bytes.len() as u64,
            sha256: request.sha256.into(),
            receipt_id: format!("appearance-{}", self.preparation.staging_id),
        };
        receipt.validate().map_err(|_| CoreError::ReceiptMismatch)?;
        // Blob and receipt are one effect; this never activates a manifest.
        insert_blob(&tx, &self.preparation.asset, &bytes).map_err(map_error)?;
        tx.execute("INSERT INTO unified_asset_receipts VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![receipt.identity.source_id, receipt.identity.transfer_id,
                receipt.identity.idempotency_key, encode(request.descriptor)?,
                encode(&context.actor)?, receipt.storage_owner, encode(&receipt)?])
            .map_err(|_| CoreError::Conflict)?;
        tx.execute("DELETE FROM unified_asset_chunks WHERE staging_id=?1", [request.staging_id])
            .map_err(|_| CoreError::StorageUnavailable)?;
        tx.execute("DELETE FROM unified_asset_staging WHERE staging_id=?1", [request.staging_id])
            .map_err(|_| CoreError::StorageUnavailable)?;
        Ok(receipt)
    }
    fn check(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        staging: &str,
        point: AuthorizationPoint,
    ) -> Result<(), CoreError> {
        if self.descriptor != *descriptor || self.preparation.staging_id != staging {
            return Err(CoreError::Conflict);
        }
        self.guard.authorize(&self.context, descriptor, point)?;
        let connection = self.preparation.cache.open().map_err(map_error)?;
        self.check_row(&connection)
    }
    fn check_row(&self, connection: &Connection) -> Result<(), CoreError> {
        let stored = stored_preparation(connection, &self.preparation.staging_id)?;
        if stored.descriptor.as_ref() != Some(&self.descriptor)
            || stored.context.as_ref() != Some(&self.context)
            || stored.asset != self.preparation.asset
            || stored.object != self.preparation.object
            || stored.native_device != self.preparation.native_device
            || stored.storage_owner != self.preparation.storage_owner
        {
            return Err(CoreError::Conflict);
        }
        let manifest = load_manifest(connection, &stored.scope, &stored.member, &stored.version).map_err(map_error)?;
        if manifest.asset(&self.preparation.asset.asset_id).map_err(map_error)? != &self.preparation.asset {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    /// Called only after the trusted H2 adapter compared the authenticated
    /// source response digest. An ordinary staging length is not proof.
    pub(crate) fn record_authenticated_chunk(
        &self,
        chunk: &VerifiedTransferChunk,
    ) -> Result<(), CoreError> {
        self.record_authenticated_chunk_with_clock(chunk, || {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| CoreError::StorageUnavailable)?.as_millis();
            u64::try_from(now).map_err(|_| CoreError::StorageUnavailable)
        })
    }

    #[cfg(test)]
    fn record_authenticated_chunk_at(&self, chunk: &VerifiedTransferChunk, now: u64) -> Result<(), CoreError> {
        self.record_authenticated_chunk_with_clock(chunk, || Ok(now))
    }

    fn record_authenticated_chunk_with_clock(&self, chunk: &VerifiedTransferChunk,
        clock: impl FnOnce() -> Result<u64, CoreError>) -> Result<(), CoreError> {
        self.check(
            &self.descriptor,
            &self.preparation.staging_id,
            AuthorizationPoint::WriteStaging,
        )?;
        if self
            .descriptor
            .chunk_length(chunk.offset)
            .map_err(|_| CoreError::InvalidContract)?
            != chunk.length
        {
            return Err(CoreError::Conflict);
        }
        yichen_contracts::validate_transfer_sha256(&chunk.sha256)
            .map_err(|_| CoreError::InvalidContract)?;
        let mut connection = self.preparation.cache.open().map_err(map_error)?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| CoreError::StorageUnavailable)?;
        self.check_row(&tx)?;
        let (bytes, authenticated): (Vec<u8>,Option<String>) = tx.query_row("SELECT bytes,authenticated_sha256 FROM unified_asset_chunks WHERE staging_id=?1 AND offset=?2", params![self.preparation.staging_id,chunk.offset], |row| Ok((row.get(0)?,row.get(1)?))).map_err(|_| CoreError::StorageUnavailable)?;
        if bytes.len() != chunk.length as usize
            || sha256(&bytes) != chunk.sha256
            || authenticated
                .as_ref()
                .is_some_and(|old| old != &chunk.sha256)
        {
            return Err(CoreError::Integrity);
        }
        self.guard.authorize(
            &self.context,
            &self.descriptor,
            AuthorizationPoint::WriteStaging,
        )?;
        tx.execute("UPDATE unified_asset_chunks SET authenticated_sha256=?3 WHERE staging_id=?1 AND offset=?2", params![self.preparation.staging_id,chunk.offset,chunk.sha256]).map_err(|_| CoreError::StorageUnavailable)?;
        // Only authenticated, actually stored bytes are local receiver progress.
        lifecycle::record_receiver_progress(&tx, &self.preparation.staging_id, clock()?)?;
        tx.commit().map_err(|_| CoreError::StorageUnavailable)
    }
    fn read_chunk_at(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        staging: &str,
        offset: u64,
        length: u32,
        point: AuthorizationPoint,
    ) -> Result<Vec<u8>, CoreError> {
        self.check(descriptor, staging, point)?;
        if descriptor
            .chunk_length(offset)
            .map_err(|_| CoreError::InvalidContract)?
            != length
        {
            return Err(CoreError::Conflict);
        }
        let mut connection = self.preparation.cache.open().map_err(map_error)?;
        let tx = connection
            .transaction()
            .map_err(|_| CoreError::StorageUnavailable)?;
        self.check_row(&tx)?;
        let bytes: Vec<u8> = tx
            .query_row(
                "SELECT bytes FROM unified_asset_chunks WHERE staging_id=?1 AND offset=?2",
                params![staging, offset],
                |row| row.get(0),
            )
            .map_err(|_| CoreError::StorageUnavailable)?;
        if bytes.len() != length as usize {
            return Err(CoreError::Integrity);
        }
        self.guard.authorize(&self.context, descriptor, point)?;
        Ok(bytes)
    }
    pub(crate) fn authenticated_chunks(
        &self,
        after: Option<u64>,
        page_size: u32,
    ) -> Result<Vec<VerifiedTransferChunk>, CoreError> {
        if page_size == 0 || page_size > 256 {
            return Err(CoreError::LimitExceeded);
        }
        self.check(
            &self.descriptor,
            &self.preparation.staging_id,
            AuthorizationPoint::Resume,
        )?;
        let mut connection = self.preparation.cache.open().map_err(map_error)?;
        let tx = connection
            .transaction()
            .map_err(|_| CoreError::StorageUnavailable)?;
        self.check_row(&tx)?;
        let mut statement = tx.prepare("SELECT offset,length,authenticated_sha256 FROM unified_asset_chunks WHERE staging_id=?1 AND (?2 IS NULL OR offset>?2) AND authenticated_sha256 IS NOT NULL ORDER BY offset LIMIT ?3").map_err(|_| CoreError::StorageUnavailable)?;
        let chunks = statement
            .query_map(
                params![self.preparation.staging_id, after, page_size],
                |row| {
                    Ok(VerifiedTransferChunk {
                        offset: row.get(0)?,
                        length: row.get(1)?,
                        sha256: row.get(2)?,
                    })
                },
            )
            .map_err(|_| CoreError::StorageUnavailable)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| CoreError::StorageUnavailable)?;
        self.guard
            .authorize(&self.context, &self.descriptor, AuthorizationPoint::Resume)?;
        Ok(chunks)
    }
}
impl TransferSource for AppearanceBlobSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        let connection = self.cache.open().map_err(map_error)?;
        let length: Option<u64> = connection
            .query_row(
                "SELECT length(bytes) FROM blobs WHERE digest=?1",
                [&self.asset.sha256],
                |row| row.get(0),
            )
            .optional()
            .map_err(|_| CoreError::StorageUnavailable)?;
        if length != Some(self.asset.byte_length) {
            return Err(CoreError::SourceUnavailable);
        }
        Ok(SourceSnapshot {
            object: self.object.clone(),
            total_bytes: self.asset.byte_length,
        })
    }
    fn read_chunk(
        &mut self,
        object: &TransferObjectRef,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        if *object != self.object
            || length == 0
            || length > 1_048_576
            || offset
                .checked_add(u64::from(length))
                .is_none_or(|end| end > self.asset.byte_length)
        {
            return Err(CoreError::Conflict);
        }
        self.describe()?;
        let bytes: Vec<u8> = self
            .cache
            .open()
            .map_err(map_error)?
            .query_row(
                "SELECT substr(bytes,?2,?3) FROM blobs WHERE digest=?1",
                params![self.asset.sha256, offset + 1, length],
                |row| row.get(0),
            )
            .map_err(|_| CoreError::StorageUnavailable)?;
        if bytes.len() != length as usize {
            return Err(CoreError::Integrity);
        }
        Ok(bytes)
    }
}
impl TransferSink for AppearanceTransferSink {
    fn expected_storage_owner(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<String, CoreError> {
        if *descriptor != self.descriptor
            || context.actor != self.context.actor
            || context.source_id != self.context.source_id
        {
            return Err(CoreError::Conflict);
        }
        self.guard
            .authorize(context, descriptor, AuthorizationPoint::RecoverReceipt)?;
        Ok(self.preparation.storage_owner.clone())
    }
    fn write_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging: &str,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), CoreError> {
        self.check(descriptor, staging, AuthorizationPoint::WriteStaging)?;
        let length = descriptor
            .chunk_length(offset)
            .map_err(|_| CoreError::InvalidContract)?;
        if bytes.len() != length as usize {
            return Err(CoreError::Integrity);
        }
        let mut connection = self.preparation.cache.open().map_err(map_error)?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| CoreError::StorageUnavailable)?;
        self.check_row(&tx)?;
        self.guard
            .authorize(&self.context, descriptor, AuthorizationPoint::WriteStaging)?;
        let old: Option<Vec<u8>> = tx
            .query_row(
                "SELECT bytes FROM unified_asset_chunks WHERE staging_id=?1 AND offset=?2",
                params![staging, offset],
                |row| row.get(0),
            )
            .optional()
            .map_err(|_| CoreError::StorageUnavailable)?;
        if let Some(old) = old {
            if old != bytes {
                return Err(CoreError::Conflict);
            }
        } else {
            let used: u64 = tx.query_row("SELECT (SELECT coalesce(sum(length(bytes)),0) FROM blobs)+(SELECT coalesce(sum(length(bytes)),0) FROM unified_asset_chunks)+(SELECT coalesce(sum(length(bytes)),0) FROM blob_parts)", [], |row| row.get(0)).map_err(|_| CoreError::StorageUnavailable)?;
            if used
                .checked_add(bytes.len() as u64)
                .is_none_or(|size| size > CACHE_MAX_BYTES)
            {
                return Err(CoreError::LimitExceeded);
            }
            self.guard
                .authorize(&self.context, descriptor, AuthorizationPoint::WriteStaging)?;
            tx.execute("INSERT INTO unified_asset_chunks(staging_id,offset,length,sha256,bytes) VALUES(?1,?2,?3,?4,?5)", params![staging,offset,length,sha256(bytes),bytes]).map_err(|_| CoreError::StorageUnavailable)?;
        }
        tx.commit().map_err(|_| CoreError::StorageUnavailable)
    }
    fn read_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging: &str,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        self.read_chunk_at(descriptor, staging, offset, length, AuthorizationPoint::Verify)
    }
    fn read_resume_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging: &str,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        self.read_chunk_at(descriptor, staging, offset, length, AuthorizationPoint::Resume)
    }
    fn qualify_resume(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        staging: &str,
        context: &AuthenticatedTransferContext,
    ) -> Result<(), CoreError> {
        if context != &self.context {
            return Err(CoreError::Conflict);
        }
        self.check(descriptor, staging, AuthorizationPoint::Resume)?;
        self.guard.authorize(context, descriptor, AuthorizationPoint::Resume)
    }
    fn qualify_current_write(&self, descriptor: &UnifiedTransferDescriptor, staging: &str,
        context: &AuthenticatedTransferContext) -> Result<(), CoreError> {
        if context != &self.context { return Err(CoreError::Conflict); }
        self.check(descriptor, staging, AuthorizationPoint::WriteStaging)?;
        self.guard.authorize(context, descriptor, AuthorizationPoint::WriteStaging)
    }
    fn commit(
        &mut self,
        request: CommitRequest<'_>,
        context: &AuthenticatedTransferContext,
        guard: &dyn AuthorizationGuard,
    ) -> Result<TransferCommitReceipt, CoreError> {
        self.check(
            request.descriptor,
            request.staging_id,
            AuthorizationPoint::Commit,
        )?;
        if context != &self.context || request.sha256 != self.preparation.asset.sha256 {
            return Err(CoreError::Conflict);
        }
        if let Some(fence) = &self.commit_fence {
            let mut called = false;
            fence.with_commit(context, request.descriptor, &mut || {
                if std::mem::replace(&mut called, true) { return Err(CoreError::InvalidState); }
                self.commit_blob(&request, context, None)
            })
        } else {
            self.commit_blob(&request, context, Some(guard))
        }
    }
    fn lookup_receipt(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<Option<TransferCommitReceipt>, CoreError> {
        if descriptor != &self.descriptor
            || context.actor != self.context.actor
            || context.source_id != self.context.source_id
        {
            return Err(CoreError::Conflict);
        }
        self.guard
            .authorize(context, descriptor, AuthorizationPoint::RecoverReceipt)?;
        self.preparation.cache.lookup_transfer_asset_receipt(
            descriptor,
            context,
            &self.preparation.storage_owner,
        )
    }
}
impl TransferSink for AppearanceReceiptLookup {
    fn expected_storage_owner(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<String, CoreError> {
        if descriptor != &self.descriptor
            || context.actor != self.actor
            || context.source_id != descriptor.identity.source_id
        {
            return Err(CoreError::Conflict);
        }
        self.guard
            .authorize(context, descriptor, AuthorizationPoint::RecoverReceipt)?;
        Ok(self.storage_owner.clone())
    }
    fn write_chunk(
        &mut self,
        _: &UnifiedTransferDescriptor,
        _: &str,
        _: u64,
        _: &[u8],
    ) -> Result<(), CoreError> {
        Err(CoreError::InvalidState)
    }
    fn read_chunk(
        &mut self,
        _: &UnifiedTransferDescriptor,
        _: &str,
        _: u64,
        _: u32,
    ) -> Result<Vec<u8>, CoreError> {
        Err(CoreError::InvalidState)
    }
    fn commit(
        &mut self,
        _: CommitRequest<'_>,
        _: &AuthenticatedTransferContext,
        _: &dyn AuthorizationGuard,
    ) -> Result<TransferCommitReceipt, CoreError> {
        Err(CoreError::InvalidState)
    }
    fn lookup_receipt(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<Option<TransferCommitReceipt>, CoreError> {
        self.expected_storage_owner(descriptor, context)?;
        self.cache
            .lookup_transfer_asset_receipt(descriptor, context, &self.storage_owner)
    }
}
fn stored_preparation(
    connection: &Connection,
    staging_id: &str,
) -> Result<StoredPreparation, CoreError> {
    let stored = stored_preparation_metadata(connection, staging_id)?;
    if stored.retired_at_unix_ms.is_some() { return Err(CoreError::Expired); }
    Ok(stored)
}
fn stored_preparation_metadata(connection: &Connection, staging_id: &str) -> Result<StoredPreparation, CoreError> {
    let row: Option<(String,String,String,String,Option<String>,Option<String>,String,String,String,Option<u64>)> = connection.query_row(
        "SELECT asset_json,native_device,storage_owner,object_json,descriptor_json,context_json,scope,member,version,retired_ms FROM unified_asset_staging WHERE staging_id=?1",
        [staging_id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?,row.get(7)?,row.get(8)?,row.get(9)?)),
    ).optional().map_err(|_| CoreError::StorageUnavailable)?;
    let Some((asset, native_device, storage_owner, object, descriptor, context, scope, member, version, retired_at_unix_ms)) = row else {
        return Err(CoreError::InvalidState);
    };
    let asset: ServerPixelRoomAssetMetadata = decode(&asset)?;
    asset.validate().map_err(|_| CoreError::InvalidContract)?;
    let object: TransferObjectRef = decode(&object)?;
    object.validate().map_err(|_| CoreError::InvalidContract)?;
    if asset.byte_length > MAX_ASSET_BYTES
        || object.domain != DOMAIN
        || object.version != asset.sha256
        || descriptor.is_some() != context.is_some()
    {
        return Err(CoreError::InvalidContract);
    }
    let descriptor: Option<UnifiedTransferDescriptor> =
        descriptor.as_deref().map(decode).transpose()?;
    let context: Option<AuthenticatedTransferContext> =
        context.as_deref().map(decode).transpose()?;
    if let (Some(descriptor), Some(context)) = (&descriptor, &context) {
        descriptor
            .validate()
            .map_err(|_| CoreError::InvalidContract)?;
        context.validate().map_err(|_| CoreError::InvalidContract)?;
        if descriptor.sink != object
            || descriptor.total_bytes != asset.byte_length
            || descriptor.expected_sha256.as_ref() != Some(&asset.sha256)
            || descriptor.identity.source_id != context.source_id
        {
            return Err(CoreError::Conflict);
        }
    }
    Ok(StoredPreparation {
        scope,
        member,
        version,
        asset,
        native_device,
        storage_owner,
        object,
        descriptor,
        context,
        retired_at_unix_ms,
    })
}
fn encode(value: &impl serde::Serialize) -> Result<String, CoreError> {
    serde_json::to_string(value).map_err(|_| CoreError::InvalidContract)
}

#[cfg(test)]
#[path = "appearance_transfer_domain_tests.rs"]
mod tests;
fn decode<T: serde::de::DeserializeOwned>(value: &str) -> Result<T, CoreError> {
    serde_json::from_str(value).map_err(|_| CoreError::InvalidContract)
}
fn map_error(error: &'static str) -> CoreError {
    match error {
        "pixel_room.appearance_integrity_failed" => CoreError::Integrity,
        "pixel_room.appearance_cache_quota_exceeded" => CoreError::LimitExceeded,
        "pixel_room.appearance_version_conflict" => CoreError::Conflict,
        "pixel_room.appearance_not_published"
        | "remote.resource_not_found"
        | "pixel_room.appearance_cache_miss" => CoreError::SourceUnavailable,
        _ => CoreError::StorageUnavailable,
    }
}
