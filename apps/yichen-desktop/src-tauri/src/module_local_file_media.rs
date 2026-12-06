use tauri::{Manager, State};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, MediaSourceOpenResult,
    ModuleLocalFileMediaSourceOpenRequest, ModuleMediaSourceReleaseRequest,
};

use crate::auth::DesktopIdentityState;
use crate::media_source::DesktopMediaSourceState;

const OPEN_COMMAND: &str = "media_source.open_module_local_file";

fn validate_expected_owner(
    request: &ModuleLocalFileMediaSourceOpenRequest,
    person_id: &str,
    workspace_id: &str,
) -> Result<(), &'static str> {
    request
        .validate()
        .map_err(|_| "media_source.request_invalid")?;
    if request.expected_person_id != person_id || request.expected_workspace_id != workspace_id {
        return Err("media_source.scope_mismatch");
    }
    Ok(())
}

#[tauri::command]
pub async fn media_source_open_module_local_file(
    app: tauri::AppHandle,
    identity: State<'_, DesktopIdentityState>,
    request: CommandEnvelope<ModuleLocalFileMediaSourceOpenRequest>,
) -> Result<CommandResponseEnvelope<MediaSourceOpenResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != OPEN_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "media_source.request_invalid")?;
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    validate_expected_owner(
        &request.payload,
        &scope.native.owner_person_id,
        &scope.native.personal_workspace_id,
    )?;
    let response_trace = request
        .trace
        .child(crate::ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let payload = request.payload.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        identity.check_interconnect_scope(&scope)?;
        let domain = crate::local_file_runtime::captured_owner_domain(&app, &scope)
            .map_err(crate::local_file_commands::error_code)?;
        let sources = app.state::<DesktopMediaSourceState>();
        let person_id = &scope.native.owner_person_id;
        let prepared = sources.prepare_module_local_file_open(
            &payload,
            domain,
            person_id,
            crate::ipc::unix_time_ms()?.max(1),
        )?;
        identity.check_interconnect_scope(&scope)?;
        validate_expected_owner(&payload, person_id, &scope.native.personal_workspace_id)?;
        let result = sources.open_module_local_file_prepared(
            &payload,
            &prepared,
            person_id,
            crate::ipc::unix_time_ms()?.max(1),
        )?;
        // All LocalFiles I/O and browse qualification is finished before taking
        // the identity publication guard; range reads recheck the captured scope.
        let admission = identity.enter_interconnect_commit(&scope);
        match admission {
            Ok(_commit) => Ok(result),
            Err(error) => {
                sources
                    .release_module(
                        &ModuleMediaSourceReleaseRequest {
                            module_id: payload.module_id,
                            workspace_id: payload.expected_workspace_id,
                            instance_id: payload.instance_id,
                            source_id: result.source_id,
                        },
                        person_id,
                    )
                    .map_err(|_| "media_source.release_failed")?;
                Err(error)
            }
        }
    })
    .await
    .map_err(|_| "media_source.worker_unavailable")??;
    CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> ModuleLocalFileMediaSourceOpenRequest {
        ModuleLocalFileMediaSourceOpenRequest {
            expected_person_id: "person-01".into(),
            expected_workspace_id: "workspace-01".into(),
            module_id: "system.multimedia".into(),
            instance_id: "multimedia-instance-01".into(),
            view: yichen_contracts::LocalFileViewLease {
                view_ref: "c".repeat(64),
                page_generation: 2,
            },
            entry_ref: "a".repeat(64),
            expected_revision: "b".repeat(64),
            kind: yichen_contracts::MediaSourceKind::Audio,
        }
    }

    #[test]
    fn expected_local_file_media_owner_rejects_cold_or_changed_identity_and_workspace() {
        let request = request();
        validate_expected_owner(&request, "person-01", "workspace-01")
            .expect("exact captured owner");
        assert_eq!(
            validate_expected_owner(&request, "person-02", "workspace-01"),
            Err("media_source.scope_mismatch")
        );
        assert_eq!(
            validate_expected_owner(&request, "person-01", "workspace-02"),
            Err("media_source.scope_mismatch")
        );
        assert_eq!(
            validate_expected_owner(&request, "person-02", "workspace-02"),
            Err("media_source.scope_mismatch")
        );
    }
}
