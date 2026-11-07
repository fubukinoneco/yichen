use std::time::Instant;

use serde_json::Value;
use yichen_components::{NetworkComponentInstanceOperation, NetworkComponentInstanceOwner};
use yichen_contracts::{
    ComponentInstanceRecord, ComponentUserDataAtomicReplaceReferenceRequest,
    RemoteComponentTaskRequest, ServerSessionEstablished, TraceContext,
};

use crate::auth::AuthenticatedInterconnectScope;
use crate::component_llm_workbench::{
    COMPONENT_LLM_WORKBENCH_TASK_CANCEL_COMMAND, COMPONENT_LLM_WORKBENCH_TASK_GET_COMMAND,
    COMPONENT_LLM_WORKBENCH_TASK_LIST_COMMAND, COMPONENT_LLM_WORKBENCH_TASK_SUBMIT_COMMAND,
    COMPONENT_LLM_WORKBENCH_TERMINAL_REPORT_ACK_COMMAND,
    COMPONENT_LLM_WORKBENCH_TERMINAL_REPORT_PULL_COMMAND, RemoteComponentTaskCallOutcome,
    remote_component_task_call,
};
use crate::component_member_data::MemberComponentDataOperation;
use crate::remote_component_file_assets::ComponentAssetReferenceRequest;
use crate::remote_component_instances::{RemoteComponentService, SessionKey, UseKey, UseState};
use crate::remote_component_task_scope::{
    PreparedRemoteComponentTaskScope, RemoteComponentTaskOperation,
};

use super::{RemoteComponentAdapterOutcome, RemoteComponentStandardToolContext};

const TASK_ADMISSION_STATUS_ACTION: &str = "component.llm_workbench.task.admission_status";
const FILE_PREPARE_ASSET_REFERENCE_ACTION: &str = "component.file_picker.prepare_asset_reference";
const USER_DATA_ATOMIC_REPLACE_REFERENCE_ACTION: &str =
    "component.user_data_atomic_replace_reference";

pub(in crate::remote_component_instances) enum RemoteComponentStandardToolOperation {
    Task {
        operation: RemoteComponentTaskOperation,
        request: RemoteComponentTaskRequest,
    },
    FilePrepareAssetReference(ComponentAssetReferenceRequest),
    UserDataAtomicReplaceReference(ComponentUserDataAtomicReplaceReferenceRequest),
}

impl RemoteComponentStandardToolOperation {
    pub(in crate::remote_component_instances) fn is_action(action: &str) -> bool {
        task_operation(action).is_some()
            || action == FILE_PREPARE_ASSET_REFERENCE_ACTION
            || action == USER_DATA_ATOMIC_REPLACE_REFERENCE_ACTION
    }

    pub(in crate::remote_component_instances) fn parse(
        action: &str,
        request: Value,
    ) -> Result<Self, &'static str> {
        if action == FILE_PREPARE_ASSET_REFERENCE_ACTION {
            let request: ComponentAssetReferenceRequest = serde_json::from_value(request)
                .map_err(|_| "remote.capability_arguments_invalid")?;
            request.validate()?;
            return Ok(Self::FilePrepareAssetReference(request));
        }
        if action == USER_DATA_ATOMIC_REPLACE_REFERENCE_ACTION {
            let request: ComponentUserDataAtomicReplaceReferenceRequest =
                serde_json::from_value(request)
                    .map_err(|_| "remote.capability_arguments_invalid")?;
            request
                .validate()
                .map_err(|_| "remote.capability_arguments_invalid")?;
            return Ok(Self::UserDataAtomicReplaceReference(request));
        }
        let operation = task_operation(action).ok_or("remote.capability_action_unavailable")?;
        let request: RemoteComponentTaskRequest =
            serde_json::from_value(request).map_err(|_| "remote.capability_arguments_invalid")?;
        request
            .validate()
            .map_err(|_| "remote.capability_arguments_invalid")?;
        Ok(Self::Task { operation, request })
    }

    pub(in crate::remote_component_instances) fn is_mutation(&self) -> bool {
        match self {
            Self::Task { operation, .. } => !operation.is_readonly(),
            Self::FilePrepareAssetReference(_) | Self::UserDataAtomicReplaceReference(_) => true,
        }
    }

    pub(in crate::remote_component_instances) fn asset_reference_request(
        &self,
    ) -> Option<&ComponentAssetReferenceRequest> {
        match self {
            Self::FilePrepareAssetReference(request) => Some(request),
            _ => None,
        }
    }

    pub(in crate::remote_component_instances) fn user_data_reference_request(
        &self,
    ) -> Option<&ComponentUserDataAtomicReplaceReferenceRequest> {
        match self {
            Self::UserDataAtomicReplaceReference(request) => Some(request),
            _ => None,
        }
    }

    pub(in crate::remote_component_instances) fn bound_features(
        registered_tool_id: &str,
        context: &RemoteComponentStandardToolContext<'_>,
    ) -> Option<&'static [&'static str]> {
        if let Some(features) = context.frontend.and_then(|frontend| frontend.bound_features(registered_tool_id)) {
            return Some(features);
        }
        if context.member_data.is_some() {
            if let Some(features) =
                MemberComponentDataOperation::required_features_for_registered_tool_id(
                    registered_tool_id,
                )
            {
                if super::userdata::is_bulk_tool(registered_tool_id)
                    && context.user_data_bulk.is_none()
                {
                    return None;
                }
                return Some(features);
            }
        }
        if context.workbench.is_some() {
            if let Ok(operation) = RemoteComponentTaskOperation::from_tool_id(registered_tool_id) {
                return Some(match operation {
                    RemoteComponentTaskOperation::Submit => &["llm.task.submit"],
                    RemoteComponentTaskOperation::Get => &["llm.task.get"],
                    RemoteComponentTaskOperation::List => &["llm.task.list"],
                    RemoteComponentTaskOperation::Cancel => &["llm.task.cancel"],
                    RemoteComponentTaskOperation::ReportPull => &["llm.task.terminal_report.pull"],
                    RemoteComponentTaskOperation::ReportAck => &["llm.task.terminal_report.ack"],
                    RemoteComponentTaskOperation::AdmissionStatus => return None,
                });
            }
        }
        if context
            .client_files
            .is_some_and(|client| client.contains(registered_tool_id))
        {
            use yichen_standard_tools as tools;
            return match registered_tool_id {
                tools::SYSTEM_FILE_PICKER_TOOL_ID => Some(&[
                    tools::FILE_PICKER_SLICE_FILES,
                    tools::FILE_PICKER_SLICE_DIRECTORIES,
                    tools::FILE_PICKER_SLICE_FILES_AND_DIRECTORIES,
                    tools::FILE_PICKER_SLICE_MULTIPLE,
                ]),
                tools::SYSTEM_FILE_PICKER_ENUMERATE_TOOL_ID => Some(&[
                    tools::FILE_PICKER_SLICE_ENUMERATE,
                    tools::FILE_PICKER_SLICE_RECURSIVE,
                ]),
                tools::SYSTEM_FILE_PICKER_READ_TOOL_ID => {
                    Some(&[tools::FILE_PICKER_SLICE_READ_BYTES])
                }
                tools::SYSTEM_FILE_PICKER_RELEASE_TOOL_ID => {
                    Some(&[tools::FILE_PICKER_SLICE_RELEASE])
                }
                tools::SYSTEM_FILE_PICKER_RENEW_TOOL_ID => Some(&[tools::FILE_PICKER_SLICE_RENEW]),
                tools::SYSTEM_FILE_PICKER_SAVE_TOOL_ID => {
                    Some(&[tools::FILE_PICKER_SLICE_SAVE_DESTINATION])
                }
                _ => None,
            };
        }
        if let Some(features) = context.client_media.and_then(|client| client.bound_features(registered_tool_id)) {
            return Some(features);
        }
        if context.file_assets.is_some()
            && registered_tool_id == yichen_standard_tools::SYSTEM_FILE_PICKER_PREPARE_ASSET_TOOL_ID
        {
            return Some(&["file_picker.prepare_asset_reference"]);
        }
        None
    }
}

/// The original exact-owner operation lease plus its captured host source.
/// Only this child can construct it; downstream ports may borrow its evidence.
pub(crate) struct PreparedRemoteComponentStandardToolCall<'a> {
    lease: NetworkComponentInstanceOperation,
    owner: NetworkComponentInstanceOwner,
    host: &'a AuthenticatedInterconnectScope,
}

impl PreparedRemoteComponentStandardToolCall<'_> {
    pub(crate) fn owner(&self) -> &NetworkComponentInstanceOwner {
        &self.owner
    }
    pub(crate) fn instance(&self) -> &ComponentInstanceRecord {
        self.lease.record()
    }
    pub(crate) fn host(&self) -> &AuthenticatedInterconnectScope {
        self.host
    }

    pub(crate) fn finish(self, now: u64) -> Result<(), &'static str> {
        self.lease
            .finish(now)
            .map_err(|_| "remote.component_state_unavailable")
    }
}

impl RemoteComponentService {
    /// Fixed native preparation for the original canonical component upload.
    /// The control handler retains current member/use/source authorization and
    /// the transfer manager retains its existing operation/idempotency record.
    pub(crate) fn prepare_component_file_call<'a>(
        &self,
        context: &RemoteComponentStandardToolContext<'a>,
        established: &ServerSessionEstablished,
        component_id: &str,
        instance_id: &str,
        client_session_id: &str,
        now: u64,
    ) -> Result<PreparedRemoteComponentStandardToolCall<'a>, &'static str> {
        context.verify_source()?;
        if context.file_assets.is_none() {
            return Err("remote.component_tool_adapter_unavailable");
        }
        super::super::validate_nonce(client_session_id)?;
        let session = SessionKey {
            workspace: established.workspace_id.clone(),
            person: established.person_id.clone(),
            device: established.device_id.clone(),
            member: Some(established.member_id.clone()),
            nonce: client_session_id.to_owned(),
        };
        let owner = session.owner(component_id);
        super::super::validate_owner_context(&owner, now)?;
        let author = self
            .authors
            .manifest(component_id)
            .ok_or("component.standard_tool_scope_denied")?;
        if !author.content.tool_requirements.iter().any(|requirement| {
            yichen_standard_tools::canonical_standard_tool_package_id(&requirement.package_id)
                == yichen_standard_tools::SYSTEM_FILE_PICKER_PACKAGE_ID
                && [
                    yichen_standard_tools::FILE_PICKER_SLICE_FILES,
                    yichen_standard_tools::FILE_PICKER_SLICE_PREPARE_ASSET_REFERENCE,
                ]
                .iter()
                .all(|feature| {
                    requirement
                        .declared_feature_slices()
                        .any(|slice| slice == *feature)
                })
        }) {
            return Err("component.standard_tool_scope_denied");
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| "remote.component_state_unavailable")?;
        self.cleanup_locked(&mut state, now)?;
        let use_key = UseKey {
            session: session.clone(),
            component: component_id.to_owned(),
        };
        if !matches!(state.sessions.get(&session), Some(UseState::Open { .. }))
            || !matches!(state.uses.get(&use_key), Some(UseState::Open { .. }))
        {
            return Err("remote.component_session_closed");
        }
        let lease = self
            .instances
            .begin_network_operation(instance_id, &owner, now)
            .map_err(|_| "remote.component_access_denied")?;
        drop(state);
        context.verify_source()?;
        Ok(PreparedRemoteComponentStandardToolCall {
            lease,
            owner,
            host: context.captured_host,
        })
    }

    pub(in crate::remote_component_instances) fn execute_standard_tool(
        &self,
        context: &RemoteComponentStandardToolContext<'_>,
        owner: &NetworkComponentInstanceOwner,
        operation: &RemoteComponentStandardToolOperation,
        now: u64,
    ) -> Result<RemoteComponentAdapterOutcome, &'static str> {
        context.verify_source()?;
        // A canonical input is already task-owned. Its finite continuation
        // must never acquire or recreate the originating window's lease.
        if operation.asset_reference_request().is_some() {
            return Err("component.file_asset_scope_mismatch");
        }
        if operation.user_data_reference_request().is_some() {
            return Err("component.user_data_bulk_binding_invalid");
        }
        let (component_id, instance_id, package, feature) = match operation {
            RemoteComponentStandardToolOperation::Task { operation, request } => (
                request.component_id.as_str(),
                request.instance_id.as_str(),
                yichen_standard_tools::LLM_WORKBENCH_PACKAGE_ID,
                operation.feature_slice(),
            ),
            RemoteComponentStandardToolOperation::FilePrepareAssetReference(request) => (
                owner.component_id.as_str(),
                request.instance_id.as_str(),
                yichen_standard_tools::SYSTEM_FILE_PICKER_PACKAGE_ID,
                "file_picker.prepare_asset_reference",
            ),
            RemoteComponentStandardToolOperation::UserDataAtomicReplaceReference(_) => {
                return Err("component.user_data_bulk_binding_invalid");
            }
        };
        if component_id != owner.component_id || owner.member_id.is_none() {
            return Err("remote.component_access_denied");
        }
        let author = self
            .authors
            .manifest(component_id)
            .ok_or("component.standard_tool_scope_denied")?;
        if !author.content.tool_requirements.iter().any(|requirement| {
            yichen_standard_tools::canonical_standard_tool_package_id(&requirement.package_id)
                == package
                && requirement
                    .declared_feature_slices()
                    .any(|slice| slice == feature)
        }) {
            return Err("component.standard_tool_scope_denied");
        }
        let lease = self
            .instances
            .begin_network_operation(instance_id, owner, now)
            .map_err(|_| "remote.component_access_denied")?;
        let call = PreparedRemoteComponentStandardToolCall {
            lease,
            owner: owner.clone(),
            host: context.captured_host,
        };
        let started = Instant::now();
        let outcome = match operation {
            RemoteComponentStandardToolOperation::Task { operation, request } => {
                let ports = context
                    .workbench
                    .ok_or("remote.component_tool_adapter_unavailable")?;
                let task_type_id = request.request.get("task_type_id").and_then(Value::as_str);
                let binding = crate::component_host::standard_task_binding_for_author(
                    author,
                    &self
                        .registry
                        .snapshot()
                        .map_err(|_| "remote.component_catalog_unavailable")?
                        .catalog,
                    &context.captured_host.native.native_principal_id,
                    &context.captured_host.native.personal_workspace_id,
                    call.instance(),
                    task_type_id,
                )?
                .ok_or("component.task_adapter_unavailable")?;
                let scope = PreparedRemoteComponentTaskScope::prepare(
                    &call.host().native,
                    call.owner(),
                    &call.instance().instance_id,
                    binding,
                )?;
                let trace_hash = super::super::fingerprint(&serde_json::json!({
                    "component": call.owner().component_id,
                    "instance": call.instance().instance_id,
                    "session": call.owner().client_session_id,
                    "action": operation.sidecar_operation(), "now": now,
                }))?;
                let trace = TraceContext::root(&trace_hash[..32], &trace_hash[32..48])
                    .map_err(|_| "remote.component_trace_invalid")?;
                remote_component_task_call(
                    context.identity,
                    ports.workbench,
                    ports.assets,
                    ports.component_workbench,
                    &scope,
                    *operation,
                    trace,
                    request.request.clone(),
                )
                .map(|outcome| match outcome {
                    RemoteComponentTaskCallOutcome::Completed(value) => {
                        RemoteComponentAdapterOutcome::Complete(value)
                    }
                    RemoteComponentTaskCallOutcome::RetryableNoDispatch => {
                        RemoteComponentAdapterOutcome::RetryableNoDispatch
                    }
                })
            }
            RemoteComponentStandardToolOperation::FilePrepareAssetReference(_) => {
                Err("component.file_asset_scope_mismatch")
            }
            RemoteComponentStandardToolOperation::UserDataAtomicReplaceReference(_) => {
                Err("component.user_data_bulk_binding_invalid")
            }
        };
        if let Err(error) = context.verify_source() {
            return Err(
                if operation.is_mutation()
                    && (matches!(&outcome, Ok(RemoteComponentAdapterOutcome::Complete(_)))
                        || matches!(&outcome, Err("remote.mutation_effect_uncertain")))
                {
                    "remote.mutation_effect_uncertain"
                } else {
                    error
                },
            );
        }
        if outcome.is_ok() {
            let no_dispatch = matches!(
                &outcome,
                Ok(RemoteComponentAdapterOutcome::RetryableNoDispatch)
            );
            let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            call.lease
                .finish(now.saturating_add(elapsed))
                .map_err(|_| {
                    if operation.is_mutation() && !no_dispatch {
                        "remote.mutation_effect_uncertain"
                    } else {
                        "remote.component_state_unavailable"
                    }
                })?;
        }
        outcome
    }
}

fn task_operation(action: &str) -> Option<RemoteComponentTaskOperation> {
    match action {
        COMPONENT_LLM_WORKBENCH_TASK_SUBMIT_COMMAND => Some(RemoteComponentTaskOperation::Submit),
        COMPONENT_LLM_WORKBENCH_TASK_GET_COMMAND => Some(RemoteComponentTaskOperation::Get),
        COMPONENT_LLM_WORKBENCH_TASK_LIST_COMMAND => Some(RemoteComponentTaskOperation::List),
        COMPONENT_LLM_WORKBENCH_TASK_CANCEL_COMMAND => Some(RemoteComponentTaskOperation::Cancel),
        COMPONENT_LLM_WORKBENCH_TERMINAL_REPORT_PULL_COMMAND => {
            Some(RemoteComponentTaskOperation::ReportPull)
        }
        COMPONENT_LLM_WORKBENCH_TERMINAL_REPORT_ACK_COMMAND => {
            Some(RemoteComponentTaskOperation::ReportAck)
        }
        TASK_ADMISSION_STATUS_ACTION => Some(RemoteComponentTaskOperation::AdmissionStatus),
        _ => None,
    }
}
