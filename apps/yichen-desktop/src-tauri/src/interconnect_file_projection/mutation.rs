//! Authenticated member mutations and queries of the original operation.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tauri::Manager;
use yichen_contracts::{
    ErrorEnvelope, IdempotencyContext, IdempotencyResultOrigin, LocalFileEffectReceipt,
    LocalFileEffectState, LocalFileListRequest, LocalFileMutation, LocalFileMutationRequest,
    LocalFileMutationSubmission, LocalFileViewLease, RemoteAuthenticatedSession,
    RemoteAuthenticatedSessionKind, RemoteRequestEffect, RemoteRequestEnvelope, RemoteWireResponse,
    ServerLicense, ServerSessionEstablished, WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
    WorkspacePageDeclaration, WorkspaceRemoteResourceRequest, WorkspaceRemoteResourceResult,
};

use super::{CONTENT_ID, ServerHostContext, require_service};

pub(super) const MUTATE: &str = "local_files.mutate";
pub(super) const LOOKUP_EFFECT: &str = "local_files.lookup_effect";
pub(super) const LOOKUP_MOVE_ACCEPTANCE: &str = "local_files.lookup_move_acceptance";

pub(super) fn is_operation(operation: &str) -> bool {
    matches!(operation, MUTATE | LOOKUP_EFFECT | LOOKUP_MOVE_ACCEPTANCE)
}

enum MemberRequest {
    Mutate {
        request: LocalFileMutationRequest,
        receipt_scope: String,
    },
    LookupEffect {
        operation_id: String,
        receipt_scope: String,
    },
    LookupMoveAcceptance {
        operation_id: String,
        receipt_scope: String,
    },
}

impl MemberRequest {
    fn parse(resource: &WorkspaceRemoteResourceRequest) -> Result<Self, &'static str> {
        if resource.content_id != CONTENT_ID {
            return Err("remote.resource_binding_invalid");
        }
        // The known route determines effect, before the client's claim is used.
        let effect = match resource.operation.as_str() {
            MUTATE => RemoteRequestEffect::Mutation,
            LOOKUP_EFFECT | LOOKUP_MOVE_ACCEPTANCE => RemoteRequestEffect::ReadOnly,
            _ => return Err("remote.unsupported_operation"),
        };
        if resource.effect != effect {
            return Err("remote.resource_binding_invalid");
        }
        resource
            .validate()
            .map_err(|_| "remote.resource_request_invalid")?;
        let mut arguments = resource.arguments.clone();
        let receipt_scope = arguments
            .as_object_mut()
            .and_then(|arguments| arguments.remove("receipt_scope"))
            .and_then(|value| value.as_str().map(str::to_owned))
            .ok_or("remote.resource_request_invalid")?;
        check_scope_value(&receipt_scope).map_err(|_| "remote.resource_request_invalid")?;
        match resource.operation.as_str() {
            MUTATE => {
                let request: LocalFileMutationRequest = serde_json::from_value(arguments)
                    .map_err(|_| "remote.resource_request_invalid")?;
                if Some(request.operation_id.as_str()) != resource.idempotency_key.as_deref() {
                    return Err("remote.idempotency_binding_invalid");
                }
                match &request.mutation {
                    LocalFileMutation::CreateFile { parent_ref, .. }
                    | LocalFileMutation::Mkdir { parent_ref, .. } => check_reference(parent_ref)?,
                    LocalFileMutation::MoveRename {
                        source_ref,
                        parent_ref,
                        ..
                    } => {
                        check_reference(source_ref)?;
                        check_reference(parent_ref)?;
                    }
                    LocalFileMutation::Delete { entry_ref, .. } => check_reference(entry_ref)?,
                }
                // Name/revision/TTL/policy failures belong to the original
                // domain admission, not a fabricated transport refusal receipt.
                Ok(Self::Mutate {
                    request,
                    receipt_scope,
                })
            }
            LOOKUP_EFFECT | LOOKUP_MOVE_ACCEPTANCE => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Lookup {
                    operation_id: String,
                }
                let request: Lookup = serde_json::from_value(arguments)
                    .map_err(|_| "remote.resource_request_invalid")?;
                IdempotencyContext::new(
                    request.operation_id.clone(),
                    "1".repeat(64),
                    WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
                )
                .map_err(|_| "remote.resource_request_invalid")?;
                if resource.operation == LOOKUP_MOVE_ACCEPTANCE {
                    Ok(Self::LookupMoveAcceptance {
                        operation_id: request.operation_id,
                        receipt_scope,
                    })
                } else {
                    Ok(Self::LookupEffect {
                        operation_id: request.operation_id,
                        receipt_scope,
                    })
                }
            }
            _ => Err("remote.unsupported_operation"),
        }
    }

    fn effect(&self) -> RemoteRequestEffect {
        match self {
            Self::Mutate { .. } => RemoteRequestEffect::Mutation,
            Self::LookupEffect { .. } | Self::LookupMoveAcceptance { .. } => {
                RemoteRequestEffect::ReadOnly
            }
        }
    }

    fn operation_id(&self) -> &str {
        match self {
            Self::Mutate { request, .. } => &request.operation_id,
            Self::LookupEffect { operation_id, .. }
            | Self::LookupMoveAcceptance { operation_id, .. } => operation_id,
        }
    }

    fn receipt_scope(&self) -> &str {
        match self {
            Self::Mutate { receipt_scope, .. }
            | Self::LookupEffect { receipt_scope, .. }
            | Self::LookupMoveAcceptance { receipt_scope, .. } => receipt_scope,
        }
    }

    fn check_data(&self, data: &Value) -> Result<(), &'static str> {
        if matches!(self, Self::LookupMoveAcceptance { .. }) {
            if data.is_null() {
                return Ok(());
            }
            let task: yichen_contracts::TransferTaskStatus =
                serde_json::from_value(data.clone())
                    .map_err(|_| "remote.resource_response_invalid")?;
            if task.identity.idempotency_key != self.operation_id()
                || task.accepted_sequence == 0
                || task.revision == 0
                || task.verified_bytes > task.total_bytes
                || task.sent_bytes > task.total_bytes
                || task.owner.is_some()
                || task.can_cancel
                || task.direction != yichen_contracts::TransferDirection::LocalCopy
                || task.category != yichen_contracts::TransferTaskCategory::File
            {
                return Err("remote.resource_response_binding_invalid");
            }
            return task
                .identity
                .validate()
                .map_err(|_| "remote.resource_response_invalid");
        }
        if matches!(self, Self::LookupEffect { .. }) && data.is_null() {
            // Absence is a lookup result, never evidence to replay a new op.
            return Ok(());
        }
        let receipt: LocalFileEffectReceipt = if matches!(self, Self::Mutate { .. }) {
            // Flattened DTO decoding does not retain the receipt's unknown-field
            // guard. Remove only the approved extension, then reuse that guard.
            let mut fields = data
                .as_object()
                .cloned()
                .ok_or("remote.resource_response_invalid")?;
            let accepted_transfer = fields
                .remove("accepted_transfer")
                .map(serde_json::from_value::<Option<yichen_contracts::TransferTaskStatus>>)
                .transpose()
                .map_err(|_| "remote.resource_response_invalid")?
                .flatten();
            let effect = serde_json::from_value(Value::Object(fields))
                .map_err(|_| "remote.resource_response_invalid")?;
            let submission = LocalFileMutationSubmission {
                effect,
                accepted_transfer,
            };
            if let Some(task) = &submission.accepted_transfer {
                if !matches!(self, Self::Mutate { request, .. }
                    if matches!(&request.mutation, LocalFileMutation::MoveRename { .. }))
                    || task.identity.idempotency_key != self.operation_id()
                    || task.accepted_sequence == 0
                    || task.revision == 0
                    || task.verified_bytes > task.total_bytes
                    || task.sent_bytes > task.total_bytes
                    || task.owner.is_some()
                    || task.can_cancel
                    || task.direction != yichen_contracts::TransferDirection::LocalCopy
                    || task.category != yichen_contracts::TransferTaskCategory::File
                {
                    return Err("remote.resource_response_binding_invalid");
                }
                task.identity
                    .validate()
                    .map_err(|_| "remote.resource_response_invalid")?;
            }
            submission.effect
        } else {
            serde_json::from_value(data.clone()).map_err(|_| "remote.resource_response_invalid")?
        };
        if receipt.operation_id != self.operation_id()
            || receipt.accepted_sequence == Some(0)
            || receipt.entry.is_some()
            || receipt.recycle_id.is_some()
        {
            return Err("remote.resource_response_binding_invalid");
        }
        let refused = matches!(
            receipt.state,
            LocalFileEffectState::Rejected
                | LocalFileEffectState::Restored
                | LocalFileEffectState::Partial
        );
        if refused != receipt.failure.is_some() {
            return Err("remote.resource_response_invalid");
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScopedViewLease {
    pub(super) view: LocalFileViewLease,
    pub(super) receipt_scope: String,
}

impl ScopedViewLease {
    pub(super) fn validate(&self) -> Result<(), &'static str> {
        self.view
            .validate()
            .map_err(|_| "remote.resource_response_invalid")?;
        check_scope_value(&self.receipt_scope).map_err(|_| "remote.resource_response_invalid")
    }
}

fn check_scope_value(value: &str) -> Result<(), &'static str> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("remote.resource_binding_invalid");
    }
    Ok(())
}

pub(super) fn receipt_scope(
    license: &ServerLicense,
    workspace_id: &str,
    server_id: &str,
    member_id: &str,
    device_id: &str,
) -> Result<String, &'static str> {
    if workspace_id != license.claims.workspace_id || server_id != license.claims.server_id {
        return Err("remote.resource_binding_invalid");
    }
    // This snapshot correlates an operation's receipt, never grants authority
    // or partitions the member's durable data/FIFO by device or session token.
    let stable_source = [
        "yichen.local_files.receipt_scope.v1",
        workspace_id,
        server_id,
        license.claims.tls_certificate_sha256.as_str(),
        member_id,
        device_id,
    ];
    let bytes =
        serde_json::to_vec(&stable_source).map_err(|_| "remote.resource_binding_invalid")?;
    Ok(super::super::hex(&Sha256::digest(bytes)))
}

pub(super) fn authenticated_receipt_scope(
    resource: &WorkspaceRemoteResourceRequest,
    session: &RemoteAuthenticatedSession,
    license: &ServerLicense,
) -> Result<String, &'static str> {
    session
        .validate()
        .map_err(|_| "remote.authentication_binding_invalid")?;
    if session.kind != RemoteAuthenticatedSessionKind::ServerMember
        || resource.workspace_id != session.workspace_id
    {
        return Err("remote.authentication_binding_invalid");
    }
    let current = receipt_scope(
        license,
        &session.workspace_id,
        session
            .server_id
            .as_deref()
            .ok_or("remote.authentication_binding_invalid")?,
        session
            .member_id
            .as_deref()
            .ok_or("remote.authentication_binding_invalid")?,
        &session.device_id,
    )?;
    if is_operation(&resource.operation)
        && MemberRequest::parse(resource)?.receipt_scope() != current
    {
        return Err("remote.request_context_changed");
    }
    Ok(current)
}

pub(super) fn check_scoped_view_result(
    result: &WorkspaceRemoteResourceResult,
    expected_scope: &str,
) -> Result<(), &'static str> {
    let view: ScopedViewLease = serde_json::from_value(result.data.clone())
        .map_err(|_| "remote.resource_response_invalid")?;
    view.validate()?;
    if view.receipt_scope != expected_scope {
        return Err("remote.resource_response_binding_invalid");
    }
    Ok(())
}

pub(super) fn bound_response(
    request: &RemoteRequestEnvelope<Value>,
    response: RemoteWireResponse,
) -> Result<Result<Value, ErrorEnvelope>, &'static str> {
    // The shared Session validator already owns request/trace/version/key
    // binding; its top-level Failure variant additionally needs original trace.
    if let RemoteWireResponse::Failure { error } = &response {
        error.validate().map_err(|_| "remote.response_invalid")?;
        if error.trace_id != request.trace.trace_id {
            return Err("remote.response_binding_invalid");
        }
    }
    match yichen_interconnect::client::session_response(request, response) {
        Ok(data) => Ok(Ok(data)),
        Err(yichen_interconnect::client::ClientError::Remote(error)) => Ok(Err(*error)),
        Err(yichen_interconnect::client::ClientError::Local(code)) => Err(code),
    }
}

fn check_reference(reference: &str) -> Result<(), &'static str> {
    LocalFileListRequest {
        directory_ref: reference.into(),
        cursor: None,
        page_size: 1,
    }
    .validate()
    .map_err(|_| "remote.resource_request_invalid")
}

pub(super) fn policy(
    resource: &WorkspaceRemoteResourceRequest,
) -> Result<(&'static str, RemoteRequestEffect), &'static str> {
    Ok(("workspace.read", MemberRequest::parse(resource)?.effect()))
}

pub(super) fn invoke(
    context: &ServerHostContext,
    session: &ServerSessionEstablished,
    page: &WorkspacePageDeclaration,
    resource: &WorkspaceRemoteResourceRequest,
) -> Result<(Value, Option<IdempotencyResultOrigin>), &'static str> {
    let request = MemberRequest::parse(resource)?;
    require_service(page, &session.workspace_id, &resource.workspace_id)?;
    let source = context
        .file_source
        .as_ref()
        .ok_or("local_files.unavailable")?;
    // This captures and currently qualifies the actual authenticated A1
    // member/device. It never invokes the native-owner command adapter.
    let domain = source.for_session(session)?;
    domain
        .validate_current_scope()
        .map_err(crate::local_file_commands::error_code)?;
    let current_scope = receipt_scope(
        &source.license,
        &session.workspace_id,
        &session.server_id,
        &session.member_id,
        &session.device_id,
    )?;
    if request.receipt_scope() != current_scope {
        return Err("remote.request_context_changed");
    }
    let now = crate::ipc::unix_time_ms()?.max(1);
    let result = match &request {
        MemberRequest::Mutate { request, .. } => {
            let cross_volume =
                match domain
                    .manager
                    .is_cross_volume_move_request(&domain.actor, request, now)
                {
                    Ok(value) => value,
                    Err(
                        yichen_local_files::FileError::InvalidRequest
                        | yichen_local_files::FileError::Denied
                        | yichen_local_files::FileError::NotFound
                        | yichen_local_files::FileError::StaleReference
                        | yichen_local_files::FileError::Conflict
                        | yichen_local_files::FileError::Unavailable
                        | yichen_local_files::FileError::SourceUnsupported
                        | yichen_local_files::FileError::SourceUnavailable
                        | yichen_local_files::FileError::LimitExceeded,
                    ) => false,
                    Err(error) => return Err(crate::local_file_commands::error_code(error)),
                };
            let submission = if cross_volume {
                let epoch = super::connection_epoch(&source.scope);
                let transfer_context = yichen_contracts::AuthenticatedTransferContext {
                    source_id: session.workspace_id.clone(),
                    actor: yichen_contracts::TransferActor::ServerMember {
                        member_id: session.member_id.clone(),
                        device_id: session.device_id.clone(),
                    },
                    session_binding: session.session_id.clone(),
                    connection_epoch: epoch,
                };
                source
                    .app
                    .state::<super::super::DesktopTransferHostState>()
                    .local_copy_for_captured(
                        &source.app,
                        &source.scope,
                        domain.clone(),
                        transfer_context,
                    )
                    .and_then(|runtime| runtime.submit(request, now))
                    .map_err(super::super::move_core_error)
            } else {
                domain
                    .manager
                    .mutate_authenticated_member_receipted(&domain.actor, request, now)
                    .map(|effect| LocalFileMutationSubmission {
                        effect,
                        accepted_transfer: None,
                    })
            };
            submission.map(serde_json::to_value)
        }
        MemberRequest::LookupEffect { operation_id, .. } => domain
            .manager
            .lookup_effect(&domain.actor, operation_id)
            .map(serde_json::to_value),
        MemberRequest::LookupMoveAcceptance { operation_id, .. } => {
            let transfer_context = yichen_contracts::AuthenticatedTransferContext {
                source_id: session.workspace_id.clone(),
                actor: yichen_contracts::TransferActor::ServerMember {
                    member_id: session.member_id.clone(),
                    device_id: session.device_id.clone(),
                },
                session_binding: session.session_id.clone(),
                connection_epoch: super::connection_epoch(&source.scope),
            };
            source
                .app
                .state::<super::super::DesktopTransferHostState>()
                .local_copy_for_captured(
                    &source.app,
                    &source.scope,
                    domain.clone(),
                    transfer_context,
                )
                .and_then(|runtime| runtime.lookup_accepted(operation_id, now))
                .map_err(super::super::move_core_error)
                .map(serde_json::to_value)
        }
    };
    if result.is_ok() {
        let after = source.check_current_source().and_then(|_| {
            domain
                .validate_current_scope()
                .map_err(crate::local_file_commands::error_code)
        });
        after.map_err(|code| {
            if request.effect() == RemoteRequestEffect::Mutation {
                "local_files.effect_uncertain"
            } else {
                code
            }
        })?;
    }
    let result = WorkspaceRemoteResourceResult {
        content_id: resource.content_id.clone(),
        operation: resource.operation.clone(),
        data: result
            .map_err(crate::local_file_commands::error_code)?
            .map_err(|_| "remote.resource_response_invalid")?,
    };
    result
        .validate()
        .map_err(|_| "remote.resource_response_invalid")?;
    request.check_data(&result.data)?;
    // Executed describes this original-key domain invocation. The original
    // effect state/sequence, not this transport tag, proves native execution.
    let origin = (request.effect() == RemoteRequestEffect::Mutation)
        .then_some(IdempotencyResultOrigin::Executed);
    Ok((result.data, origin))
}

pub(super) fn check_result(
    resource: &WorkspaceRemoteResourceRequest,
    result: &WorkspaceRemoteResourceResult,
) -> Result<(), &'static str> {
    let request = MemberRequest::parse(resource)?;
    result
        .validate()
        .map_err(|_| "remote.resource_response_invalid")?;
    if result.content_id != resource.content_id || result.operation != resource.operation {
        return Err("remote.resource_response_binding_invalid");
    }
    request.check_data(&result.data)?;
    let task_value = if matches!(request, MemberRequest::LookupMoveAcceptance { .. }) {
        Some(&result.data)
    } else if matches!(request, MemberRequest::Mutate { .. }) {
        result.data.get("accepted_transfer")
    } else {
        None
    };
    if let Some(value) = task_value.filter(|value| !value.is_null()) {
        let task: yichen_contracts::TransferTaskStatus = serde_json::from_value(value.clone())
            .map_err(|_| "remote.resource_response_invalid")?;
        if task.identity.source_id != resource.workspace_id {
            return Err("remote.resource_response_binding_invalid");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use yichen_contracts::{LocalFileEffectFailure, LocalFileEntryKind, LocalFileEntryView};

    fn operation_id() -> String {
        "1".repeat(32)
    }

    fn mutation(mutation: LocalFileMutation) -> WorkspaceRemoteResourceRequest {
        let mut arguments = serde_json::to_value(LocalFileMutationRequest {
            operation_id: operation_id(),
            mutation,
        })
        .unwrap();
        arguments["receipt_scope"] = "d".repeat(64).into();
        WorkspaceRemoteResourceRequest {
            workspace_id: "workspace-fixture".into(),
            content_id: CONTENT_ID.into(),
            operation: MUTATE.into(),
            effect: RemoteRequestEffect::Mutation,
            idempotency_key: Some(operation_id()),
            arguments,
        }
    }

    fn mkdir() -> WorkspaceRemoteResourceRequest {
        mutation(LocalFileMutation::Mkdir {
            parent_ref: "a".repeat(64),
            name: "child".into(),
        })
    }

    fn lookup() -> WorkspaceRemoteResourceRequest {
        WorkspaceRemoteResourceRequest {
            workspace_id: "workspace-fixture".into(),
            content_id: CONTENT_ID.into(),
            operation: LOOKUP_EFFECT.into(),
            effect: RemoteRequestEffect::ReadOnly,
            idempotency_key: None,
            arguments: json!({ "operation_id": operation_id(), "receipt_scope": "d".repeat(64) }),
        }
    }

    fn receipt(state: LocalFileEffectState, sequence: Option<u64>) -> LocalFileEffectReceipt {
        LocalFileEffectReceipt {
            operation_id: operation_id(),
            state,
            accepted_sequence: sequence,
            failure: matches!(
                state,
                LocalFileEffectState::Rejected | LocalFileEffectState::Restored
            )
            .then_some(LocalFileEffectFailure::Denied),
            entry: None,
            recycle_id: None,
        }
    }

    fn result(
        request: &WorkspaceRemoteResourceRequest,
        receipt: &LocalFileEffectReceipt,
    ) -> WorkspaceRemoteResourceResult {
        WorkspaceRemoteResourceResult {
            content_id: request.content_id.clone(),
            operation: request.operation.clone(),
            data: serde_json::to_value(receipt).unwrap(),
        }
    }

    #[test]
    fn route_not_client_claim_determines_effect_without_an_actor() {
        for action in [
            LocalFileMutation::CreateFile {
                parent_ref: "a".repeat(64),
                name: "empty".into(),
            },
            LocalFileMutation::Mkdir {
                parent_ref: "a".repeat(64),
                name: "child".into(),
            },
            LocalFileMutation::MoveRename {
                source_ref: "b".repeat(64),
                expected_revision: "c".repeat(64),
                parent_ref: "a".repeat(64),
                name: "renamed".into(),
            },
            LocalFileMutation::Delete {
                entry_ref: "b".repeat(64),
                expected_revision: "c".repeat(64),
            },
        ] {
            let request = mutation(action);
            assert_eq!(
                policy(&request),
                Ok(("workspace.read", RemoteRequestEffect::Mutation))
            );
            let mut wrong = request;
            wrong.effect = RemoteRequestEffect::ReadOnly;
            wrong.idempotency_key = None;
            assert_eq!(policy(&wrong), Err("remote.resource_binding_invalid"));
        }
        assert_eq!(
            policy(&lookup()),
            Ok(("workspace.read", RemoteRequestEffect::ReadOnly))
        );
        let mut wrong = lookup();
        wrong.effect = RemoteRequestEffect::Mutation;
        wrong.idempotency_key = Some(operation_id());
        assert_eq!(policy(&wrong), Err("remote.resource_binding_invalid"));
    }

    #[test]
    fn mutation_key_and_original_operation_must_match() {
        let mut request = mkdir();
        request.arguments["operation_id"] = "2".repeat(32).into();
        assert_eq!(policy(&request), Err("remote.idempotency_binding_invalid"));
        request = mkdir();
        request.idempotency_key = None;
        assert_eq!(policy(&request), Err("remote.resource_request_invalid"));
        let mut read = lookup();
        read.idempotency_key = Some(operation_id());
        assert_eq!(policy(&read), Err("remote.resource_request_invalid"));
        for invalid in ["original-local-op".into(), "A".repeat(32), "0".repeat(32)] {
            read = lookup();
            read.arguments["operation_id"] = invalid.into();
            assert_eq!(policy(&read), Err("remote.resource_request_invalid"));
        }
    }

    #[test]
    fn both_member_routes_require_a_captured_scope_without_a_default() {
        for baseline in [mkdir(), lookup()] {
            let mut missing = baseline.clone();
            missing
                .arguments
                .as_object_mut()
                .unwrap()
                .remove("receipt_scope");
            assert_eq!(policy(&missing), Err("remote.resource_request_invalid"));
            for scope in [
                Value::Null,
                json!(true),
                json!(""),
                json!("D".repeat(64)),
                json!("scope-name"),
            ] {
                let mut invalid = baseline.clone();
                invalid.arguments["receipt_scope"] = scope;
                assert_eq!(policy(&invalid), Err("remote.resource_request_invalid"));
            }
            if let MemberRequest::Mutate { request, .. } = MemberRequest::parse(&baseline).unwrap()
            {
                assert!(
                    serde_json::to_value(request)
                        .unwrap()
                        .get("receipt_scope")
                        .is_none(),
                    "the original domain request/digest receives no transport scope"
                );
            }
        }
    }

    #[test]
    fn current_metadata_format_does_not_negotiate_the_old_unversioned_token() {
        assert_eq!(
            super::super::METADATA_CAPABILITY,
            "local_files.metadata.read.v5"
        );
        assert!(!super::super::supports_metadata(&[
            "local_files.metadata.read".into(),
            "workspace.read".into()
        ]));
        assert!(super::super::supports_metadata(&[
            super::super::METADATA_CAPABILITY.into(),
            "workspace.read".into()
        ]));
    }

    fn authenticated_source() -> (ServerLicense, RemoteAuthenticatedSession) {
        let license = ServerLicense {
            claims: yichen_contracts::ServerLicenseClaims {
                schema_version: yichen_contracts::SERVER_LICENSE_SCHEMA_VERSION,
                server_id: "1".repeat(32),
                workspace_id: "2".repeat(32),
                display_name: "test source".into(),
                server_public_key: "3".repeat(64),
                tls_server_name: format!("{}.yichen.local", "1".repeat(32)),
                tls_certificate_der_base64: "dGVzdA".into(),
                tls_certificate_sha256: "4".repeat(64),
                candidate_addresses: vec!["https://127.0.0.1:443".into()],
                registration_path: yichen_contracts::SERVER_REGISTRATION_PATH.into(),
                created_at_unix_ms: 1,
                expires_at_unix_ms: None,
            },
            signature: "5".repeat(128),
        };
        let session = RemoteAuthenticatedSession {
            schema_version: yichen_contracts::REMOTE_AUTH_SESSION_SCHEMA_VERSION,
            session_id: "6".repeat(32),
            kind: RemoteAuthenticatedSessionKind::ServerMember,
            server_id: Some(license.claims.server_id.clone()),
            workspace_id: license.claims.workspace_id.clone(),
            person_id: "7".repeat(64),
            device_id: "8".repeat(32),
            member_id: Some("9".repeat(32)),
            granted_capabilities: vec!["workspace.read".into()],
            policy_generation: 1,
            created_at_unix_ms: 1,
            idle_expires_at_unix_ms: 2,
            expires_at_unix_ms: 3,
        };
        license.validate().unwrap();
        session.validate().unwrap();
        (license, session)
    }

    #[test]
    fn scope_is_stable_across_renewal_but_never_retargets_to_another_member_device_or_source() {
        let (license, session) = authenticated_source();
        let mut resource = mkdir();
        resource.workspace_id = session.workspace_id.clone();
        let scope = receipt_scope(
            &license,
            &session.workspace_id,
            session.server_id.as_deref().unwrap(),
            session.member_id.as_deref().unwrap(),
            &session.device_id,
        )
        .unwrap();
        resource.arguments["receipt_scope"] = scope.clone().into();
        assert_eq!(
            authenticated_receipt_scope(&resource, &session, &license),
            Ok(scope.clone())
        );
        let mut renewed = session.clone();
        renewed.session_id = "a".repeat(32);
        renewed.policy_generation += 1;
        renewed.created_at_unix_ms = 2;
        renewed.idle_expires_at_unix_ms = 3;
        renewed.expires_at_unix_ms = 4;
        let mut renewed_license = license.clone();
        renewed_license.claims.expires_at_unix_ms = Some(100);
        renewed_license.claims.display_name = "renamed source".into();
        assert_eq!(
            authenticated_receipt_scope(&resource, &renewed, &renewed_license),
            Ok(scope.clone())
        );
        for change in 0..3 {
            let mut changed = session.clone();
            let mut changed_license = license.clone();
            match change {
                0 => changed.member_id = Some("b".repeat(32)),
                1 => changed.device_id = "b".repeat(32),
                _ => changed_license.claims.tls_certificate_sha256 = "b".repeat(64),
            }
            assert_eq!(
                authenticated_receipt_scope(&resource, &changed, &changed_license),
                Err("remote.request_context_changed")
            );
        }
        let mut other_workspace = resource;
        other_workspace.workspace_id = "c".repeat(32);
        assert_eq!(
            authenticated_receipt_scope(&other_workspace, &session, &license),
            Err("remote.authentication_binding_invalid")
        );
    }

    #[test]
    fn opt_in_view_scope_keeps_the_old_empty_arguments_lease_contract() {
        let mut resource = lookup();
        resource.operation = super::super::VIEW_OPEN.into();
        resource.arguments = json!({});
        let lease = LocalFileViewLease {
            view_ref: "a".repeat(64),
            page_generation: 1,
        };
        let raw = WorkspaceRemoteResourceResult {
            content_id: CONTENT_ID.into(),
            operation: resource.operation.clone(),
            data: serde_json::to_value(&lease).unwrap(),
        };
        super::super::check_result(&resource, &raw).unwrap();
        assert!(!super::super::uses_bound_receipt_response(&resource));
        resource.arguments = json!({"include_receipt_scope":true});
        assert!(super::super::uses_bound_receipt_response(&resource));
        assert_eq!(
            super::super::check_result(&resource, &raw),
            Err("remote.resource_response_invalid")
        );
        let scope = "d".repeat(64);
        let paired = WorkspaceRemoteResourceResult {
            data: json!({"view":lease,"receipt_scope":scope}),
            ..raw
        };
        super::super::check_result(&resource, &paired).unwrap();
        check_scoped_view_result(&paired, &scope).unwrap();
        assert_eq!(
            check_scoped_view_result(&paired, &"e".repeat(64)),
            Err("remote.resource_response_binding_invalid")
        );
        resource.arguments = json!({"include_receipt_scope":false});
        assert_eq!(
            super::super::resource_policy(&resource),
            Err("remote.resource_request_invalid")
        );
        resource.arguments = json!({"include_receipt_scope":true,"member_id":"forged"});
        assert_eq!(
            super::super::resource_policy(&resource),
            Err("remote.resource_request_invalid")
        );
    }

    #[test]
    fn remote_read_projection_keeps_real_entity_support_separate_from_grants_and_root_capabilities()
    {
        use yichen_contracts::{
            LocalFileAvailability, LocalFileListPage, LocalFileRootKind, LocalFileRootView,
            ServerFileAction,
        };
        let mut resource = lookup();
        resource.operation = super::super::LIST.into();
        resource.arguments = json!({"directory_ref":"a".repeat(64),"cursor":null,"page_size":1});
        let entry = LocalFileEntryView {
            entry_ref: "b".repeat(64),
            display_name: "file".into(),
            kind: LocalFileEntryKind::File,
            revision: "c".repeat(64),
            byte_length: Some(0),
            allowed_actions: vec![ServerFileAction::Download, ServerFileAction::CreateFile],
            mutation_actions: Some(vec![ServerFileAction::Delete, ServerFileAction::MoveRename]),
            display_selector: None,
        };
        let root = LocalFileRootView {
            root_id: "actual-bound-root".into(),
            label: "shared".into(),
            kind: LocalFileRootKind::LocalVolume,
            security_generation: 7,
            availability: LocalFileAvailability::Available,
            entry_ref: Some("a".repeat(64)),
            supported_actions: vec![ServerFileAction::Delete, ServerFileAction::MoveRename],
        };
        let page = LocalFileListPage {
            directory_ref: "a".repeat(64),
            revision: "d".repeat(64),
            entries: vec![entry],
            next_cursor: None,
            resolved_root: Some(root),
        };
        let response = WorkspaceRemoteResourceResult {
            content_id: CONTENT_ID.into(),
            operation: resource.operation.clone(),
            data: serde_json::to_value(&page).unwrap(),
        };
        let original = response.data.clone();
        super::super::check_result(&resource, &response).unwrap();
        assert_eq!(
            response.data, original,
            "real projection metadata is not derived from the coarse root mask or rewritten grants"
        );
        let mut directory = page.clone();
        directory.entries[0].kind = LocalFileEntryKind::Directory;
        directory.entries[0].byte_length = None;
        let directory_response = WorkspaceRemoteResourceResult {
            data: serde_json::to_value(&directory).unwrap(),
            ..response.clone()
        };
        super::super::check_result(&resource, &directory_response).unwrap();
        assert_eq!(
            directory_response.data,
            serde_json::to_value(directory).unwrap(),
            "qualified non-root directory Move/Delete support preserves separate A1 grants"
        );
        let mut legacy = page.clone();
        legacy.resolved_root = None;
        legacy.entries[0].mutation_actions = None;
        super::super::check_result(
            &resource,
            &WorkspaceRemoteResourceResult {
                data: serde_json::to_value(legacy).unwrap(),
                ..response.clone()
            },
        )
        .unwrap();
        for change in 0..8 {
            let mut invalid = page.clone();
            match change {
                0 => {
                    invalid.entries[0].kind = LocalFileEntryKind::Directory;
                    invalid.entries[0].byte_length = None;
                    // A child directory is supported, not the bound root itself.
                    invalid.entries[0].entry_ref = page.directory_ref.clone();
                }
                1 => invalid.entries[0].mutation_actions = Some(vec![ServerFileAction::CreateFile]),
                2 => {
                    invalid.entries[0].mutation_actions = Some(vec![
                        ServerFileAction::MoveRename,
                        ServerFileAction::MoveRename,
                    ])
                }
                3 => invalid.entries[0].mutation_actions = Some(vec![ServerFileAction::Download]),
                4 => {
                    invalid.resolved_root.as_mut().unwrap().kind =
                        LocalFileRootKind::ConnectedNetwork
                }
                5 => invalid.resolved_root.as_mut().unwrap().kind = LocalFileRootKind::LogicalDrive,
                6 => invalid.resolved_root.as_mut().unwrap().entry_ref = Some("e".repeat(64)),
                _ => {
                    invalid.resolved_root.as_mut().unwrap().availability =
                        LocalFileAvailability::Unchecked
                }
            }
            assert!(
                super::super::check_result(
                    &resource,
                    &WorkspaceRemoteResourceResult {
                        data: serde_json::to_value(invalid).unwrap(),
                        ..response.clone()
                    }
                )
                .is_err(),
                "change {change}"
            );
        }
    }

    #[test]
    fn transport_refuses_paths_identity_extra_payload_and_management() {
        for field in [
            "path",
            "actor",
            "member_id",
            "actor_person_id",
            "connection_epoch",
            "role",
        ] {
            for mut request in [mkdir(), lookup()] {
                request.arguments[field] = "forged".into();
                assert_eq!(
                    policy(&request),
                    Err("remote.resource_request_invalid"),
                    "{field}"
                );
            }
            let mut nested = mkdir();
            nested.arguments["mutation"][field] = "forged".into();
            assert_eq!(
                policy(&nested),
                Err("remote.resource_request_invalid"),
                "nested {field}"
            );
        }
        let mut path = mkdir();
        path.arguments["mutation"]["parent_ref"] = r"I:\private".into();
        assert_eq!(policy(&path), Err("remote.resource_request_invalid"));
        for operation in [
            "local_files.publish_directory",
            "local_files.register_directory_binding",
            "local_files.configure_root",
            "local_files.discover_roots",
            "local_files.recycle_restore",
            "local_files.recycle_purge",
        ] {
            assert!(!is_operation(operation));
            let mut request = mkdir();
            request.operation = operation.into();
            assert_eq!(policy(&request), Err("remote.unsupported_operation"));
        }
        let mut wrong_source = mkdir();
        wrong_source.content_id = "local.owner_files".into();
        assert_eq!(
            policy(&wrong_source),
            Err("remote.resource_binding_invalid")
        );
        let mut oversized = mkdir();
        oversized.arguments["mutation"]["name"] = "x"
            .repeat(yichen_contracts::WORKSPACE_REMOTE_RESOURCE_MAX_ARGUMENT_BYTES)
            .into();
        assert_eq!(policy(&oversized), Err("remote.resource_request_invalid"));
    }

    #[test]
    fn well_formed_business_refusals_still_reach_original_domain_admission() {
        let mut request = mkdir();
        request.arguments["mutation"]["name"] = "invalid/name".into();
        assert!(MemberRequest::parse(&request).is_ok());
        let mut request = mutation(LocalFileMutation::Delete {
            entry_ref: "a".repeat(64),
            expected_revision: "old-revision".into(),
        });
        assert!(MemberRequest::parse(&request).is_ok());
        request.arguments["mutation"]["entry_ref"] = "b".repeat(64).into();
        assert!(
            MemberRequest::parse(&request).is_ok(),
            "TTL and actor ownership remain domain checks"
        );
    }

    #[test]
    fn null_sequence_refusal_and_fifo_refusal_keep_their_original_sequence() {
        let request = mkdir();
        for sequence in [None, Some(17)] {
            let response = result(&request, &receipt(LocalFileEffectState::Rejected, sequence));
            check_result(&request, &response).unwrap();
            let parsed: LocalFileEffectReceipt = serde_json::from_value(response.data).unwrap();
            assert_eq!(parsed.accepted_sequence, sequence);
            assert_eq!(parsed.failure, Some(LocalFileEffectFailure::Denied));
        }
        let response = result(&request, &receipt(LocalFileEffectState::Rejected, Some(0)));
        assert_eq!(
            check_result(&request, &response),
            Err("remote.resource_response_binding_invalid")
        );
    }

    #[test]
    fn receipt_projection_refuses_other_operation_and_private_references() {
        let request = mkdir();
        for change in 0..5 {
            let mut receipt = receipt(LocalFileEffectState::Applied, Some(23));
            match change {
                0 => receipt.operation_id = "2".repeat(32),
                1 => receipt.recycle_id = Some("private-recycle-token".into()),
                2 => {
                    receipt.entry = Some(LocalFileEntryView {
                        entry_ref: "a".repeat(64),
                        display_name: "created".into(),
                        kind: LocalFileEntryKind::File,
                        revision: "b".repeat(64),
                        byte_length: Some(0),
                        allowed_actions: vec![],
                        mutation_actions: None,
                        display_selector: None,
                    })
                }
                3 => receipt.failure = Some(LocalFileEffectFailure::Denied),
                _ => receipt.state = LocalFileEffectState::Rejected,
            }
            assert!(
                check_result(&request, &result(&request, &receipt)).is_err(),
                "change {change}"
            );
        }
        for field in [
            "path",
            "actor",
            "member_id",
            "device_id",
            "connection_epoch",
            "role",
        ] {
            let mut response = result(&request, &receipt(LocalFileEffectState::Applied, Some(23)));
            response.data[field] = r"I:\private".into();
            assert_eq!(
                check_result(&request, &response),
                Err("remote.resource_response_invalid"),
                "unknown receipt field {field}"
            );
        }
    }

    #[test]
    fn member_move_acceptance_is_real_original_source_bound_and_never_native_owner_authority() {
        use yichen_contracts::{
            TransferDirection, TransferTaskCategory, TransferTaskStatus, UnifiedTransferIdentity,
            UnifiedTransferState,
        };
        let request = mutation(LocalFileMutation::MoveRename {
            source_ref: "a".repeat(64),
            expected_revision: "original".into(),
            parent_ref: "b".repeat(64),
            name: "moved".into(),
        });
        let accepted = TransferTaskStatus {
            identity: UnifiedTransferIdentity {
                protocol_version: 1,
                source_id: request.workspace_id.clone(),
                transfer_id: "real-accepted-task".into(),
                idempotency_key: operation_id(),
            },
            category: TransferTaskCategory::File,
            direction: TransferDirection::LocalCopy,
            state: UnifiedTransferState::Queued,
            total_bytes: 8,
            verified_bytes: 0,
            sent_bytes: 0,
            accepted_sequence: 7,
            revision: 1,
            display_name: Some("moved".into()),
            owner: None,
            can_cancel: false,
            error: None,
        };
        let submission = LocalFileMutationSubmission {
            effect: receipt(LocalFileEffectState::Prepared, Some(5)),
            accepted_transfer: Some(accepted.clone()),
        };
        let response = WorkspaceRemoteResourceResult {
            content_id: CONTENT_ID.into(),
            operation: MUTATE.into(),
            data: serde_json::to_value(&submission).unwrap(),
        };
        check_result(&request, &response).unwrap();
        assert_eq!(
            check_result(&mkdir(), &response),
            Err("remote.resource_response_binding_invalid"),
            "accepted LocalCopy belongs only to the original Move request"
        );
        let mut unknown = response.clone();
        unknown.data["accepted_transfer"]["path"] = r"I:\private".into();
        assert_eq!(
            check_result(&request, &unknown),
            Err("remote.resource_response_invalid")
        );
        for field in [
            "source_id",
            "idempotency_key",
            "accepted_sequence",
            "revision",
            "direction",
            "can_cancel",
        ] {
            let mut invalid = response.clone();
            match field {
                "source_id" | "idempotency_key" => {
                    invalid.data["accepted_transfer"]["identity"][field] = "other".into()
                }
                "direction" => invalid.data["accepted_transfer"][field] = "download".into(),
                "can_cancel" => invalid.data["accepted_transfer"][field] = true.into(),
                _ => invalid.data["accepted_transfer"][field] = 0.into(),
            }
            assert!(check_result(&request, &invalid).is_err(), "field {field}");
        }
        let query = WorkspaceRemoteResourceRequest {
            workspace_id: request.workspace_id.clone(),
            content_id: CONTENT_ID.into(),
            operation: LOOKUP_MOVE_ACCEPTANCE.into(),
            effect: RemoteRequestEffect::ReadOnly,
            idempotency_key: None,
            arguments: json!({"operation_id":operation_id(),"receipt_scope":"d".repeat(64)}),
        };
        let response = WorkspaceRemoteResourceResult {
            content_id: CONTENT_ID.into(),
            operation: LOOKUP_MOVE_ACCEPTANCE.into(),
            data: serde_json::to_value(&accepted).unwrap(),
        };
        assert_eq!(
            policy(&query),
            Ok(("workspace.read", RemoteRequestEffect::ReadOnly))
        );
        assert_eq!(
            super::super::resource_policy(&query),
            Ok(("workspace.read", RemoteRequestEffect::ReadOnly))
        );
        check_result(&query, &response).unwrap();
        let mut wrong = response;
        wrong.data["identity"]["source_id"] = "other-workspace".into();
        assert!(check_result(&query, &wrong).is_err());
    }

    #[test]
    fn lookup_absence_and_pending_or_unknown_remain_queries_not_replay() {
        let request = lookup();
        check_result(
            &request,
            &WorkspaceRemoteResourceResult {
                content_id: CONTENT_ID.into(),
                operation: LOOKUP_EFFECT.into(),
                data: Value::Null,
            },
        )
        .unwrap();
        for state in [
            LocalFileEffectState::Prepared,
            LocalFileEffectState::EffectStarted,
            LocalFileEffectState::BackupMoved,
            LocalFileEffectState::ReconcileRequired,
            LocalFileEffectState::Applied,
            LocalFileEffectState::Restored,
            LocalFileEffectState::Rejected,
        ] {
            let original = receipt(state, Some(29));
            let response = result(&request, &original);
            check_result(&request, &response).unwrap();
            assert_eq!(
                serde_json::from_value::<LocalFileEffectReceipt>(response.data).unwrap(),
                original
            );
        }
        let mutation = mkdir();
        let empty = WorkspaceRemoteResourceResult {
            content_id: CONTENT_ID.into(),
            operation: MUTATE.into(),
            data: Value::Null,
        };
        assert_eq!(
            check_result(&mutation, &empty),
            Err("remote.resource_response_invalid")
        );
    }

    #[test]
    fn response_content_and_route_cannot_switch_the_original_request() {
        let request = mkdir();
        for field in ["content", "operation"] {
            let mut response = result(&request, &receipt(LocalFileEffectState::Applied, Some(31)));
            if field == "content" {
                response.content_id = "server.forum".into();
            } else {
                response.operation = LOOKUP_EFFECT.into();
            }
            assert_eq!(
                check_result(&request, &response),
                Err("remote.resource_response_binding_invalid")
            );
        }
    }

    fn envelope(
        resource: &WorkspaceRemoteResourceRequest,
    ) -> yichen_contracts::RemoteRequestEnvelope<Value> {
        use sha2::{Digest, Sha256};
        let payload = serde_json::to_value(resource).unwrap();
        let fingerprint =
            super::super::super::hex(&Sha256::digest(serde_json::to_vec(&payload).unwrap()));
        yichen_contracts::RemoteRequestEnvelope {
            protocol_version: yichen_contracts::REMOTE_PROTOCOL_CURRENT_VERSION,
            trace: yichen_contracts::TraceContext::root("3".repeat(32), "4".repeat(16)).unwrap(),
            request_id: "request-fixture".into(),
            workspace_id: resource.workspace_id.clone(),
            scope: yichen_contracts::RemoteRequestScope::Session {
                session_id: "session-fixture".into(),
            },
            operation: WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION.into(),
            effect: resource.effect,
            client_time_unix_ms: 1,
            payload,
            idempotency: resource.idempotency_key.as_ref().map(|key| {
                IdempotencyContext::new(
                    key,
                    fingerprint,
                    WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
                )
                .unwrap()
            }),
        }
    }

    #[test]
    fn existing_session_result_validator_binds_factory_trace_request_and_mutation_key() {
        for resource in [mkdir(), lookup()] {
            let request = envelope(&resource);
            let data = serde_json::to_value(result(
                &resource,
                &receipt(LocalFileEffectState::Applied, Some(37)),
            ))
            .unwrap();
            let mut response =
                super::super::super::successful_remote_response(&request, data.clone(), 2);
            response.idempotency = resource.idempotency_key.as_ref().map(|key| {
                yichen_contracts::IdempotencyResult::new(key, IdempotencyResultOrigin::Executed)
                    .unwrap()
            });
            assert_eq!(
                bound_response(
                    &request,
                    yichen_contracts::RemoteWireResponse::Session {
                        response: Box::new(response.clone())
                    }
                )
                .unwrap(),
                Ok(data)
            );
            for field in ["request", "trace", "version", "key"] {
                let mut wrong = response.clone();
                match field {
                    "request" => wrong.request_id = "other-request".into(),
                    "trace" => wrong.trace.trace_id = "6".repeat(32),
                    "version" => wrong.protocol_version.major = 99,
                    _ => {
                        wrong.idempotency = Some(
                            yichen_contracts::IdempotencyResult::new(
                                "7".repeat(32),
                                IdempotencyResultOrigin::Executed,
                            )
                            .unwrap(),
                        )
                    }
                }
                assert!(
                    bound_response(
                        &request,
                        yichen_contracts::RemoteWireResponse::Session {
                            response: Box::new(wrong)
                        }
                    )
                    .is_err(),
                    "{field}"
                );
            }
        }
    }

    #[test]
    fn registered_member_resource_failure_factory_must_keep_original_trace() {
        let mut scoped_open = lookup();
        scoped_open.operation = super::super::VIEW_OPEN.into();
        scoped_open.arguments = json!({ "include_receipt_scope": true });
        for resource in [mkdir(), lookup(), scoped_open] {
            let request = envelope(&resource);
            request.validate().unwrap();
            let response = super::super::super::server_request_failure_response(
                &yichen_contracts::RemoteWireRequest::Session {
                    request: Box::new(request.clone()),
                },
                "local_files.conflict",
            );
            let yichen_contracts::RemoteWireResponse::Failure { error } = response else {
                panic!("expected failure");
            };
            assert_eq!(
                error.trace_id, request.trace.trace_id,
                "T26 server/client hunk must be registered together"
            );
            error.validate().unwrap();
            let response = yichen_contracts::RemoteWireResponse::Failure {
                error: error.clone(),
            };
            assert_eq!(
                bound_response(&request, response).unwrap().unwrap_err(),
                *error
            );
            let mut wrong = error;
            wrong.trace_id = "f".repeat(32);
            assert_eq!(
                bound_response(
                    &request,
                    yichen_contracts::RemoteWireResponse::Failure { error: wrong }
                ),
                Err("remote.response_binding_invalid")
            );
        }
    }

    #[test]
    fn rate_limit_failures_are_bound_only_for_the_paired_known_file_routes() {
        for mut resource in [mkdir(), lookup()] {
            let request = envelope(&resource);
            let mut response = super::super::super::failure_response_with_retry_after(
                "remote.resource_rate_limited",
                100,
                2,
            );
            super::super::super::bind_validated_server_failure_trace(&request, &mut response);
            let error = bound_response(&request, response).unwrap().unwrap_err();
            assert_eq!(error.trace_id, request.trace.trace_id);
            assert!(error.safe_params.get("retry_after_unix_ms").is_some());
            resource.operation = super::super::VIEW_OPEN.into();
            resource.effect = RemoteRequestEffect::ReadOnly;
            resource.idempotency_key = None;
            resource.arguments = json!({});
            let request = envelope(&resource);
            let response = super::super::super::server_request_failure_response(
                &yichen_contracts::RemoteWireRequest::Session {
                    request: Box::new(request.clone()),
                },
                "local_files.unavailable",
            );
            let yichen_contracts::RemoteWireResponse::Failure { error } = response else {
                unreachable!()
            };
            assert_ne!(
                error.trace_id, request.trace.trace_id,
                "unpaired old read routes retain compatibility"
            );
        }
    }

    #[test]
    fn uncertain_mutation_bindings_keep_the_original_operation_unresolved() {
        for code in [
            "remote.request_send_failed",
            "remote.response_receive_failed",
            "remote.response_invalid",
            "remote.response_binding_invalid",
            "remote.idempotency_response_invalid",
            "remote.resource_response_invalid",
            "remote.resource_response_binding_invalid",
        ] {
            assert_eq!(
                super::super::super::uncertain_mutation_result::<()>(
                    Err(code),
                    RemoteRequestEffect::Mutation
                ),
                Err("remote.mutation_effect_uncertain")
            );
            assert_eq!(
                super::super::super::uncertain_mutation_result::<()>(
                    Err(code),
                    RemoteRequestEffect::ReadOnly
                ),
                Err(code)
            );
        }
        assert_eq!(
            super::super::super::uncertain_mutation_result::<()>(
                Err("remote.request_context_changed"),
                RemoteRequestEffect::Mutation
            ),
            Err("remote.request_context_changed"),
            "a pre-exchange mismatched captured scope is not dispatched or retargeted"
        );
    }

    #[test]
    fn failed_session_keeps_existing_no_idempotency_error_contract() {
        let request = envelope(&mkdir());
        let yichen_contracts::RemoteWireResponse::Failure { mut error } =
            super::super::super::failure_response("local_files.conflict")
        else {
            panic!("expected failure");
        };
        error.trace_id = request.trace.trace_id.clone();
        let mut response =
            super::super::super::successful_remote_response(&request, Value::Null, 2);
        response.outcome = yichen_contracts::RemoteResponseOutcome::Failed { error };
        assert!(response.idempotency.is_none());
        let Ok(Err(error)) = bound_response(
            &request,
            yichen_contracts::RemoteWireResponse::Session {
                response: Box::new(response),
            },
        ) else {
            panic!("the original remote business error must remain bound and observable");
        };
        assert_eq!(error.code, "local_files.conflict");
        assert_eq!(error.trace_id, request.trace.trace_id);
    }
}
