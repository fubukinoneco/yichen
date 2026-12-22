use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ErrorCategory, ErrorEnvelope, ErrorSeverity,
    NOTEBOOK_MAX_DOCUMENT_BYTES, NotebookCheckpointClearRequest, NotebookCheckpointGetRequest,
    NotebookCheckpointPutRequest, NotebookCommitRequest, NotebookGetRequest, NotebookInspectResult,
    NotebookListRequest, NotebookOperationRequest, NotebookScopeRequest, NotebookScopeToken,
    NotebookTemplateCommitRequest, NotebookTemplateDeleteRequest, Retryability,
};
use yichen_notebook::{NotebookError, NotebookScope, NotebookStore, STORE_VERSION};

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};

#[cfg(windows)]
mod backup;

pub(crate) struct DesktopNotebookState {
    store: NotebookStore,
}

impl DesktopNotebookState {
    pub(crate) fn new(identities_root: PathBuf) -> Result<Self, &'static str> {
        NotebookStore::new(identities_root)
            .map(|store| Self { store })
            .map_err(|error| error.code)
    }
}

const COMMANDS: &[&str] = &[
    "notebook.inspect",
    "notebook.list",
    "notebook.get",
    "notebook.commit",
    "notebook.operation_get",
    "notebook.checkpoint_get",
    "notebook.checkpoint_put",
    "notebook.checkpoint_clear",
    "notebook.templates_list",
    "notebook.template_commit",
    "notebook.template_delete",
];

pub(crate) async fn native_command(
    app: AppHandle,
    request: CommandEnvelope<Value>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if !COMMANDS.contains(&request.command.as_str()) {
        return Err("desktop.invalid_command_name");
    }
    let trace = request
        .trace
        .child(crate::ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let trace_id = trace.trace_id.clone();
    // Capture the accepted identity before queuing blocking work, not after it.
    let accepted = (|| {
        let identity = app
            .try_state::<DesktopIdentityState>()
            .ok_or_else(|| host_error(&trace_id, "notebook.identity_unavailable"))?;
        identity
            .authenticated_interconnect_scope()
            .map_err(|code| host_error(&trace_id, code))?
            .ok_or_else(|| host_error(&trace_id, "identity.authentication_required"))
    })();
    let result = match accepted {
        Ok(scope) => {
            let operation = request.command.clone();
            tauri::async_runtime::spawn_blocking(move || {
                execute(&app, &scope, &operation, request.payload, &trace_id)
            })
            .await
            .unwrap_or_else(|_| Err(host_error(&trace.trace_id, "notebook.storage_unavailable")))
        }
        Err(error) => Err(error),
    };
    match result {
        Ok(data) => CommandResponseEnvelope::succeeded(trace, request.command_id, data),
        Err(error) => CommandResponseEnvelope::failed(trace, request.command_id, error),
    }
    .map_err(|_| "desktop.response_envelope_unavailable")
}

fn execute(
    app: &AppHandle,
    captured: &AuthenticatedInterconnectScope,
    operation: &str,
    payload: Value,
    trace: &str,
) -> Result<Value, ErrorEnvelope> {
    let identity = app
        .try_state::<DesktopIdentityState>()
        .ok_or_else(|| host_error(trace, "notebook.identity_unavailable"))?;
    identity
        .check_interconnect_scope(captured)
        .map_err(|code| host_error(trace, code))?;
    let token = NotebookScopeToken {
        owner_person_id: captured.native.owner_person_id.clone(),
        workspace_id: captured.native.personal_workspace_id.clone(),
        auth_epoch: captured.epoch.clone(),
    };
    if operation != "notebook.inspect" {
        let supplied: NotebookScopeToken = decode(
            payload.get("scope_token").cloned().unwrap_or(Value::Null),
            trace,
        )?;
        if supplied != token {
            return Err(host_error(trace, "notebook.scope_mismatch"));
        }
    } else if payload.as_object().is_none_or(|object| !object.is_empty()) {
        return Err(host_error(trace, "notebook.invalid_input"));
    }
    let owner = NotebookScope::new(token.owner_person_id.clone(), token.workspace_id.clone())
        .map_err(|error| domain_error(trace, error))?;
    let state = app
        .try_state::<DesktopNotebookState>()
        .ok_or_else(|| host_error(trace, "notebook.storage_unavailable"))?;
    let admit = || {
        identity
            .enter_interconnect_commit(captured)
            .map_err(NotebookError::new)
    };
    let result = match operation {
        "notebook.inspect" => {
            inspect_local(&state.store, &owner, &identity, captured).and_then(|()| {
                serialize(NotebookInspectResult {
                    scope_token: token,
                    store_version: STORE_VERSION,
                    max_document_bytes: NOTEBOOK_MAX_DOCUMENT_BYTES as u32,
                })
            })
        }
        "notebook.list" => {
            let request: NotebookListRequest = decode(payload, trace)?;
            state
                .store
                .list(&owner, request.after_id.as_deref(), request.limit)
                .and_then(serialize)
        }
        "notebook.get" => {
            let request: NotebookGetRequest = decode(payload, trace)?;
            state
                .store
                .get(&owner, &request.document_id)
                .and_then(serialize)
        }
        "notebook.commit" => {
            let request: NotebookCommitRequest = decode(payload, trace)?;
            let now = crate::ipc::unix_time_ms().map_err(|code| host_error(trace, code))?;
            state
                .store
                .commit_guarded(&owner, request, now, admit)
                .and_then(serialize)
        }
        "notebook.operation_get" => {
            let request: NotebookOperationRequest = decode(payload, trace)?;
            state
                .store
                .operation(&owner, &request.operation_id)
                .and_then(serialize)
        }
        "notebook.checkpoint_get" => {
            let request: NotebookCheckpointGetRequest = decode(payload, trace)?;
            state
                .store
                .checkpoints(&owner, &request.instance_id)
                .and_then(serialize)
        }
        "notebook.checkpoint_put" => {
            let request: NotebookCheckpointPutRequest = decode(payload, trace)?;
            state
                .store
                .checkpoint_guarded(&owner, request, admit)
                .and_then(serialize)
        }
        "notebook.checkpoint_clear" => {
            let request: NotebookCheckpointClearRequest = decode(payload, trace)?;
            state
                .store
                .checkpoint_clear_guarded(&owner, request, admit)
                .and_then(serialize)
        }
        "notebook.templates_list" => {
            let _: NotebookScopeRequest = decode(payload, trace)?;
            state.store.templates(&owner).and_then(serialize)
        }
        "notebook.template_commit" => {
            let request: NotebookTemplateCommitRequest = decode(payload, trace)?;
            state
                .store
                .template_commit_guarded(&owner, request, admit)
                .and_then(serialize)
        }
        "notebook.template_delete" => {
            let request: NotebookTemplateDeleteRequest = decode(payload, trace)?;
            state
                .store
                .template_delete_guarded(&owner, request, admit)
                .map(|()| json!({"deleted":true}))
        }
        _ => return Err(host_error(trace, "notebook.invalid_input")),
    };
    // A response after logout must not leak the captured owner's data to its successor.
    identity
        .check_interconnect_scope(captured)
        .map_err(|code| host_error(trace, code))?;
    result.map_err(|error| domain_error(trace, error))
}

fn inspect_local(
    store: &NotebookStore,
    owner: &NotebookScope,
    identity: &DesktopIdentityState,
    captured: &AuthenticatedInterconnectScope,
) -> Result<(), NotebookError> {
    #[cfg(windows)]
    return store.inspect_guarded(
        owner,
        &backup::DesktopNotebookBackupFiles,
        || {
            identity
                .check_interconnect_scope(captured)
                .map_err(NotebookError::new)
        },
        || {
            identity
                .enter_interconnect_commit(captured)
                .map_err(NotebookError::new)
        },
    );

    #[cfg(not(windows))]
    {
        let _ = (identity, captured);
        store.inspect(owner)
    }
}

fn decode<T: DeserializeOwned>(value: Value, trace: &str) -> Result<T, ErrorEnvelope> {
    serde_json::from_value(value).map_err(|_| host_error(trace, "notebook.invalid_input"))
}

fn serialize(value: impl serde::Serialize) -> Result<Value, NotebookError> {
    serde_json::to_value(value).map_err(|_| NotebookError::new("notebook.storage_unavailable"))
}

fn host_error(trace: &str, code: &str) -> ErrorEnvelope {
    let (category, retryability) = match code {
        "identity.authentication_required" => {
            (ErrorCategory::Authentication, Retryability::AfterCondition)
        }
        "notebook.scope_mismatch" | "remote.request_context_changed" => {
            (ErrorCategory::Authorization, Retryability::Never)
        }
        "notebook.invalid_input"
        | "notebook.document_too_large"
        | "notebook.office_feature_unsupported"
        | "notebook.office_budget_exceeded"
        | "notebook.recovery_budget_exceeded" => (ErrorCategory::Validation, Retryability::Never),
        "notebook.revision_conflict"
        | "notebook.stale_checkpoint"
        | "notebook.operation_mismatch"
        | "notebook.operation_unconfirmed" => {
            (ErrorCategory::Conflict, Retryability::AfterCondition)
        }
        "notebook.store_corrupt"
        | "notebook.store_owner_mismatch"
        | "notebook.store_version_unsupported"
        | "notebook.office_version_unsupported"
        | "notebook.office_engine_unsupported"
        | "notebook.recovery_version_unsupported"
        | "notebook.migration_backup_conflict"
        | "notebook.path_unsafe" => (ErrorCategory::Integrity, Retryability::Never),
        _ => (ErrorCategory::DependencyUnavailable, Retryability::Manual),
    };
    ErrorEnvelope {
        code: code.into(),
        category,
        message_key: format!("error.{code}"),
        safe_params: BTreeMap::new(),
        retryability,
        severity: ErrorSeverity::Warning,
        trace_id: trace.into(),
        field_errors: Vec::new(),
        current_revision: None,
        conflict_summary: BTreeMap::new(),
        suggested_actions: Vec::new(),
        cause_code: None,
    }
}

fn domain_error(trace: &str, error: NotebookError) -> ErrorEnvelope {
    let mut envelope = host_error(trace, error.code);
    envelope.current_revision = error.actual_revision;
    envelope
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_token_is_exact_and_unknown_request_fields_are_rejected() {
        let token =
            json!({"owner_person_id":"owner","workspace_id":"workspace","auth_epoch":"epoch"});
        let mut tampered = token.clone();
        tampered["path"] = json!("C:/private");
        assert!(serde_json::from_value::<NotebookScopeToken>(tampered).is_err());
        let left: NotebookScopeToken = serde_json::from_value(token.clone()).unwrap();
        let mut different = token;
        different["auth_epoch"] = json!("new-epoch");
        assert_ne!(
            left,
            serde_json::from_value::<NotebookScopeToken>(different).unwrap()
        );
        let error = host_error(
            "11111111111111111111111111111111",
            "notebook.scope_mismatch",
        );
        error.validate().unwrap();
        assert_eq!(error.category, ErrorCategory::Authorization);
    }
}
