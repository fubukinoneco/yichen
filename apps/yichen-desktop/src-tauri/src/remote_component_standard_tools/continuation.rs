use tauri::Manager;
use yichen_components::NetworkComponentInstanceOwner;
use yichen_contracts::{TransferActor, UnifiedTransferState};
use yichen_transfer::{CanonicalTransferPurpose, CanonicalTransferTask, TaskVisibility};

use crate::auth::AuthenticatedInterconnectScope;
use crate::interconnect_runtime::DesktopTransferHostState;
use crate::remote_component_file_assets::ComponentAssetReferenceRequest;
use crate::remote_component_instances::RemoteComponentService;

use super::{RemoteComponentAdapterOutcome, RemoteComponentStandardToolContext};

/// Evidence for finalizing one already accepted canonical input, not a grant
/// to reopen its originating window or invoke another component operation.
pub(crate) struct PreparedRemoteComponentAssetContinuation<'a> {
    owner: NetworkComponentInstanceOwner,
    host: &'a AuthenticatedInterconnectScope,
    originating_instance_id: String,
    task: CanonicalTransferTask,
}

impl PreparedRemoteComponentAssetContinuation<'_> {
    pub(crate) fn owner(&self) -> &NetworkComponentInstanceOwner {
        &self.owner
    }

    pub(crate) fn host(&self) -> &AuthenticatedInterconnectScope {
        self.host
    }

    pub(crate) fn originating_instance_id(&self) -> &str {
        &self.originating_instance_id
    }

    pub(crate) fn task(&self) -> &CanonicalTransferTask {
        &self.task
    }
}

impl RemoteComponentService {
    pub(in crate::remote_component_instances) fn prepare_asset_continuation<'a>(
        &self,
        context: &RemoteComponentStandardToolContext<'a>,
        owner: &NetworkComponentInstanceOwner,
        request: &ComponentAssetReferenceRequest,
    ) -> Result<PreparedRemoteComponentAssetContinuation<'a>, &'static str> {
        context.verify_source()?;
        request.validate()?;
        owner
            .validate()
            .map_err(|_| "remote.component_access_denied")?;
        let member = owner
            .member_id
            .as_ref()
            .ok_or("remote.component_access_denied")?;
        let author = self
            .authors
            .manifest(&owner.component_id)
            .ok_or("component.standard_tool_scope_denied")?;
        if !author.content.tool_requirements.iter().any(|requirement| {
            yichen_standard_tools::canonical_standard_tool_package_id(&requirement.package_id)
                == yichen_standard_tools::SYSTEM_FILE_PICKER_PACKAGE_ID
                && requirement.declared_feature_slices().any(|slice| {
                    slice == yichen_standard_tools::FILE_PICKER_SLICE_PREPARE_ASSET_REFERENCE
                })
        }) {
            return Err("component.standard_tool_scope_denied");
        }
        let app = context
            .file_assets
            .ok_or("remote.component_tool_adapter_unavailable")?;
        let task = app
            .state::<DesktopTransferHostState>()
            .completed_component_input_for_owner(
                app,
                context.captured_host,
                owner,
                &request.instance_id,
                &request.transfer_identity,
                &request.asset_id,
            )
            .map_err(|error| match error {
                yichen_transfer::core::CoreError::AuthorizationDenied
                | yichen_transfer::core::CoreError::Revoked => "remote.component_access_denied",
                _ => "component.file_asset_transfer_unavailable",
            })?;
        let expected_actor = TransferActor::ServerMember {
            member_id: member.clone(),
            device_id: owner.device_id.clone(),
        };
        let purpose = task
            .purpose
            .as_ref()
            .ok_or("component.file_asset_scope_mismatch")?;
        purpose
            .validate_task(&task.descriptor, &task.actor)
            .map_err(|_| "component.file_asset_scope_mismatch")?;
        let CanonicalTransferPurpose::ComponentAssetUpload(binding) = purpose else {
            return Err("component.file_asset_scope_mismatch");
        };
        if task.descriptor.identity != request.transfer_identity
            || task.descriptor.identity.source_id != owner.workspace_id
            || task.actor != expected_actor
            || task.visibility != TaskVisibility::Shared
            || binding.host_owner_person_id != context.captured_host.native.owner_person_id
            || binding.host_personal_workspace_id
                != context.captured_host.native.personal_workspace_id
            || binding.component_id != owner.component_id
            || binding.originating_instance_id != request.instance_id
            || binding.asset_id != request.asset_id
            || task.progress.state != UnifiedTransferState::Completed
        {
            return Err("component.file_asset_scope_mismatch");
        }
        let receipt = task
            .receipt
            .as_ref()
            .ok_or("component.file_asset_transfer_unavailable")?;
        receipt
            .validate()
            .map_err(|_| "component.file_asset_transfer_invalid")?;
        if receipt.identity != task.descriptor.identity
            || receipt.actor != task.actor
            || receipt.object != task.descriptor.sink
            || receipt.size_bytes != task.descriptor.total_bytes
            || receipt.storage_owner != binding.host_personal_workspace_id
            || task.progress.verified_sha256.as_deref() != Some(receipt.sha256.as_str())
            || task.progress.verified_bytes != receipt.size_bytes
        {
            return Err("component.file_asset_transfer_invalid");
        }
        context.verify_source()?;
        Ok(PreparedRemoteComponentAssetContinuation {
            owner: owner.clone(),
            host: context.captured_host,
            originating_instance_id: binding.originating_instance_id.clone(),
            task,
        })
    }

    pub(in crate::remote_component_instances) fn execute_asset_continuation(
        &self,
        context: &RemoteComponentStandardToolContext<'_>,
        continuation: &PreparedRemoteComponentAssetContinuation<'_>,
        request: &ComponentAssetReferenceRequest,
    ) -> Result<RemoteComponentAdapterOutcome, &'static str> {
        context.verify_source()?;
        let app = context
            .file_assets
            .ok_or("remote.component_tool_adapter_unavailable")?;
        let outcome =
            crate::remote_component_file_assets::prepare_reference(app, continuation, request);
        #[cfg(test)]
        super::super::asset_reference_diagnostic("asset_freeze", &outcome);
        if let Err(error) = context.verify_source() {
            return Err(
                if outcome.is_ok() || matches!(&outcome, Err("remote.mutation_effect_uncertain")) {
                    "remote.mutation_effect_uncertain"
                } else {
                    error
                },
            );
        }
        let binding = outcome?;
        super::super::value(&binding)
            .map(RemoteComponentAdapterOutcome::Complete)
            .map_err(|_| "remote.mutation_effect_uncertain")
    }
}
