//! One canonical component-input domain over the original task journal and
//! native worker. Public bindings contain no Host or customer filesystem path.
mod contract;
mod locator;
mod physical;
mod stage;

use std::ffi::OsStr;

use tauri::{AppHandle, Manager};
use yichen_contracts::{LlmToolboxAssetBinding, TransferCommitReceipt, TransferObjectRef,
    UnifiedTransferDescriptor, UnifiedTransferState};
use yichen_file_native::ObjectSnapshot;
use yichen_file_worker::{RemoteDirectory, RemoteFile, RemotePrivateDirectory};
use yichen_transfer::CanonicalTransferPurpose;
use yichen_transfer::core::{CoreError, SourceSnapshot, TransferSource};

use crate::{auth::DesktopIdentityState,
    local_file_runtime::CapturedLocalFileDomain,
    remote_component_instances::PreparedRemoteComponentAssetContinuation,
    workbench_assets::DesktopWorkbenchAssetState};

pub(crate) use contract::ComponentAssetReferenceRequest;
pub(crate) use stage::{ComponentAssetSink, PreparedComponentAsset, lookup_receipt, prepare_receiver,
    resume_prepared_receiver, resume_receiver, retire_expired_receiver};
pub(crate) use physical::{NativeUploadStageKind, NativeUploadStageSink, NativeUploadStageSource, PreparedNativeUploadStage,
    lookup_native_upload_stage_receipt, open_native_upload_stage_source, prepare_native_upload_stage,
    resume_native_upload_stage, retire_native_upload_stage};

pub(crate) fn prepare_reference(app: &AppHandle, call: &PreparedRemoteComponentAssetContinuation<'_>,
    request: &ComponentAssetReferenceRequest) -> Result<LlmToolboxAssetBinding, &'static str> {
    request.validate()?;
    if request.instance_id != call.originating_instance_id() { return Err("component.file_asset_scope_mismatch"); }
    let task = call.task();
    let purpose = task.purpose.as_ref().ok_or("component.file_asset_scope_mismatch")?;
    purpose.validate_task(&task.descriptor, &task.actor).map_err(|_| "component.file_asset_scope_mismatch")?;
    let CanonicalTransferPurpose::ComponentAssetUpload(binding) = purpose else { return Err("component.file_asset_scope_mismatch"); };
    if task.descriptor.identity != request.transfer_identity
        || binding.component_id != call.owner().component_id || binding.originating_instance_id != request.instance_id
        || binding.asset_id != request.asset_id || task.progress.state != UnifiedTransferState::Completed {
        return Err("component.file_asset_scope_mismatch");
    }
    let receipt = task.receipt.as_ref().ok_or("component.file_asset_transfer_unavailable")?;
    receipt.validate().map_err(|_| "component.file_asset_transfer_invalid")?;
    if receipt.identity != task.descriptor.identity || receipt.actor != task.actor
        || receipt.object != task.descriptor.sink || receipt.size_bytes != task.descriptor.total_bytes
        || receipt.storage_owner != binding.host_personal_workspace_id
        || task.progress.verified_sha256.as_deref() != Some(receipt.sha256.as_str())
        || task.progress.verified_bytes != receipt.size_bytes {
        return Err("component.file_asset_transfer_invalid");
    }
    let display_name = task.display_name.as_deref().ok_or("component.file_asset_transfer_invalid")?;
    crate::workbench_assets::validate_canonical_component_input_metadata(display_name, receipt.size_bytes)?;
    let reopened = stage::reopen_container(app, call.host(), task)
        .map_err(|_| "component.file_asset_content_unavailable");
    #[cfg(test)]
    crate::remote_component_instances::asset_reference_diagnostic("native_container", &reopened);
    let (domain, parent, private, locator) = reopened?;
    let directory = parent.open_directory(OsStr::new(&task.staging_id))
        .map_err(|_| "component.file_asset_content_unavailable");
    #[cfg(test)]
    crate::remote_component_instances::asset_reference_diagnostic("native_directory", &directory);
    let directory = directory?;
    let directory_snapshot = directory.snapshot().map_err(|_| "component.file_asset_content_unavailable");
    #[cfg(test)]
    crate::remote_component_instances::asset_reference_diagnostic("native_directory_snapshot", &directory_snapshot);
    let parent_current = locator.check_parent(directory_snapshot?)
        .map_err(|_| "component.file_asset_content_unavailable");
    #[cfg(test)]
    crate::remote_component_instances::asset_reference_diagnostic("native_directory_binding", &parent_current);
    parent_current?;
    let file = directory.open_file(OsStr::new(stage::COMMITTED_NAME), false)
        .map_err(|_| "component.file_asset_content_unavailable");
    #[cfg(test)]
    crate::remote_component_instances::asset_reference_diagnostic("native_file", &file);
    let file = file?;
    let snapshot = file.snapshot().map_err(|_| "component.file_asset_content_unavailable");
    #[cfg(test)]
    crate::remote_component_instances::asset_reference_diagnostic("native_file_snapshot", &snapshot);
    let snapshot = snapshot?;
    let file_current = locator.check_file(snapshot, receipt.size_bytes).map_err(|_| "component.file_asset_content_unavailable");
    #[cfg(test)]
    crate::remote_component_instances::asset_reference_diagnostic("native_file_binding", &file_current);
    file_current?;
    if snapshot.length != receipt.size_bytes { return Err("component.file_asset_transfer_invalid"); }
    let mut source = CommittedInputSource { app, call, domain, _parent: parent, _directory: directory,
        private, locator, file, snapshot, descriptor: &task.descriptor, receipt };
    let owner = crate::remote_component_task_scope::remote_component_continuation_asset_owner_scope(call)?;
    let binding = app.state::<DesktopWorkbenchAssetState>().prepare_canonical_component_input(
        &owner, &request.asset_id, display_name, receipt, &mut source,
    );
    #[cfg(test)]
    crate::remote_component_instances::asset_reference_diagnostic("stream_freeze", &binding);
    let binding = binding?;
    source.current().map_err(|_| "remote.mutation_effect_uncertain")?;
    Ok(binding)
}

struct CommittedInputSource<'a, 'host> {
    app: &'a AppHandle,
    call: &'a PreparedRemoteComponentAssetContinuation<'host>,
    domain: CapturedLocalFileDomain,
    _parent: RemoteDirectory,
    _directory: RemoteDirectory,
    private: RemotePrivateDirectory,
    locator: locator::StageLocator,
    file: RemoteFile,
    snapshot: ObjectSnapshot,
    descriptor: &'a UnifiedTransferDescriptor,
    receipt: &'a TransferCommitReceipt,
}

impl CommittedInputSource<'_, '_> {
    fn current(&self) -> Result<(), CoreError> {
        self.app.state::<DesktopIdentityState>().check_interconnect_scope(self.call.host())
            .map_err(|_| CoreError::Revoked)?;
        self.domain.validate_current_scope().map_err(|_| CoreError::Revoked)?;
        self.locator.check_parent(self.private.snapshot().map_err(stage::native_error)?)?;
        if self.file.snapshot().map_err(stage::native_error)? != self.snapshot
            || self.receipt.object != self.descriptor.sink { return Err(CoreError::Conflict); }
        Ok(())
    }
}

impl TransferSource for CommittedInputSource<'_, '_> {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        self.current()?;
        Ok(SourceSnapshot { object: self.receipt.object.clone(), total_bytes: self.snapshot.length })
    }
    fn read_chunk(&mut self, object: &TransferObjectRef, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
        self.current()?;
        if object != &self.receipt.object || length == 0 || length > 1_048_576
            || offset.checked_add(u64::from(length)).is_none_or(|end| end > self.snapshot.length) {
            return Err(CoreError::InvalidContract);
        }
        let bytes = self.file.read_range(self.snapshot, offset, length).map_err(stage::native_error)?;
        if bytes.len() != length as usize { return Err(CoreError::Integrity); }
        self.current()?;
        Ok(bytes)
    }
}

pub(super) fn valid_asset_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && value.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-')
    })
}
