use tauri::{AppHandle, State};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ErrorCategory, ResourceControlPlaneDetail,
    ResourceControlPlaneDetailRequest, ResourceControlPlaneListRequest, ResourceControlPlanePage,
    ResourceControlPlaneTaskListRequest, ResourceControlPlaneTaskPage, Retryability, TraceContext,
};
use yichen_resource::resource_control_plane::{
    ResourceControlPlaneError, ResourceControlPlaneErrorKind,
};
use yichen_resource::resource_control_plane_live::ResourceControlPlaneLiveProjector;

use crate::auth::DesktopIdentityState;
use crate::resource_manager::{
    authenticated_resource_store, authentication_required, failed, identity_unavailable,
    runtime_unavailable, storage_readiness_failure, validate_request,
};

pub const RESOURCE_MANAGER_CONTROL_PLANE_LIST_COMMAND: &str = "resource.manager_control_plane_list";
pub const RESOURCE_MANAGER_CONTROL_PLANE_DETAIL_COMMAND: &str =
    "resource.manager_control_plane_detail";
pub const RESOURCE_MANAGER_CONTROL_PLANE_TASK_LIST_COMMAND: &str =
    "resource.manager_control_plane_task_list";

#[tauri::command]
pub async fn resource_manager_control_plane_list(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    request: CommandEnvelope<ResourceControlPlaneListRequest>,
) -> Result<CommandResponseEnvelope<ResourceControlPlanePage>, &'static str> {
    let trace = validate_request(&request, RESOURCE_MANAGER_CONTROL_PLANE_LIST_COMMAND)?;
    let person_id = match identity.authenticated_person_id() {
        Ok(Some(person_id)) => person_id,
        Ok(None) => return authentication_required(trace, request.command_id),
        Err(_) => return identity_unavailable(trace, request.command_id),
    };
    if request.payload.owner_id != person_id {
        return failed(
            trace,
            request.command_id,
            "resource.control_plane.owner_mismatch",
            ErrorCategory::Authentication,
            Retryability::Never,
        );
    }
    let identities = match authenticated_resource_store(&app, &person_id).await {
        Ok(identities) => identities,
        Err(error) => return storage_readiness_failure(trace, request.command_id, error),
    };
    let command_id = request.command_id;
    let payload = request.payload;
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        ResourceControlPlaneLiveProjector::new(identities.as_ref().clone())
            .list_current(&person_id, &payload.filter)
    })
    .await;
    match outcome {
        Ok(Ok(page)) => CommandResponseEnvelope::succeeded(trace, command_id, page)
            .map_err(|_| "desktop.response_envelope_unavailable"),
        Ok(Err(error)) => control_plane_failure(trace, command_id, error),
        Err(_) => runtime_unavailable(trace, command_id),
    }
}

#[tauri::command]
pub async fn resource_manager_control_plane_detail(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    request: CommandEnvelope<ResourceControlPlaneDetailRequest>,
) -> Result<CommandResponseEnvelope<Option<ResourceControlPlaneDetail>>, &'static str> {
    let trace = validate_request(&request, RESOURCE_MANAGER_CONTROL_PLANE_DETAIL_COMMAND)?;
    let person_id = match identity.authenticated_person_id() {
        Ok(Some(person_id)) => person_id,
        Ok(None) => return authentication_required(trace, request.command_id),
        Err(_) => return identity_unavailable(trace, request.command_id),
    };
    if request.payload.owner_id != person_id {
        return failed(
            trace,
            request.command_id,
            "resource.control_plane.owner_mismatch",
            ErrorCategory::Authentication,
            Retryability::Never,
        );
    }
    let identities = match authenticated_resource_store(&app, &person_id).await {
        Ok(identities) => identities,
        Err(error) => return storage_readiness_failure(trace, request.command_id, error),
    };
    let command_id = request.command_id;
    let resource_id = request.payload.resource_id;
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        ResourceControlPlaneLiveProjector::new(identities.as_ref().clone())
            .detail_current(&person_id, resource_id)
    })
    .await;
    match outcome {
        Ok(Ok(detail)) => CommandResponseEnvelope::succeeded(trace, command_id, detail)
            .map_err(|_| "desktop.response_envelope_unavailable"),
        Ok(Err(error)) => control_plane_failure(trace, command_id, error),
        Err(_) => runtime_unavailable(trace, command_id),
    }
}

#[tauri::command]
pub async fn resource_manager_control_plane_task_list(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    request: CommandEnvelope<ResourceControlPlaneTaskListRequest>,
) -> Result<CommandResponseEnvelope<ResourceControlPlaneTaskPage>, &'static str> {
    let trace = validate_request(&request, RESOURCE_MANAGER_CONTROL_PLANE_TASK_LIST_COMMAND)?;
    let person_id = match identity.authenticated_person_id() {
        Ok(Some(person_id)) => person_id,
        Ok(None) => return authentication_required(trace, request.command_id),
        Err(_) => return identity_unavailable(trace, request.command_id),
    };
    if request.payload.owner_id != person_id {
        return failed(
            trace,
            request.command_id,
            "resource.control_plane.owner_mismatch",
            ErrorCategory::Authentication,
            Retryability::Never,
        );
    }
    let identities = match authenticated_resource_store(&app, &person_id).await {
        Ok(identities) => identities,
        Err(error) => return storage_readiness_failure(trace, request.command_id, error),
    };
    let command_id = request.command_id;
    let payload = request.payload;
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        ResourceControlPlaneLiveProjector::new(identities.as_ref().clone())
            .list_tasks_current(&payload)
    })
    .await;
    match outcome {
        Ok(Ok(page)) => CommandResponseEnvelope::succeeded(trace, command_id, page)
            .map_err(|_| "desktop.response_envelope_unavailable"),
        Ok(Err(error)) => control_plane_failure(trace, command_id, error),
        Err(_) => runtime_unavailable(trace, command_id),
    }
}

fn control_plane_failure<T>(
    trace: TraceContext,
    command_id: String,
    error: ResourceControlPlaneError,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    let (category, retryability) = match error.kind() {
        ResourceControlPlaneErrorKind::InvalidInput => {
            (ErrorCategory::Validation, Retryability::Never)
        }
        ResourceControlPlaneErrorKind::RevisionConflict => {
            (ErrorCategory::Conflict, Retryability::AfterCondition)
        }
        ResourceControlPlaneErrorKind::StorageUnavailable => (
            ErrorCategory::DependencyUnavailable,
            Retryability::AfterCondition,
        ),
        ResourceControlPlaneErrorKind::StorageIntegrity => {
            (ErrorCategory::Integrity, Retryability::Never)
        }
    };
    failed(
        trace,
        command_id,
        match error.kind() {
            ResourceControlPlaneErrorKind::InvalidInput => "resource.control_plane.request_invalid",
            ResourceControlPlaneErrorKind::RevisionConflict => {
                "resource.control_plane.projection_conflict"
            }
            ResourceControlPlaneErrorKind::StorageUnavailable => {
                "resource.control_plane.storage_unavailable"
            }
            ResourceControlPlaneErrorKind::StorageIntegrity => {
                "resource.control_plane.storage_integrity"
            }
        },
        category,
        retryability,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_names_are_stable_and_distinct() {
        let commands = [
            RESOURCE_MANAGER_CONTROL_PLANE_LIST_COMMAND,
            RESOURCE_MANAGER_CONTROL_PLANE_DETAIL_COMMAND,
            RESOURCE_MANAGER_CONTROL_PLANE_TASK_LIST_COMMAND,
        ];
        assert!(
            commands
                .iter()
                .all(|command| command.starts_with("resource.manager_"))
        );
        assert_ne!(commands[0], commands[1]);
        assert_ne!(commands[1], commands[2]);
    }
}
