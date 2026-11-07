//! Caller-private navigation writes. They neither mutate files nor create A1
//! rule targets, so they retain the file service's existing read qualification.
use super::*;
use yichen_contracts::{LocalFileShortcutDeleteRequest, LocalFileShortcutSaveRequest};

const SAVE: &str = "local_files.shortcuts.save";
const DELETE: &str = "local_files.shortcuts.delete";

pub(super) fn is_write(operation: &str) -> bool { matches!(operation, SAVE | DELETE) }

enum Write {
    Save { view: LocalFileViewLease, request: LocalFileShortcutSaveRequest },
    Delete(LocalFileShortcutDeleteRequest),
}
impl Write {
    fn parse(resource: &WorkspaceRemoteResourceRequest) -> Result<Self, &'static str> {
        resource.validate().map_err(|_| "remote.resource_request_invalid")?;
        if resource.content_id != CONTENT_ID || resource.effect != RemoteRequestEffect::Mutation {
            return Err("remote.resource_binding_invalid");
        }
        let invalid = |_| "remote.resource_request_invalid";
        let result = match resource.operation.as_str() {
            SAVE => {
                let mut arguments = resource.arguments.clone();
                let view: LocalFileViewLease = serde_json::from_value(arguments.as_object_mut()
                    .and_then(|arguments| arguments.remove("view")).ok_or("remote.resource_request_invalid")?).map_err(invalid)?;
                view.validate().map_err(|_| "remote.resource_request_invalid")?;
                let request: LocalFileShortcutSaveRequest = serde_json::from_value(arguments).map_err(invalid)?;
                request.validate().map_err(|_| "remote.resource_request_invalid")?;
                Self::Save { view, request }
            }
            DELETE => {
                let request: LocalFileShortcutDeleteRequest = serde_json::from_value(resource.arguments.clone()).map_err(invalid)?;
                request.validate().map_err(|_| "remote.resource_request_invalid")?;
                Self::Delete(request)
            }
            _ => return Err("remote.unsupported_operation"),
        };
        let operation_id = match &result { Self::Save { request, .. } => &request.operation_id, Self::Delete(request) => &request.operation_id };
        if resource.idempotency_key.as_deref() != Some(operation_id.as_str()) {
            return Err("remote.idempotency_binding_invalid");
        }
        Ok(result)
    }
}

pub(super) fn check_view(view: &LocalFileShortcutView) -> Result<(), &'static str> {
    LocalFileShortcutDeleteRequest { operation_id: "validate".into(), shortcut_id: view.shortcut_id.clone() }
        .validate().map_err(|_| "remote.resource_response_invalid")?;
    LocalFileShortcutSaveRequest { operation_id: "validate".into(), directory_ref: "a".repeat(64),
        expected_revision: "b".repeat(64), display_name: view.display_name.clone() }
        .validate().map_err(|_| "remote.resource_response_invalid")
}

pub(super) fn policy(resource: &WorkspaceRemoteResourceRequest) -> Result<(&'static str, RemoteRequestEffect), &'static str> {
    Write::parse(resource)?;
    Ok(("workspace.read", RemoteRequestEffect::Mutation))
}

pub(super) fn invoke(context: &ServerHostContext, session: &ServerSessionEstablished,
    page: &WorkspacePageDeclaration, resource: &WorkspaceRemoteResourceRequest)
    -> Result<(Value, Option<IdempotencyResultOrigin>), &'static str> {
    let request = Write::parse(resource)?;
    require_service(page, &session.workspace_id, &resource.workspace_id)?;
    let source = context.file_source.as_ref().ok_or("local_files.unavailable")?;
    let domain = source.for_session(session)?;
    domain.validate_current_scope().map_err(crate::local_file_commands::error_code)?;
    let now = crate::ipc::unix_time_ms()?;
    let (data, reused) = match request {
        Write::Save { view, request } => {
            let (saved, reused) = domain.manager.save_file_shortcut(&domain.actor, &view, &request, now)
                .map_err(crate::local_file_commands::error_code)?;
            (serde_json::to_value(saved).map_err(|_| "remote.resource_response_invalid")?, reused)
        }
        Write::Delete(request) => {
            let reused = domain.manager.delete_file_shortcut(&domain.actor, &request).map_err(crate::local_file_commands::error_code)?;
            (serde_json::json!({ "deleted": true }), reused)
        }
    };
    // Original operations remain in this source's private metadata ledger even
    // if the caller loses its ACK or changes its authenticated short session.
    source.check_current_source().map_err(|_| "local_files.intake_uncertain")?;
    domain.validate_current_scope().map_err(|_| "local_files.intake_uncertain")?;
    let result = WorkspaceRemoteResourceResult { content_id: resource.content_id.clone(), operation: resource.operation.clone(), data };
    check_result(resource, &result)?;
    Ok((result.data, Some(if reused { IdempotencyResultOrigin::Reused } else { IdempotencyResultOrigin::Executed })))
}

pub(super) fn check_result(resource: &WorkspaceRemoteResourceRequest, result: &WorkspaceRemoteResourceResult) -> Result<(), &'static str> {
    let request = Write::parse(resource)?;
    result.validate().map_err(|_| "remote.resource_response_invalid")?;
    if result.content_id != resource.content_id || result.operation != resource.operation {
        return Err("remote.resource_response_binding_invalid");
    }
    match request {
        Write::Save { .. } => {
            let view = serde_json::from_value(result.data.clone()).map_err(|_| "remote.resource_response_invalid")?;
            check_view(&view)
        }
        Write::Delete(_) if result.data == serde_json::json!({ "deleted": true }) => Ok(()),
        _ => Err("remote.resource_response_invalid"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn file_window_private_shortcut_writes_bind_idempotency_without_file_grants_or_paths() {
        let operation_id = "1".repeat(32);
        let mut resource = WorkspaceRemoteResourceRequest { workspace_id: "workspace".into(), content_id: CONTENT_ID.into(),
            operation: SAVE.into(), effect: RemoteRequestEffect::Mutation, idempotency_key: Some(operation_id.clone()),
            arguments: serde_json::json!({ "view": { "view_ref": "a".repeat(64), "page_generation": 1 },
                "operation_id": operation_id.clone(), "directory_ref": "b".repeat(64), "expected_revision": "c".repeat(64), "display_name": "Docs" }) };
        assert_eq!(policy(&resource), Ok(("workspace.read", RemoteRequestEffect::Mutation)));
        resource.arguments["owner_id"] = Value::String("other".into());
        assert_eq!(policy(&resource), Err("remote.resource_request_invalid"));
        resource.arguments.as_object_mut().unwrap().remove("owner_id");
        resource.idempotency_key = Some("2".repeat(32));
        assert_eq!(policy(&resource), Err("remote.idempotency_binding_invalid"));
        resource.idempotency_key = Some("save-1".into());
        resource.arguments["operation_id"] = Value::String("save-1".into());
        assert_eq!(policy(&resource), Err("remote.resource_request_invalid"));
        resource.idempotency_key = Some(operation_id.clone());
        resource.arguments["operation_id"] = Value::String(operation_id);
        resource.arguments["path"] = Value::String("C:\\Users\\other".into());
        assert_eq!(policy(&resource), Err("remote.resource_request_invalid"));
    }
}
