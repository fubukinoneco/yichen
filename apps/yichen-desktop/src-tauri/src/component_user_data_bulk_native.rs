//! Userdata authority and finite metadata around the original held native
//! upload stage. This adapter owns no queue, receipt journal or path registry.
#![forbid(unsafe_code)]

use std::sync::Arc;

use tauri::AppHandle;
use yichen_contracts::{AuthenticatedTransferContext, TransferCommitReceipt, TransferObjectRef,
    UnifiedTransferDescriptor, UnifiedTransferState};
use yichen_transfer::{CanonicalTransferPurpose, CanonicalTransferTask};
use yichen_transfer::core::{AuthorizationGuard, AuthorizationPoint, CoreError, SourceSnapshot};

use crate::{auth::AuthenticatedInterconnectScope, remote_component_file_assets::{
    NativeUploadStageKind, NativeUploadStageSink, NativeUploadStageSource, PreparedNativeUploadStage,
    lookup_native_upload_stage_receipt, open_native_upload_stage_source, prepare_native_upload_stage,
    resume_native_upload_stage, retire_native_upload_stage}};
use super::{CapturedUserDataBulkCall, PreparedUserDataBulkReplace, UserDataBulkIntent,
    VerifiedUserDataBulkReplace};

pub(crate) struct PreparedUserDataBulkReceiver {
    replacement: PreparedUserDataBulkReplace,
    native: PreparedNativeUploadStage,
}

impl PreparedUserDataBulkReceiver {
    pub(crate) fn object(&self) -> &TransferObjectRef { self.native.object() }
    pub(crate) fn staging_id(&self) -> &str { self.native.staging_id() }
    pub(crate) fn prepared(&self) -> &PreparedUserDataBulkReplace { &self.replacement }
    pub(crate) fn purpose(&self) -> CanonicalTransferPurpose { self.replacement.call().canonical_purpose() }

    pub(crate) fn bind(self, descriptor: UnifiedTransferDescriptor, context: AuthenticatedTransferContext,
        guard: Arc<dyn AuthorizationGuard + Send + Sync>)
        -> Result<(PreparedUserDataBulkReplace, NativeUploadStageSink), CoreError> {
        qualify_replacement(&self.replacement, &descriptor, &context)?;
        let guard = frozen_guard(&self.replacement.call, &descriptor, &context, guard);
        // Binding checks held identities only. The original persistent session
        // performs Enqueue; the explicit restoration entry performs Resume.
        let sink = self.native.bind(descriptor, context, guard)?;
        Ok((self.replacement, sink))
    }
}

/// The composition root supplies the call from the same current authenticated
/// userdata owner preparation that reserved this original canonical operation.
/// No renderer DTO or file/asset permission can construct that call here.
pub(crate) fn prepare_atomic_replace_receiver(app: &AppHandle, host: &AuthenticatedInterconnectScope,
    call: CapturedUserDataBulkCall, client_source: SourceSnapshot, sha256: String)
    -> Result<PreparedUserDataBulkReceiver, CoreError> {
    qualify_host(&call, host)?;
    if call.intent() != UserDataBulkIntent::AtomicReplace
        || client_source.total_bytes > yichen_contracts::COMPONENT_USER_DATA_TRANSFER_MAX_BYTES
        || client_source.object.domain != super::USER_DATA_BULK_DOMAIN
        || client_source.object.version != sha256 {
        return Err(CoreError::Conflict);
    }
    client_source.object.validate().map_err(|_| CoreError::InvalidContract)?;
    yichen_contracts::validate_transfer_sha256(&sha256).map_err(|_| CoreError::InvalidContract)?;
    let native = prepare_native_upload_stage(app, host, NativeUploadStageKind::ComponentUserData,
        call.identity(), call.actor(), &call.host_storage_owner, client_source.total_bytes)?;
    let replacement = PreparedUserDataBulkReplace::new(call, client_source, native.object().clone(), sha256)
        .map_err(|_| CoreError::InvalidContract)?;
    Ok(PreparedUserDataBulkReceiver { replacement, native })
}

/// Resume a recorded intake preparation before its canonical task exists.
/// The original captured call and physical entity are reused; no task or
/// completed business effect is fabricated to reach the late Resume path.
pub(crate) fn resume_prepared_atomic_replace_receiver(app: &AppHandle, host: &AuthenticatedInterconnectScope,
    call: CapturedUserDataBulkCall, descriptor: &UnifiedTransferDescriptor, staging_id: &str,
    purpose: &CanonicalTransferPurpose, context: &AuthenticatedTransferContext,
    guard: Arc<dyn AuthorizationGuard + Send + Sync>) -> Result<PreparedUserDataBulkReceiver, CoreError> {
    qualify_host(&call, host)?;
    let replacement = replacement_from_preparation(call, descriptor, purpose, context)?;
    let guard = frozen_guard(&replacement.call, descriptor, context, guard);
    guard.authorize(context, descriptor, AuthorizationPoint::Enqueue)?;
    let native = resume_native_upload_stage(app, host, NativeUploadStageKind::ComponentUserData,
        descriptor, staging_id, &replacement.call.host_storage_owner, replacement.call.actor())?;
    guard.authorize(context, descriptor, AuthorizationPoint::Enqueue)?;
    Ok(PreparedUserDataBulkReceiver { replacement, native })
}

/// Restore only the original journaled physical entity, never a new view or a
/// fresh preparation at a caller-provided path. The original guard decides
/// current member/source permission independently of display retirement.
pub(crate) fn resume_original_atomic_replace_receiver(app: &AppHandle, host: &AuthenticatedInterconnectScope,
    task: &CanonicalTransferTask, context: &AuthenticatedTransferContext,
    guard: Arc<dyn AuthorizationGuard + Send + Sync>) -> Result<PreparedUserDataBulkReceiver, CoreError> {
    let replacement = replacement_from_task(host, task, Some(context))?;
    if matches!(task.progress.state, UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain
        | UnifiedTransferState::Completed) { return Err(CoreError::EffectUncertain); }
    guard.authorize(context, &task.descriptor, AuthorizationPoint::Resume)?;
    let native = resume_native_upload_stage(app, host, NativeUploadStageKind::ComponentUserData,
        &task.descriptor, &task.staging_id, &replacement.call.host_storage_owner, &task.actor)?;
    guard.authorize(context, &task.descriptor, AuthorizationPoint::Resume)?;
    Ok(PreparedUserDataBulkReceiver { replacement, native })
}

pub(crate) fn lookup_original_atomic_replace_receipt(app: &AppHandle, host: &AuthenticatedInterconnectScope,
    task: &CanonicalTransferTask, context: &AuthenticatedTransferContext,
    guard: &dyn AuthorizationGuard) -> Result<Option<TransferCommitReceipt>, CoreError> {
    let replacement = replacement_from_task(host, task, Some(context))?;
    guard.authorize(context, &task.descriptor, AuthorizationPoint::RecoverReceipt)?;
    let receipt = lookup_native_upload_stage_receipt(app, host, NativeUploadStageKind::ComponentUserData,
        task, context, &replacement.call.host_storage_owner, guard)?;
    if let Some(receipt) = &receipt { qualify_receipt(&replacement, &task.descriptor, receipt)?; }
    Ok(receipt)
}

/// The returned source is the original committed held file, not the business
/// destination and not the thin client's PrivateUserDataResult receiver.
pub(crate) fn open_original_atomic_replace_source(app: &AppHandle, host: &AuthenticatedInterconnectScope,
    task: &CanonicalTransferTask, context: &AuthenticatedTransferContext,
    guard: Arc<dyn AuthorizationGuard + Send + Sync>) -> Result<NativeUploadStageSource, CoreError> {
    let replacement = replacement_from_task(host, task, Some(context))?;
    if task.progress.state != UnifiedTransferState::Completed { return Err(CoreError::InvalidState); }
    let receipt = task.receipt.as_ref().ok_or(CoreError::ReceiptMismatch)?;
    qualify_receipt(&replacement, &task.descriptor, receipt)?;
    let guard = frozen_guard(&replacement.call, &task.descriptor, context, guard);
    guard.authorize(context, &task.descriptor, AuthorizationPoint::RecoverReceipt)?;
    open_native_upload_stage_source(app, host, NativeUploadStageKind::ComponentUserData, task, context,
        &replacement.call.host_storage_owner, guard)
}

/// Consumes one verified native input for the original mutation sequence owner.
/// The only full business-byte copy/hash is its bounded final verification.
pub(crate) fn verify_original_committed_replace(app: &AppHandle, host: &AuthenticatedInterconnectScope,
    task: &CanonicalTransferTask, context: &AuthenticatedTransferContext, prepared_fingerprint: &str,
    guard: Arc<dyn AuthorizationGuard + Send + Sync>) -> Result<VerifiedUserDataBulkReplace, &'static str> {
    let replacement = replacement_from_task(host, task, Some(context)).map_err(super::source_error)?;
    if replacement.prepared_fingerprint() != prepared_fingerprint {
        return Err("component.user_data_bulk_binding_invalid");
    }
    let mut source = open_original_atomic_replace_source(app, host, task, context, guard)
        .map_err(super::source_error)?;
    replacement.verify_original_upload(&task.descriptor, task.receipt.as_ref()
        .ok_or("component.user_data_bulk_binding_invalid")?, prepared_fingerprint, &mut source)
}

pub(crate) fn verify_live_original_committed_replace(host: &AuthenticatedInterconnectScope,
    task: &CanonicalTransferTask, context: &AuthenticatedTransferContext, prepared_fingerprint: &str,
    guard: Arc<dyn AuthorizationGuard + Send + Sync>, sink: &mut NativeUploadStageSink)
    -> Result<VerifiedUserDataBulkReplace, &'static str> {
    let replacement = replacement_from_task(host, task, Some(context)).map_err(super::source_error)?;
    if replacement.prepared_fingerprint() != prepared_fingerprint {
        return Err("component.user_data_bulk_binding_invalid");
    }
    let committed = task.receipt.as_ref().ok_or("component.user_data_bulk_binding_invalid")?;
    qualify_receipt(&replacement, &task.descriptor, committed).map_err(super::source_error)?;
    let guard = frozen_guard(&replacement.call, &task.descriptor, context, guard);
    let mut source = sink.completed_source(task, context, guard).map_err(super::source_error)?;
    replacement.verify_original_upload(&task.descriptor, committed, prepared_fingerprint, &mut source)
}

/// Original expired-task maintenance only. The physical owner checks the
/// recorded entity and terminal facts before deleting its staging file.
pub(crate) fn retire_original_atomic_replace_receiver(app: &AppHandle, host: &AuthenticatedInterconnectScope,
    task: &CanonicalTransferTask) -> Result<(), CoreError> {
    replacement_from_task(host, task, None)?;
    retire_native_upload_stage(app, host, NativeUploadStageKind::ComponentUserData, task)
}

pub(crate) fn replacement_from_task(host: &AuthenticatedInterconnectScope, task: &CanonicalTransferTask,
    context: Option<&AuthenticatedTransferContext>) -> Result<PreparedUserDataBulkReplace, CoreError> {
    let purpose = task.purpose.as_ref().ok_or(CoreError::Conflict)?;
    if !matches!(purpose, CanonicalTransferPurpose::ComponentUserDataAtomicReplaceUpload(_)) {
        return Err(CoreError::Conflict);
    }
    let call = CapturedUserDataBulkCall::from_original_task(purpose, &task.descriptor, &task.actor,
        &host.native.personal_workspace_id).map_err(|_| CoreError::Conflict)?;
    qualify_host(&call, host)?;
    let replacement = PreparedUserDataBulkReplace::new(call, SourceSnapshot {
        object: task.descriptor.source.clone(), total_bytes: task.descriptor.total_bytes },
        task.descriptor.sink.clone(), task.descriptor.expected_sha256.clone().ok_or(CoreError::Integrity)?)
        .map_err(|_| CoreError::InvalidContract)?;
    if let Some(context) = context { qualify_replacement(&replacement, &task.descriptor, context)?; }
    Ok(replacement)
}

fn replacement_from_preparation(call: CapturedUserDataBulkCall, descriptor: &UnifiedTransferDescriptor,
    purpose: &CanonicalTransferPurpose, context: &AuthenticatedTransferContext)
    -> Result<PreparedUserDataBulkReplace, CoreError> {
    purpose.validate_task(descriptor, &context.actor)?;
    if call.intent() != UserDataBulkIntent::AtomicReplace || &call.canonical_purpose() != purpose {
        return Err(CoreError::Conflict);
    }
    let replacement = PreparedUserDataBulkReplace::new(call, SourceSnapshot {
        object: descriptor.source.clone(), total_bytes: descriptor.total_bytes }, descriptor.sink.clone(),
        descriptor.expected_sha256.clone().ok_or(CoreError::Integrity)?)
        .map_err(|_| CoreError::InvalidContract)?;
    qualify_replacement(&replacement, descriptor, context)?;
    Ok(replacement)
}

fn qualify_host(call: &CapturedUserDataBulkCall, host: &AuthenticatedInterconnectScope) -> Result<(), CoreError> {
    if call.host_owner_person_id != host.native.owner_person_id
        || call.host_storage_owner != host.native.personal_workspace_id { return Err(CoreError::Conflict); }
    Ok(())
}

fn qualify_replacement(replacement: &PreparedUserDataBulkReplace, descriptor: &UnifiedTransferDescriptor,
    context: &AuthenticatedTransferContext) -> Result<(), CoreError> {
    descriptor.validate().map_err(|_| CoreError::InvalidContract)?;
    context.validate().map_err(|_| CoreError::InvalidContract)?;
    replacement.call.canonical_purpose().validate_task(descriptor, &context.actor)?;
    if descriptor.identity != replacement.call.identity || context.actor != replacement.call.actor
        || context.source_id != descriptor.identity.source_id || descriptor.source != replacement.client_source.object
        || descriptor.sink != replacement.committed_stage || descriptor.total_bytes != replacement.client_source.total_bytes
        || descriptor.expected_sha256.as_deref() != Some(replacement.sha256.as_str()) {
        return Err(CoreError::Conflict);
    }
    Ok(())
}

fn qualify_receipt(replacement: &PreparedUserDataBulkReplace, descriptor: &UnifiedTransferDescriptor,
    receipt: &TransferCommitReceipt) -> Result<(), CoreError> {
    receipt.validate().map_err(|_| CoreError::InvalidContract)?;
    if receipt.identity != descriptor.identity || receipt.object != replacement.committed_stage
        || receipt.actor != replacement.call.actor || receipt.storage_owner != replacement.call.host_storage_owner
        || receipt.size_bytes != replacement.client_source.total_bytes || receipt.sha256 != replacement.sha256 {
        return Err(CoreError::ReceiptMismatch);
    }
    Ok(())
}

struct FrozenUserDataGuard {
    call: CapturedUserDataBulkCall,
    descriptor: UnifiedTransferDescriptor,
    context: AuthenticatedTransferContext,
    current: Arc<dyn AuthorizationGuard + Send + Sync>,
}

impl AuthorizationGuard for FrozenUserDataGuard {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        point: AuthorizationPoint) -> Result<(), CoreError> {
        if descriptor != &self.descriptor || context != &self.context { return Err(CoreError::Conflict); }
        self.call.canonical_purpose().validate_task(descriptor, &context.actor)?;
        if descriptor.identity != self.call.identity || context.actor != self.call.actor
            || context.source_id != descriptor.identity.source_id { return Err(CoreError::Conflict); }
        self.current.authorize(context, descriptor, point)
    }
}

fn frozen_guard(call: &CapturedUserDataBulkCall, descriptor: &UnifiedTransferDescriptor,
    context: &AuthenticatedTransferContext, current: Arc<dyn AuthorizationGuard + Send + Sync>)
    -> Arc<dyn AuthorizationGuard + Send + Sync> {
    Arc::new(FrozenUserDataGuard { call: call.clone(), descriptor: descriptor.clone(), context: context.clone(), current })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use yichen_components::NetworkComponentInstanceOwner;
    use yichen_contracts::{TransferActor, TransferChecksumAlgorithm, TransferDirection, UnifiedTransferIdentity};

    struct CurrentGuard { authorized: AtomicBool, calls: AtomicUsize }
    impl AuthorizationGuard for CurrentGuard {
        fn authorize(&self, _: &AuthenticatedTransferContext, _: &UnifiedTransferDescriptor,
            _: AuthorizationPoint) -> Result<(), CoreError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if self.authorized.load(Ordering::Acquire) { Ok(()) } else { Err(CoreError::Revoked) }
        }
    }

    #[test]
    fn userdata_native_guard_keeps_exact_task_binding_and_delegates_current_authority() {
        let owner = NetworkComponentInstanceOwner { workspace_id: "published-server-workspace".into(),
            person_id: "b".repeat(64), device_id: "original-device".into(), member_id: Some("c".repeat(32)),
            client_session_id: "d".repeat(32), component_id: "yichen.reader".into() };
        let actor = TransferActor::ServerMember { member_id: owner.member_id.clone().unwrap(),
            device_id: owner.device_id.clone() };
        let identity = UnifiedTransferIdentity { protocol_version: 1, source_id: owner.workspace_id.clone(),
            transfer_id: "original-transfer".into(), idempotency_key: "e".repeat(32) };
        let call = CapturedUserDataBulkCall::from_captured_owner(&"a".repeat(64), "host-personal-workspace",
            &owner, &actor, &identity, "original-instance", "saved.json", UserDataBulkIntent::AtomicReplace).unwrap();
        let source = TransferObjectRef { domain: super::super::USER_DATA_BULK_DOMAIN.into(), object_id: "sealed-local-source".into(),
            version: "f".repeat(64), binding_generation: 1 };
        let sink = TransferObjectRef { domain: super::super::USER_DATA_BULK_DOMAIN.into(), object_id: "original-owned-stage".into(),
            version: "held-native-entity".into(), binding_generation: 1 };
        let descriptor = UnifiedTransferDescriptor { identity, direction: TransferDirection::Upload, source: source.clone(), sink: sink.clone(),
            total_bytes: 245_760, chunk_bytes: 32_768, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: Some(source.version.clone()) };
        let context = AuthenticatedTransferContext { source_id: owner.workspace_id, actor,
            session_binding: "original-authenticated-session".into(), connection_epoch: 7 };
        let replacement = PreparedUserDataBulkReplace::new(call.clone(), SourceSnapshot { object: source,
            total_bytes: descriptor.total_bytes }, sink, "f".repeat(64)).unwrap();
        qualify_replacement(&replacement, &descriptor, &context).unwrap();
        let purpose = call.canonical_purpose();
        let restored = replacement_from_preparation(call.clone(), &descriptor, &purpose, &context).unwrap();
        assert_eq!(restored.prepared_fingerprint(), replacement.prepared_fingerprint());
        let mut wrong = purpose.clone();
        let CanonicalTransferPurpose::ComponentUserDataAtomicReplaceUpload(binding) = &mut wrong else { unreachable!() };
        binding.relative_path = "different.json".into();
        assert!(replacement_from_preparation(call.clone(), &descriptor, &wrong, &context).is_err());
        let mut wrong = descriptor.clone();
        wrong.identity.idempotency_key = "9".repeat(32);
        assert!(replacement_from_preparation(call.clone(), &wrong, &purpose, &context).is_err());
        let mut wrong = descriptor.clone();
        wrong.source.version = "9".repeat(64);
        assert!(replacement_from_preparation(call.clone(), &wrong, &purpose, &context).is_err());
        let current = Arc::new(CurrentGuard { authorized: AtomicBool::new(true), calls: AtomicUsize::new(0) });
        let guard = frozen_guard(&call, &descriptor, &context, current.clone());
        guard.authorize(&context, &descriptor, AuthorizationPoint::WriteStaging).unwrap();
        for mismatch in 0..4 {
            let mut context = context.clone();
            let mut descriptor = descriptor.clone();
            match mismatch {
                0 => context.session_binding = "new-view-session".into(),
                1 => context.actor = TransferActor::ServerMember { member_id: "c".repeat(32), device_id: "new-view-device".into() },
                2 => { descriptor.identity.source_id = "different-server-workspace".into(); context.source_id = descriptor.identity.source_id.clone(); }
                3 => descriptor.sink.domain = "component.file_asset".into(),
                _ => unreachable!(),
            }
            assert_eq!(guard.authorize(&context, &descriptor, AuthorizationPoint::Commit), Err(CoreError::Conflict));
        }
        assert_eq!(current.calls.load(Ordering::Relaxed), 1);
        current.authorized.store(false, Ordering::Release);
        assert_eq!(guard.authorize(&context, &descriptor, AuthorizationPoint::ReadSource), Err(CoreError::Revoked));
        assert_eq!(current.calls.load(Ordering::Relaxed), 2);
    }
}
