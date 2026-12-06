//! Asset-domain authorization over the common original held-native stage.
use std::sync::Arc;

use tauri::AppHandle;
use yichen_contracts::{AuthenticatedTransferContext, TransferActor, TransferCommitReceipt, TransferDirection,
    TransferObjectRef, UnifiedTransferDescriptor, UnifiedTransferIdentity, UnifiedTransferState};
use yichen_file_worker::{RemoteDirectory, RemotePrivateDirectory};
use yichen_transfer::{CanonicalTransferPurpose, CanonicalTransferTask, ComponentAssetBinding};
use yichen_transfer::core::{AuthorizationGuard, AuthorizationPoint, CoreError};

use crate::{auth::AuthenticatedInterconnectScope, local_file_runtime::CapturedLocalFileDomain,
    remote_component_instances::PreparedRemoteComponentStandardToolCall};
use super::{locator::{StageLocator, staging_id}, physical::{self, NativeUploadStageKind, PreparedNativeUploadStage}};

const DOMAIN: &str = "component.file_asset";
pub(super) const COMMITTED_NAME: &str = "input.asset";
pub(super) use physical::native_error;
pub(crate) type ComponentAssetSink = physical::NativeUploadStageSink;

pub(crate) struct PreparedComponentAsset {
    binding: ComponentAssetBinding,
    physical: PreparedNativeUploadStage,
}
impl PreparedComponentAsset {
    pub(crate) fn object(&self) -> &TransferObjectRef { self.physical.object() }
    pub(crate) fn staging_id(&self) -> &str { self.physical.staging_id() }
    pub(crate) fn binding(&self) -> &ComponentAssetBinding { &self.binding }
    pub(crate) fn bind(self, descriptor: UnifiedTransferDescriptor, context: AuthenticatedTransferContext,
        guard: Arc<dyn AuthorizationGuard + Send + Sync>) -> Result<ComponentAssetSink, CoreError> {
        self.physical.bind(descriptor, context, guard)
    }
}

pub(crate) fn prepare_receiver(app: &AppHandle, call: &PreparedRemoteComponentStandardToolCall<'_>,
    identity: &UnifiedTransferIdentity, asset_id: &str, display_name: &str, total_bytes: u64)
    -> Result<PreparedComponentAsset, CoreError> {
    let (actor, binding) = call_binding(call, identity, asset_id)?;
    crate::workbench_assets::validate_canonical_component_input_metadata(display_name, total_bytes)
        .map_err(|_| CoreError::LimitExceeded)?;
    let physical = physical::prepare_native_upload_stage(app, call.host(), NativeUploadStageKind::ComponentAsset,
        identity, &actor, &binding.host_personal_workspace_id, total_bytes)?;
    Ok(PreparedComponentAsset { binding, physical })
}

pub(crate) fn resume_prepared_receiver(app: &AppHandle, call: &PreparedRemoteComponentStandardToolCall<'_>,
    descriptor: &UnifiedTransferDescriptor, recorded_staging_id: &str, purpose: &CanonicalTransferPurpose,
    display_name: &str) -> Result<PreparedComponentAsset, CoreError> {
    let CanonicalTransferPurpose::ComponentAssetUpload(recorded_binding) = purpose else { return Err(CoreError::Conflict); };
    let (actor, binding) = call_binding(call, &descriptor.identity, &recorded_binding.asset_id)?;
    purpose.validate_task(descriptor, &actor)?;
    if &binding != recorded_binding { return Err(CoreError::Conflict); }
    validate_recorded_stage(descriptor, recorded_staging_id, display_name)?;
    let physical = physical::resume_native_upload_stage(app, call.host(), NativeUploadStageKind::ComponentAsset,
        descriptor, recorded_staging_id, &binding.host_personal_workspace_id, &actor)?;
    Ok(PreparedComponentAsset { binding, physical })
}

pub(crate) fn resume_receiver(app: &AppHandle, host: &AuthenticatedInterconnectScope,
    task: &CanonicalTransferTask, context: &AuthenticatedTransferContext,
    guard: Arc<dyn AuthorizationGuard + Send + Sync>) -> Result<ComponentAssetSink, CoreError> {
    let binding = task_binding(task, host, context)?;
    if matches!(task.progress.state, UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain
        | UnifiedTransferState::Completed) { return Err(CoreError::EffectUncertain); }
    guard.authorize(context, &task.descriptor, AuthorizationPoint::Resume)?;
    let physical = physical::resume_native_upload_stage(app, host, NativeUploadStageKind::ComponentAsset,
        &task.descriptor, &task.staging_id, &binding.host_personal_workspace_id, &task.actor)?;
    guard.authorize(context, &task.descriptor, AuthorizationPoint::Resume)?;
    physical.bind(task.descriptor.clone(), context.clone(), guard)
}

pub(crate) fn lookup_receipt(app: &AppHandle, host: &AuthenticatedInterconnectScope,
    task: &CanonicalTransferTask, context: &AuthenticatedTransferContext,
    guard: &dyn AuthorizationGuard) -> Result<Option<TransferCommitReceipt>, CoreError> {
    let binding = task_binding(task, host, context)?;
    physical::lookup_native_upload_stage_receipt(app, host, NativeUploadStageKind::ComponentAsset, task, context,
        &binding.host_personal_workspace_id, guard)
}

pub(crate) fn retire_expired_receiver(app: &AppHandle, host: &AuthenticatedInterconnectScope,
    task: &CanonicalTransferTask) -> Result<(), CoreError> {
    recorded_task_binding(task, host)?;
    physical::retire_native_upload_stage(app, host, NativeUploadStageKind::ComponentAsset, task)
}

pub(super) fn task_binding<'a>(task: &'a CanonicalTransferTask, host: &AuthenticatedInterconnectScope,
    context: &AuthenticatedTransferContext) -> Result<&'a ComponentAssetBinding, CoreError> {
    let binding = recorded_task_binding(task, host)?;
    if task.actor != context.actor || task.descriptor.identity.source_id != context.source_id { return Err(CoreError::Conflict); }
    context.validate().map_err(|_| CoreError::InvalidContract)?;
    Ok(binding)
}

fn recorded_task_binding<'a>(task: &'a CanonicalTransferTask, host: &AuthenticatedInterconnectScope)
    -> Result<&'a ComponentAssetBinding, CoreError> {
    let purpose = task.purpose.as_ref().ok_or(CoreError::Conflict)?;
    purpose.validate_task(&task.descriptor, &task.actor)?;
    let CanonicalTransferPurpose::ComponentAssetUpload(binding) = purpose else { return Err(CoreError::Conflict); };
    if binding.host_owner_person_id != host.native.owner_person_id || binding.host_personal_workspace_id != host.native.personal_workspace_id {
        return Err(CoreError::Conflict);
    }
    validate_recorded_stage(&task.descriptor, &task.staging_id, task.display_name.as_deref().ok_or(CoreError::InvalidContract)?)?;
    Ok(binding)
}

fn validate_recorded_stage(descriptor: &UnifiedTransferDescriptor, recorded_staging_id: &str, display_name: &str) -> Result<(), CoreError> {
    descriptor.validate().map_err(|_| CoreError::InvalidContract)?;
    if descriptor.direction != TransferDirection::Upload || descriptor.sink.domain != DOMAIN
        || descriptor.sink.object_id != recorded_staging_id || descriptor.sink.binding_generation != 1
        || recorded_staging_id != staging_id(&descriptor.identity)? { return Err(CoreError::Conflict); }
    crate::workbench_assets::validate_canonical_component_input_metadata(display_name, descriptor.total_bytes)
        .map_err(|_| CoreError::LimitExceeded)?;
    StageLocator::parse(&descriptor.sink.version)?;
    Ok(())
}

pub(super) fn reopen_container(app: &AppHandle, host: &AuthenticatedInterconnectScope, task: &CanonicalTransferTask)
    -> Result<(CapturedLocalFileDomain, RemoteDirectory, RemotePrivateDirectory, StageLocator), CoreError> {
    physical::reopen_recorded_container(app, host, NativeUploadStageKind::ComponentAsset, &task.descriptor, &task.staging_id)
}

fn call_binding(call: &PreparedRemoteComponentStandardToolCall<'_>, identity: &UnifiedTransferIdentity,
    asset_id: &str) -> Result<(TransferActor, ComponentAssetBinding), CoreError> {
    identity.validate().map_err(|_| CoreError::InvalidContract)?;
    if identity.source_id != call.owner().workspace_id || !super::valid_asset_id(asset_id) { return Err(CoreError::AuthorizationDenied); }
    let member = call.owner().member_id.as_ref().ok_or(CoreError::AuthorizationDenied)?;
    let actor = TransferActor::ServerMember { member_id: member.clone(), device_id: call.owner().device_id.clone() };
    let binding = ComponentAssetBinding { contract_version: 1, host_owner_person_id: call.host().native.owner_person_id.clone(),
        host_personal_workspace_id: call.host().native.personal_workspace_id.clone(), component_id: call.owner().component_id.clone(),
        originating_instance_id: call.instance().instance_id.clone(), asset_id: asset_id.to_owned() };
    binding.validate()?;
    Ok((actor, binding))
}
