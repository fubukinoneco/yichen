use std::sync::Arc;

use yichen_components::{NetworkComponentInstanceOperation, NetworkComponentInstanceOwner};
use yichen_contracts::{
    AuthenticatedTransferContext, ComponentInstanceRecord,
    ComponentUserDataAtomicReplaceReferenceRequest, ComponentUserDataDownloadOperation,
    ServerSessionEstablished, TransferActor, TransferEnqueueRequest, TransferResourceRequest,
    UnifiedTransferIdentity, UnifiedTransferState,
};
use yichen_transfer::core::{AuthorizationGuard, AuthorizationPoint, CoreError};
use yichen_transfer::{
    CanonicalTransferPurpose, CanonicalTransferTask, ComponentUserDataFinalizationIntent,
    ComponentUserDataFinalizationPhase, TaskVisibility, UserDataFinalizationClaimOutcome,
};

use crate::auth::AuthenticatedInterconnectScope;
use crate::component_member_data::MemberComponentDataOperation;
use crate::component_user_data::bulk::{
    CapturedUserDataBulkCall, UserDataBulkIntent, VerifiedUserDataBulkReplace,
};
use crate::remote_component_instances::{RemoteComponentService, SessionKey, UseKey, UseState};

use super::{RemoteComponentAdapterOutcome, RemoteComponentStandardToolContext};

/// Admission of one userdata resource through its original component use.
/// This operation lease ends at canonical intake, never at transfer completion.
pub(crate) struct PreparedRemoteComponentUserDataBulkCall<'a> {
    lease: NetworkComponentInstanceOperation,
    owner: NetworkComponentInstanceOwner,
    host: &'a AuthenticatedInterconnectScope,
    call: CapturedUserDataBulkCall,
}

impl PreparedRemoteComponentUserDataBulkCall<'_> {
    pub(crate) fn owner(&self) -> &NetworkComponentInstanceOwner {
        &self.owner
    }

    pub(crate) fn instance(&self) -> &ComponentInstanceRecord {
        self.lease.record()
    }

    pub(crate) fn host(&self) -> &AuthenticatedInterconnectScope {
        self.host
    }

    pub(crate) fn call(&self) -> &CapturedUserDataBulkCall {
        &self.call
    }

    pub(crate) fn finish(self, now: u64) -> Result<(), &'static str> {
        self.lease
            .finish(now)
            .map_err(|_| "remote.component_state_unavailable")
    }
}

/// A completed original upload and one consumed, verified business input.
/// It carries no instance lease and cannot admit a new upload or tool call.
pub(crate) struct PreparedRemoteComponentUserDataContinuation<'a> {
    host: &'a AuthenticatedInterconnectScope,
    task: CanonicalTransferTask,
    transfer_context: AuthenticatedTransferContext,
    guard: Arc<dyn AuthorizationGuard + Send + Sync>,
    replacement: VerifiedUserDataBulkReplace,
    intent: ComponentUserDataFinalizationIntent,
}

/// A readonly observation of the original task. Only an unbound intent may
/// proceed to source verification and the later confirmed dispatch claim.
pub(in crate::remote_component_instances) struct RemoteComponentUserDataObservation<'a> {
    host: &'a AuthenticatedInterconnectScope,
    task: CanonicalTransferTask,
    transfer_context: AuthenticatedTransferContext,
    guard: Arc<dyn AuthorizationGuard + Send + Sync>,
    intent: ComponentUserDataFinalizationIntent,
    phase: Option<ComponentUserDataFinalizationPhase>,
}

impl RemoteComponentUserDataObservation<'_> {
    pub(in crate::remote_component_instances) fn phase(
        &self,
    ) -> Option<ComponentUserDataFinalizationPhase> {
        self.phase
    }

    pub(in crate::remote_component_instances) fn verify_current(
        &self,
        context: &RemoteComponentStandardToolContext<'_>,
    ) -> Result<(), &'static str> {
        context.identity.check_interconnect_scope(self.host)?;
        self.guard
            .authorize(
                &self.transfer_context,
                &self.task.descriptor,
                AuthorizationPoint::RecoverReceipt,
            )
            .map_err(transfer_error)?;
        context.identity.check_interconnect_scope(self.host)
    }
}

impl RemoteComponentService {
    /// The runtime owns current publication/member/session authorization. This
    /// finite check shares the original registry/manifest/actual-port contract.
    pub(crate) fn check_component_user_data_bulk_tool(
        &self,
        context: &RemoteComponentStandardToolContext<'_>,
        component_id: &str,
        intent: UserDataBulkIntent,
    ) -> Result<(), &'static str> {
        context.verify_source()?;
        if context.member_data.is_none() || context.user_data_bulk.is_none() {
            return Err("remote.component_tool_adapter_unavailable");
        }
        let tool_id = user_data_tool_id(intent);
        let features =
            MemberComponentDataOperation::required_features_for_registered_tool_id(tool_id)
                .ok_or("component.standard_tool_scope_denied")?;
        let author = self
            .authors
            .manifest(component_id)
            .ok_or("component.standard_tool_scope_denied")?;
        if !author.content.tool_requirements.iter().any(|requirement| {
            yichen_standard_tools::canonical_standard_tool_package_id(&requirement.package_id)
                == yichen_standard_tools::COMPONENT_USER_DATA_PACKAGE_ID
                && features.iter().all(|required| {
                    requirement
                        .declared_feature_slices()
                        .any(|slice| slice == *required)
                })
        }) {
            return Err("component.standard_tool_scope_denied");
        }
        let support = self.standard_tool_support(component_id, context)?;
        if !support.ready || !support.supported_tool_ids.iter().any(|id| id == tool_id) {
            return Err("remote.component_tool_adapter_unavailable");
        }
        Ok(())
    }

    pub(crate) fn prepare_component_user_data_bulk_call<'a>(
        &self,
        context: &RemoteComponentStandardToolContext<'a>,
        established: &ServerSessionEstablished,
        request: &TransferEnqueueRequest,
        transfer_context: &AuthenticatedTransferContext,
        identity: &UnifiedTransferIdentity,
        now: u64,
    ) -> Result<PreparedRemoteComponentUserDataBulkCall<'a>, &'static str> {
        validate_bulk_capture(established, request, transfer_context, identity)?;
        let (component_id, instance_id, nonce, relative_path, intent) =
            bulk_request_binding(request)?;
        self.check_component_user_data_bulk_tool(context, component_id, intent)?;
        super::super::validate_nonce(nonce)?;
        let session = SessionKey {
            workspace: established.workspace_id.clone(),
            person: established.person_id.clone(),
            device: established.device_id.clone(),
            member: Some(established.member_id.clone()),
            nonce: nonce.to_owned(),
        };
        let owner = session.owner(component_id);
        super::super::validate_owner_context(&owner, now)?;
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
        let call = CapturedUserDataBulkCall::from_captured_owner(
            &context.captured_host.native.owner_person_id,
            &context.captured_host.native.personal_workspace_id,
            &owner,
            &transfer_context.actor,
            identity,
            instance_id,
            relative_path,
            intent,
        )?;
        Ok(PreparedRemoteComponentUserDataBulkCall {
            lease,
            owner,
            host: context.captured_host,
            call,
        })
    }

    pub(in crate::remote_component_instances) fn observe_user_data_continuation<'a>(
        &self,
        context: &RemoteComponentStandardToolContext<'a>,
        owner: &NetworkComponentInstanceOwner,
        request: &ComponentUserDataAtomicReplaceReferenceRequest,
        intent: &ComponentUserDataFinalizationIntent,
    ) -> Result<RemoteComponentUserDataObservation<'a>, &'static str> {
        request
            .validate()
            .map_err(|_| "remote.capability_arguments_invalid")?;
        owner
            .validate()
            .map_err(|_| "remote.component_access_denied")?;
        if request.component_id != owner.component_id || owner.member_id.is_none() {
            return Err("remote.component_access_denied");
        }
        intent.validate().map_err(finalization_error)?;
        if intent.client_session_id != owner.client_session_id {
            return Err("remote.idempotency_binding_invalid");
        }
        self.check_component_user_data_bulk_tool(
            context,
            &owner.component_id,
            UserDataBulkIntent::AtomicReplace,
        )?;
        let established = context
            .server_session
            .ok_or("remote.component_access_denied")?;
        if established.workspace_id != owner.workspace_id
            || established.person_id != owner.person_id
            || established.device_id != owner.device_id
            || owner.member_id.as_deref() != Some(established.member_id.as_str())
        {
            return Err("remote.component_access_denied");
        }
        let runtime = context
            .transfer_runtime
            .ok_or("remote.component_tool_adapter_unavailable")?;
        let (task, transfer_context, guard) = runtime
            .completed_component_user_data_replace_for_owner(
                context.captured_host,
                established,
                owner,
                &request.instance_id,
                &request.transfer_identity,
                &request.relative_path,
            )
            .map_err(transfer_error)?;
        validate_completed_replace(context.captured_host, owner, request, &task)?;
        if transfer_context.source_id != owner.workspace_id
            || transfer_context.actor != task.actor
            || transfer_context.session_binding != established.session_id
        {
            return Err("remote.component_access_denied");
        }
        let phase = runtime
            .observe_component_user_data_finalization(&task, &transfer_context, intent)
            .map_err(finalization_error)?;
        context.verify_source()?;
        Ok(RemoteComponentUserDataObservation {
            host: context.captured_host,
            task,
            transfer_context,
            guard,
            intent: intent.clone(),
            phase,
        })
    }

    pub(in crate::remote_component_instances) fn verify_user_data_continuation<'a>(
        &self,
        context: &RemoteComponentStandardToolContext<'a>,
        observation: RemoteComponentUserDataObservation<'a>,
        request: &ComponentUserDataAtomicReplaceReferenceRequest,
    ) -> Result<PreparedRemoteComponentUserDataContinuation<'a>, &'static str> {
        if observation.phase.is_some() {
            return Err("remote.mutation_effect_uncertain");
        }
        context
            .identity
            .check_interconnect_scope(observation.host)?;
        context.user_data_bulk.ok_or("remote.component_tool_adapter_unavailable")?;
        let runtime = context
            .transfer_runtime
            .ok_or("remote.component_tool_adapter_unavailable")?;
        // Native readonly source/receipt verification is outside the original
        // replay lock. Only that replay owner may consume this input afterward.
        let replacement = runtime.verify_completed_component_user_data_replace(
            &observation.task,
            &observation.transfer_context,
            &request.prepared_fingerprint,
            Arc::clone(&observation.guard),
        )?;
        context.verify_source()?;
        Ok(PreparedRemoteComponentUserDataContinuation {
            host: observation.host,
            task: observation.task,
            transfer_context: observation.transfer_context,
            guard: observation.guard,
            replacement,
            intent: observation.intent,
        })
    }

    pub(in crate::remote_component_instances) fn execute_user_data_continuation(
        &self,
        context: &RemoteComponentStandardToolContext<'_>,
        continuation: PreparedRemoteComponentUserDataContinuation<'_>,
        now: u64,
    ) -> Result<RemoteComponentAdapterOutcome, &'static str> {
        context
            .identity
            .check_interconnect_scope(continuation.host)?;
        continuation
            .guard
            .authorize(
                &continuation.transfer_context,
                &continuation.task.descriptor,
                AuthorizationPoint::RecoverReceipt,
            )
            .map_err(transfer_error)?;
        let stores = context
            .member_data
            .ok_or("remote.component_tool_adapter_unavailable")?;
        let runtime = context
            .transfer_runtime
            .ok_or("remote.component_tool_adapter_unavailable")?;
        let claimed = runtime
            .claim_component_user_data_finalization(
                &continuation.task,
                &continuation.transfer_context,
                &continuation.intent,
                now,
            )
            .map_err(finalization_error);
        #[cfg(test)]
        super::super::user_data_finalization_diagnostic("claim", &claimed);
        let claim = match claimed? {
            UserDataFinalizationClaimOutcome::Dispatch(claim) => claim,
            UserDataFinalizationClaimOutcome::Existing(phase) => {
                continuation
                    .guard
                    .authorize(
                        &continuation.transfer_context,
                        &continuation.task.descriptor,
                        AuthorizationPoint::RecoverReceipt,
                    )
                    .map_err(transfer_error)?;
                context
                    .identity
                    .check_interconnect_scope(continuation.host)?;
                return phase_outcome(phase);
            }
        };
        let outcome = stores
            .user_data
            .atomic_replace_member_verified(continuation.replacement);
        #[cfg(test)]
        super::super::user_data_finalization_diagnostic("atomic", &outcome);
        let phase = match &outcome {
            Ok(_) => ComponentUserDataFinalizationPhase::Applied,
            // These two original try_lock failures precede all filesystem IO.
            Err(error) if is_known_no_effect_data_error(error) => {
                ComponentUserDataFinalizationPhase::NotApplied
            }
            Err(_) => return Err("remote.mutation_effect_uncertain"),
        };
        let finished = runtime
            .finish_component_user_data_finalization(&claim, phase, now)
            .map_err(|_| "remote.mutation_effect_uncertain");
        #[cfg(test)]
        super::super::user_data_finalization_diagnostic("fact_finish", &finished);
        finished?;
        let current = context
            .identity
            .check_interconnect_scope(continuation.host)
            .and_then(|_| {
                continuation
                    .guard
                    .authorize(
                        &continuation.transfer_context,
                        &continuation.task.descriptor,
                        AuthorizationPoint::RecoverReceipt,
                    )
                    .map_err(transfer_error)
            });
        if let Err(error) = current {
            return Err(
                if outcome.is_ok() || matches!(&outcome, Err("remote.mutation_effect_uncertain")) {
                    "remote.mutation_effect_uncertain"
                } else {
                    error
                },
            );
        }
        super::super::value(&outcome?)
            .map(RemoteComponentAdapterOutcome::Complete)
            .map_err(|_| "remote.mutation_effect_uncertain")
    }
}

pub(super) fn is_bulk_tool(tool_id: &str) -> bool {
    [
        UserDataBulkIntent::Read,
        UserDataBulkIntent::List,
        UserDataBulkIntent::AtomicReplace,
    ]
    .into_iter()
    .any(|intent| user_data_tool_id(intent) == tool_id)
}

fn user_data_tool_id(intent: UserDataBulkIntent) -> &'static str {
    match intent {
        UserDataBulkIntent::Read => yichen_standard_tools::COMPONENT_USER_DATA_READ_TOOL_ID,
        UserDataBulkIntent::List => yichen_standard_tools::COMPONENT_USER_DATA_LIST_TOOL_ID,
        UserDataBulkIntent::AtomicReplace => {
            yichen_standard_tools::COMPONENT_USER_DATA_ATOMIC_REPLACE_TOOL_ID
        }
    }
}

fn bulk_request_binding(
    request: &TransferEnqueueRequest,
) -> Result<(&str, &str, &str, &str, UserDataBulkIntent), &'static str> {
    match &request.resource {
        TransferResourceRequest::ComponentUserDataDownload {
            component_id,
            instance_id,
            client_session_id,
            relative_path,
            operation,
            ..
        } => Ok((
            component_id,
            instance_id,
            client_session_id,
            relative_path,
            match operation {
                ComponentUserDataDownloadOperation::Read => UserDataBulkIntent::Read,
                ComponentUserDataDownloadOperation::List => UserDataBulkIntent::List,
            },
        )),
        TransferResourceRequest::ComponentUserDataAtomicReplaceUpload {
            component_id,
            instance_id,
            client_session_id,
            relative_path,
            ..
        } => Ok((
            component_id,
            instance_id,
            client_session_id,
            relative_path,
            UserDataBulkIntent::AtomicReplace,
        )),
        _ => Err("component.user_data_bulk_binding_invalid"),
    }
}

fn validate_bulk_capture(
    established: &ServerSessionEstablished,
    request: &TransferEnqueueRequest,
    context: &AuthenticatedTransferContext,
    identity: &UnifiedTransferIdentity,
) -> Result<(), &'static str> {
    request
        .validate()
        .map_err(|_| "remote.capability_arguments_invalid")?;
    context
        .validate()
        .map_err(|_| "remote.component_access_denied")?;
    identity
        .validate()
        .map_err(|_| "component.user_data_bulk_binding_invalid")?;
    bulk_request_binding(request)?;
    if identity.source_id != established.workspace_id
        || identity.idempotency_key != request.operation_id
        || context.source_id != established.workspace_id
        || context.session_binding != established.session_id
        || context.actor
            != (TransferActor::ServerMember {
                member_id: established.member_id.clone(),
                device_id: established.device_id.clone(),
            })
    {
        return Err("remote.component_access_denied");
    }
    Ok(())
}

fn validate_completed_replace(
    host: &AuthenticatedInterconnectScope,
    owner: &NetworkComponentInstanceOwner,
    request: &ComponentUserDataAtomicReplaceReferenceRequest,
    task: &CanonicalTransferTask,
) -> Result<(), &'static str> {
    let member = owner
        .member_id
        .as_ref()
        .ok_or("remote.component_access_denied")?;
    let purpose = task
        .purpose
        .as_ref()
        .ok_or("component.user_data_bulk_binding_invalid")?;
    purpose
        .validate_task(&task.descriptor, &task.actor)
        .map_err(|_| "component.user_data_bulk_binding_invalid")?;
    let CanonicalTransferPurpose::ComponentUserDataAtomicReplaceUpload(binding) = purpose else {
        return Err("component.user_data_bulk_binding_invalid");
    };
    if task.descriptor.identity != request.transfer_identity
        || task.descriptor.identity.source_id != owner.workspace_id
        || task.actor
            != (TransferActor::ServerMember {
                member_id: member.clone(),
                device_id: owner.device_id.clone(),
            })
        || task.visibility != TaskVisibility::Shared
        || binding.host_owner_person_id != host.native.owner_person_id
        || binding.host_personal_workspace_id != host.native.personal_workspace_id
        || binding.member_id != *member
        || binding.component_id != owner.component_id
        || binding.originating_instance_id != request.instance_id
        || binding.relative_path != request.relative_path
        || task.progress.state != UnifiedTransferState::Completed
    {
        return Err("component.user_data_bulk_binding_invalid");
    }
    let receipt = task
        .receipt
        .as_ref()
        .ok_or("component.user_data_bulk_source_unavailable")?;
    receipt
        .validate()
        .map_err(|_| "component.user_data_bulk_binding_invalid")?;
    if receipt.identity != task.descriptor.identity
        || receipt.actor != task.actor
        || receipt.object != task.descriptor.sink
        || receipt.size_bytes != task.descriptor.total_bytes
        || receipt.storage_owner != binding.host_personal_workspace_id
        || task.descriptor.expected_sha256.as_deref() != Some(receipt.sha256.as_str())
        || task.progress.verified_sha256.as_deref() != Some(receipt.sha256.as_str())
        || task.progress.verified_bytes != receipt.size_bytes
    {
        return Err("component.user_data_bulk_binding_invalid");
    }
    Ok(())
}

fn transfer_error(error: CoreError) -> &'static str {
    match error {
        CoreError::AuthorizationDenied | CoreError::Revoked => "remote.component_access_denied",
        CoreError::EffectUncertain => "remote.mutation_effect_uncertain",
        _ => "component.user_data_bulk_source_unavailable",
    }
}

fn finalization_error(error: CoreError) -> &'static str {
    match error {
        CoreError::Conflict => "remote.idempotency_conflict",
        other => transfer_error(other),
    }
}

pub(in crate::remote_component_instances) fn phase_outcome(
    phase: ComponentUserDataFinalizationPhase,
) -> Result<RemoteComponentAdapterOutcome, &'static str> {
    match phase {
        ComponentUserDataFinalizationPhase::Applied => Ok(RemoteComponentAdapterOutcome::Complete(
            serde_json::json!({"applied":true}),
        )),
        ComponentUserDataFinalizationPhase::Dispatching => Err("remote.mutation_effect_uncertain"),
        ComponentUserDataFinalizationPhase::NotApplied => Err("remote.idempotency_expired"),
    }
}

fn is_known_no_effect_data_error(error: &str) -> bool {
    matches!(
        error,
        "component.user_data_busy" | "component.user_data_state_unavailable"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use yichen_contracts::{ServerSessionState, TransferObjectRef, TransferReceiverIntent};

    fn capture() -> (
        ServerSessionEstablished,
        TransferEnqueueRequest,
        AuthenticatedTransferContext,
        UnifiedTransferIdentity,
    ) {
        let session = ServerSessionEstablished {
            session_id: "1".repeat(32),
            server_id: "2".repeat(32),
            workspace_id: "3".repeat(32),
            member_id: "4".repeat(32),
            person_id: "5".repeat(64),
            device_id: "6".repeat(32),
            state: ServerSessionState::Active,
            policy_generation: 1,
            created_at_unix_ms: 1,
            idle_expires_at_unix_ms: 100,
            expires_at_unix_ms: 200,
        };
        let request = TransferEnqueueRequest {
            operation_id: "7".repeat(32),
            chunk_bytes: yichen_contracts::TRANSFER_CHUNK_BYTES,
            resource: TransferResourceRequest::ComponentUserDataDownload {
                component_id: "yichen.entry_wordbook".into(),
                instance_id: "original-instance".into(),
                client_session_id: "8".repeat(32),
                relative_path: "saved.json".into(),
                operation: ComponentUserDataDownloadOperation::Read,
                receiver: TransferReceiverIntent {
                    preparation_id: "native-receiver".into(),
                    device_id: session.device_id.clone(),
                    storage_owner: session.person_id.clone(),
                    destination: TransferObjectRef {
                        domain: "system.local_file_manager".into(),
                        object_id: "private-result".into(),
                        version: "original-native-entity".into(),
                        binding_generation: 1,
                    },
                },
            },
        };
        let context = AuthenticatedTransferContext {
            source_id: session.workspace_id.clone(),
            session_binding: session.session_id.clone(),
            connection_epoch: 1,
            actor: TransferActor::ServerMember {
                member_id: session.member_id.clone(),
                device_id: session.device_id.clone(),
            },
        };
        let identity = UnifiedTransferIdentity {
            protocol_version: 1,
            source_id: session.workspace_id.clone(),
            transfer_id: "original-userdata-operation".into(),
            idempotency_key: request.operation_id.clone(),
        };
        (session, request, context, identity)
    }

    #[test]
    fn bulk_capture_requires_original_operation_and_authenticated_actor_not_view_nonce() {
        let (session, request, context, identity) = capture();
        assert!(validate_bulk_capture(&session, &request, &context, &identity).is_ok());
        let mut wrong = identity.clone();
        wrong.idempotency_key = "9".repeat(32);
        assert!(validate_bulk_capture(&session, &request, &context, &wrong).is_err());
        wrong = identity.clone();
        wrong.source_id = "a".repeat(32);
        assert!(validate_bulk_capture(&session, &request, &context, &wrong).is_err());
        let mut wrong = context.clone();
        wrong.actor = TransferActor::ServerMember {
            member_id: "a".repeat(32),
            device_id: session.device_id.clone(),
        };
        assert!(validate_bulk_capture(&session, &request, &wrong, &identity).is_err());
        wrong = context.clone();
        wrong.actor = TransferActor::ServerMember {
            member_id: session.member_id.clone(),
            device_id: "a".repeat(32),
        };
        assert!(validate_bulk_capture(&session, &request, &wrong, &identity).is_err());
        wrong = context.clone();
        wrong.session_binding = "8".repeat(32);
        assert!(validate_bulk_capture(&session, &request, &wrong, &identity).is_err());
    }

    #[test]
    fn bulk_intents_require_the_original_exact_data_tool_not_file_asset_authority() {
        use yichen_standard_tools as tools;
        for (intent, tool_id) in [
            (
                UserDataBulkIntent::Read,
                tools::COMPONENT_USER_DATA_READ_TOOL_ID,
            ),
            (
                UserDataBulkIntent::List,
                tools::COMPONENT_USER_DATA_LIST_TOOL_ID,
            ),
            (
                UserDataBulkIntent::AtomicReplace,
                tools::COMPONENT_USER_DATA_ATOMIC_REPLACE_TOOL_ID,
            ),
        ] {
            assert_eq!(user_data_tool_id(intent), tool_id);
            assert!(is_bulk_tool(tool_id));
            assert!(
                MemberComponentDataOperation::required_features_for_registered_tool_id(tool_id)
                    .is_some()
            );
        }
        assert!(!is_bulk_tool(
            tools::SYSTEM_FILE_PICKER_PREPARE_ASSET_TOOL_ID
        ));
        assert!(!is_bulk_tool(tools::COMPONENT_USER_DATA_DELETE_TOOL_ID));
        let (_, mut request, _, _) = capture();
        request.resource = TransferResourceRequest::ComponentAssetUpload {
            component_id: "yichen.entry_wordbook".into(),
            instance_id: "original-instance".into(),
            client_session_id: "8".repeat(32),
            asset_id: "asset".into(),
            display_name: "input.json".into(),
            source: TransferObjectRef {
                domain: "system.local_file_manager".into(),
                object_id: "input".into(),
                version: "original".into(),
                binding_generation: 1,
            },
            total_bytes: 1,
        };
        assert_eq!(
            bulk_request_binding(&request),
            Err("component.user_data_bulk_binding_invalid")
        );
    }

    #[test]
    fn fixed_reference_is_a_strict_mutation_on_the_original_replay_not_a_cleanup_action() {
        let (_, _, _, identity) = capture();
        let action = "component.user_data_atomic_replace_reference";
        let arguments = json!({"client_session_id":"8".repeat(32),"mutation_sequence":17,
            "request":{"contract_version":1,"component_id":"yichen.entry_wordbook",
                "instance_id":"original-instance","relative_path":"saved.json",
                "transfer_identity":identity,"prepared_fingerprint":"a".repeat(64)}});
        let (nonce, sequence, operation) =
            crate::remote_component_instances::parse_operation(action, arguments.clone()).unwrap();
        assert_eq!(nonce, "8".repeat(32));
        assert_eq!(sequence, Some(17));
        assert!(operation.is_mutation());
        assert!(operation.uses_external_adapter());
        assert!(operation.can_replay_retired());
        assert!(operation.user_data_reference_request().is_some());
        assert!(operation.asset_reference_request().is_none());
        assert!(!crate::remote_component_instances::is_cleanup_action(
            action
        ));
        for (field, extra) in [
            ("member_id", json!("4".repeat(32))),
            ("member_projection", json!({})),
            ("path", json!("C:/owner/private.json")),
            ("bytes", json!([1, 2, 3])),
        ] {
            let mut invalid = arguments.clone();
            invalid["request"][field] = extra;
            assert!(crate::remote_component_instances::parse_operation(action, invalid).is_err());
        }
    }

    #[test]
    fn only_original_pre_io_lock_failures_prove_not_applied() {
        assert!(is_known_no_effect_data_error("component.user_data_busy"));
        assert!(is_known_no_effect_data_error(
            "component.user_data_state_unavailable"
        ));
        for error in [
            "component.user_data_write_failed",
            "remote.operation_pending",
            "remote.mutation_effect_uncertain",
            "component.user_data_path_unsafe",
        ] {
            assert!(!is_known_no_effect_data_error(error));
        }
        assert!(
            matches!(phase_outcome(ComponentUserDataFinalizationPhase::Applied),
            Ok(RemoteComponentAdapterOutcome::Complete(value)) if value == json!({"applied":true}))
        );
        assert!(matches!(
            phase_outcome(ComponentUserDataFinalizationPhase::Dispatching),
            Err("remote.mutation_effect_uncertain")
        ));
        assert!(matches!(
            phase_outcome(ComponentUserDataFinalizationPhase::NotApplied),
            Err("remote.idempotency_expired")
        ));
    }
}
