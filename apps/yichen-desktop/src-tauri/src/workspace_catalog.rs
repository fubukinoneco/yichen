use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, WorkspaceListRequest, WorkspaceListResult,
    WorkspaceSwitchRequest,
};

use crate::auth::DesktopIdentityState;
use crate::ipc;
use crate::workspace_directory::DesktopWorkspaceState;

pub const WORKSPACE_LIST_COMMAND: &str = "workspace.list";
pub const WORKSPACE_SWITCH_COMMAND: &str = "workspace.switch";

pub fn handle_list(
    identity: &DesktopIdentityState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<WorkspaceListRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceListResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != WORKSPACE_LIST_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    let profile = identity
        .authenticated_interconnect_profile()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = profile.personal_workspace_id();
    workspaces.set_local_display_name(
        workspace_id,
        crate::interconnect_preferences::PersonalWorkspaceNameStore::load(&profile)?,
    )?;
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let result = workspaces.list(workspace_id)?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

pub fn handle_switch(
    identity: &DesktopIdentityState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<WorkspaceSwitchRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceListResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != WORKSPACE_SWITCH_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    request
        .payload
        .validate()
        .map_err(|_| "workspace.switch_request_invalid")?;
    let result = identity.with_current_interconnect_scope(&scope, |profile| {
        workspaces.switch(profile.personal_workspace_id(), &request.payload.workspace_id)
    })?;
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}
