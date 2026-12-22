use postgres::Client;
#[cfg(test)]
use yichen_contracts::ServerMemberRole;
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, DESKTOP_INTERCONNECT_SCHEMA_VERSION,
    InterconnectHostingMode, InterconnectListenerState, PersonalDeviceApplicationDecisionRequest,
    PersonalDeviceTrustSnapshot, PersonalDeviceTrustSnapshotRequest, PersonalHostingSetRequest,
    PersonalHostingStatus, PersonalJoinPasswordDisableRequest, PersonalJoinPasswordSetRequest,
    PersonalTrustedDeviceRevokeRequest, SERVER_FORUM_SCHEMA_VERSION,
    SERVER_MEMBER_CARD_DEFAULT_GROUP, SERVER_ROLE_CORE_ADMINISTRATOR_ID,
    ServerApplicationReviewRequest, ServerContentAvailability, ServerContentAvailabilitySetRequest,
    ServerControlSnapshot, ServerControlSnapshotRequest, ServerForumAdminActor,
    ServerForumBoardCreateRequest, ServerForumBoardMergeRequest, ServerForumBoardRolesSetRequest,
    ServerForumControlCreateBoardRequest, ServerForumControlCreateTagRequest,
    ServerForumControlMergeBoardRequest, ServerForumControlSetBoardRolesRequest,
    ServerForumControlSnapshot, ServerForumControlSnapshotRequest,
    ServerForumSettingsChangeRequest, ServerForumTagCreateRequest,
    ServerJoinPasswordDisableRequest, ServerJoinPasswordSetRequest, ServerLicense,
    ServerListenerCapacitySetRequest, ServerListenerEnabledSetRequest, ServerListenerRecoveryState,
    ServerListenerStatus, ServerMemberDeviceRevokeRequest, ServerMemberDeviceSummary,
    ServerMemberReviewRequest, ServerMemberRoleSetRequest, ServerMemberStatus,
    ServerMemberStatusSetRequest, ServerMemberSummary, ServerPendingApplicationAnswerSummary,
    ServerPendingApplicationSummary, ServerPolicyUpdateRequest, ServerRegistrationPolicySetRequest,
    ServerRegistrationPolicyUpdateRequest, ServerRolesSetRequest, WorkspaceCachedRole,
    WorkspaceConnectionDiagnostic, WorkspaceConnectionDiagnosticKind, WorkspaceConnectionState,
    WorkspaceEntry, WorkspaceEntryKind, WorkspaceForgetRequest, WorkspaceInterconnectSnapshot,
    WorkspaceInterconnectSnapshotRequest, WorkspaceInvitation, WorkspaceJoinRequest,
    WorkspaceListResult, WorkspaceLocalAliasSetRequest, WorkspaceReconnectRequest,
    WorkspaceServerJoinPrepareRequest, WorkspaceServerJoinPrepareResult, WorkspaceSwitchRequest,
};
use yichen_contracts::{
    ServerAccountAuthentication, ServerAccountRegistration, WorkspaceServerAccountLoginRequest,
    WorkspaceServerAccountLoginResult, WorkspaceServerAccountRegisterRequest,
};
use yichen_identity::SecretBytes;
use yichen_interconnect::{decode_invitation_code, encode_invitation_code};
use yichen_server::{
    PostgresForumStore, PostgresMembershipStore, PostgresPolicyStore, PostgresRegistrationStore,
    PostgresServerMonitorStore, PostgresServerSelfCheckStore, PostgresServerWorkspacePageStore,
    ServerEntrySecretRecord, ServerForumErrorKind, ServerHealthObservation,
    ServerMemberDeviceStatus, ServerMembershipErrorKind, ServerMembershipService,
    ServerMonitorWarning,
    ServerRegistrationErrorKind, server_health_migration_target_version,
};

use crate::auth::DesktopIdentityState;
use crate::component_host::DesktopComponentState;
use crate::interconnect_network::{
    DesktopInterconnectNetworkState, recover_pending_network_update_for_explicit_repair,
};
use crate::interconnect_preferences::{
    PersonalHostingPreferenceStore, PersonalJoinPasswordStore, ServerListenerPreferenceStore,
    WorkspaceJoinPasswordStore,
};
use crate::interconnect_runtime::{
    DesktopInterconnectState, authenticate_invited_workspace_scoped,
    authenticate_known_workspace_scoped, leave_known_server_workspace_scoped, prepare_server_join,
    submit_server_registration_scoped,
};
use crate::ipc;
use crate::mode::DesktopModeState;
use crate::personal_identity_link::personal_link_record;
use crate::postgres::DesktopPostgresState;
use crate::server_health::{DesktopServerHealthState, ServerHealthCacheScope};
use crate::server_runtime_material::{
    DesktopServerPublicMaterial, DesktopServerRootCondition, DesktopServerRuntimeMaterial,
    select_first_bound_repair_candidate,
};
use crate::windows_firewall::DesktopWindowsFirewallState;
use crate::workspace_connections::{KnownWorkspaceConnection, WorkspaceConnectionStore};
use crate::workspace_directory::DesktopWorkspaceState;

pub const WORKSPACE_TARGET_LOCATOR_GET_COMMAND: &str = "workspace.interconnect.target_locator_get";
pub const WORKSPACE_TARGET_LOCATOR_SET_COMMAND: &str = "workspace.interconnect.target_locator_set";

pub fn workspace_target_locator_get(
    identity: &DesktopIdentityState, mode: &DesktopModeState, runtime: &DesktopInterconnectState,
    request: CommandEnvelope<yichen_contracts::WorkspaceTargetLocatorGetRequest>,
) -> Result<CommandResponseEnvelope<yichen_contracts::WorkspaceTargetLocatorResult>, &'static str> {
    let trace = validate_request(&request, WORKSPACE_TARGET_LOCATOR_GET_COMMAND)?;
    request.payload.validate().map_err(|_| "workspace.target_locator_invalid")?;
    ensure_workspace_client(mode)?;
    let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
    let known = WorkspaceConnectionStore::load(&scope.profile)?.into_iter()
        .find(|known| known.workspace_id == request.payload.workspace_id)
        .ok_or("workspace.remote_projection_unavailable")?;
    let (target, selector) = crate::interconnect_runtime::target_locator::verified_known_target(identity, runtime, &scope, &known)?;
    let locator = WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&selector))?;
    identity.check_interconnect_scope(&scope)?;
    succeeded(trace, request.command_id, locator.projection(&known.workspace_id))
}

pub fn workspace_target_locator_set(
    identity: &DesktopIdentityState, mode: &DesktopModeState, runtime: &DesktopInterconnectState,
    request: CommandEnvelope<yichen_contracts::WorkspaceTargetLocatorSetRequest>,
) -> Result<CommandResponseEnvelope<yichen_contracts::WorkspaceTargetLocatorResult>, &'static str> {
    let trace = validate_request(&request, WORKSPACE_TARGET_LOCATOR_SET_COMMAND)?;
    request.payload.validate().map_err(|_| "workspace.target_locator_invalid")?;
    ensure_workspace_client(mode)?;
    let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
    let known = WorkspaceConnectionStore::load(&scope.profile)?.into_iter()
        .find(|known| known.workspace_id == request.payload.workspace_id)
        .ok_or("workspace.remote_projection_unavailable")?;
    let (target, selector) = crate::interconnect_runtime::target_locator::verified_known_target(identity, runtime, &scope, &known)?;
    let locator = WorkspaceConnectionStore::set_target_locator_if_binding(
        &scope, &target, &selector, &known, &request.payload.expected_locator_binding_id,
        request.payload.expected_locator_revision, request.payload.target_locator.as_deref(),
    )?;
    runtime.retire_locator_transports(&known.workspace_id)?;
    identity.check_interconnect_scope(&scope)?;
    succeeded(trace, request.command_id, locator.projection(&known.workspace_id))
}

pub const WORKSPACE_INTERCONNECT_SNAPSHOT_COMMAND: &str = "workspace.interconnect.snapshot";
pub const WORKSPACE_INTERCONNECT_JOIN_COMMAND: &str = "workspace.interconnect.join";
pub const WORKSPACE_SERVER_ACCOUNT_REGISTER_COMMAND: &str = "workspace.server_account.register";
pub const WORKSPACE_SERVER_ACCOUNT_LOGIN_COMMAND: &str = "workspace.server_account.login";
pub const WORKSPACE_SERVER_ACCOUNT_MANAGE_COMMAND: &str = "workspace.server_account.manage";
pub const WORKSPACE_INTERCONNECT_SERVER_JOIN_PREPARE_COMMAND: &str =
    "workspace.interconnect.server_join_prepare";
pub const WORKSPACE_INTERCONNECT_RECONNECT_COMMAND: &str = "workspace.interconnect.reconnect";
pub const WORKSPACE_ACTIVATE_COMMAND: &str = "workspace.activate";
pub const WORKSPACE_INTERCONNECT_FORGET_COMMAND: &str = "workspace.interconnect.forget";
pub const WORKSPACE_INTERCONNECT_LOCAL_ALIAS_SET_COMMAND: &str =
    "workspace.interconnect.local_alias_set";
pub const WORKSPACE_INTERCONNECT_PERSONAL_HOSTING_SET_COMMAND: &str =
    "workspace.interconnect.personal_hosting_set";
pub const WORKSPACE_INTERCONNECT_PERSONAL_JOIN_PASSWORD_SET_COMMAND: &str =
    "workspace.interconnect.personal_join_password_set";
pub const WORKSPACE_INTERCONNECT_PERSONAL_JOIN_PASSWORD_DISABLE_COMMAND: &str =
    "workspace.interconnect.personal_join_password_disable";
pub const PERSONAL_DEVICE_TRUST_SNAPSHOT_COMMAND: &str = "personal.device_trust.snapshot";
pub const PERSONAL_DEVICE_APPLICATION_APPROVE_COMMAND: &str = "personal.device_application.approve";
pub const PERSONAL_DEVICE_APPLICATION_REJECT_COMMAND: &str = "personal.device_application.reject";
pub const PERSONAL_TRUSTED_DEVICE_REVOKE_COMMAND: &str = "personal.trusted_device.revoke";
pub const SERVER_CONTROL_SNAPSHOT_COMMAND: &str = "server.control.snapshot";
pub const SERVER_CONTROL_HEALTH_REFRESH_COMMAND: &str = "server.control.health_refresh";
pub const SERVER_CONTROL_REPAIR_COMMAND: &str = "server.control.repair";
pub const SERVER_CONTROL_APPLICATION_REVIEW_COMMAND: &str = "server.control.application_review";
pub const SERVER_CONTROL_MEMBER_STATUS_SET_COMMAND: &str = "server.control.member_status_set";
pub const SERVER_CONTROL_MEMBER_DEVICE_REVOKE_COMMAND: &str = "server.control.member_device_revoke";
pub const SERVER_CONTROL_REGISTRATION_POLICY_SET_COMMAND: &str =
    "server.control.registration_policy_set";
pub const SERVER_CONTROL_ROLES_SET_COMMAND: &str = "server.control.roles_set";
pub const SERVER_CONTROL_MEMBER_ROLE_SET_COMMAND: &str = "server.control.member_role_set";
pub const SERVER_CONTROL_MEMBER_PROFILE_SET_COMMAND: &str = "server.control.member_profile_set";
pub const SERVER_CONTROL_CONTENT_AVAILABILITY_SET_COMMAND: &str =
    "server.control.content_availability_set";
pub const SERVER_CONTROL_LISTENER_ENABLED_SET_COMMAND: &str = "server.control.listener_enabled_set";
pub const SERVER_CONTROL_PDI_EXPOSURE_SET_COMMAND: &str = "server.control.pdi_exposure_set";
pub const SERVER_CONTROL_LISTENER_CAPACITY_SET_COMMAND: &str =
    "server.control.listener_capacity.set";
pub const SERVER_CONTROL_JOIN_PASSWORD_SET_COMMAND: &str = "server.control.join_password_set";
pub const SERVER_CONTROL_JOIN_PASSWORD_DISABLE_COMMAND: &str =
    "server.control.join_password_disable";
pub const SERVER_CONTROL_FORUM_SNAPSHOT_COMMAND: &str = "server.control.forum_snapshot";
pub const SERVER_CONTROL_FORUM_BOARD_CREATE_COMMAND: &str = "server.control.forum_board_create";
pub const SERVER_CONTROL_FORUM_TAG_CREATE_COMMAND: &str = "server.control.forum_tag_create";
pub const SERVER_CONTROL_FORUM_BOARD_MERGE_COMMAND: &str = "server.control.forum_board_merge";
pub const SERVER_CONTROL_FORUM_BOARD_ROLES_SET_COMMAND: &str =
    "server.control.forum_board_roles_set";

#[derive(Clone, Copy)]
pub struct ServerControlContext<'a> {
    pub identity: &'a DesktopIdentityState,
    pub mode: &'a DesktopModeState,
    pub runtime: &'a DesktopInterconnectState,
    pub components: &'a DesktopComponentState,
    pub postgres: &'a DesktopPostgresState,
    pub health: &'a DesktopServerHealthState,
    pub network: &'a DesktopInterconnectNetworkState,
}

pub fn workspace_snapshot(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    runtime: &DesktopInterconnectState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<WorkspaceInterconnectSnapshotRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    let trace = validate_request(&request, WORKSPACE_INTERCONNECT_SNAPSHOT_COMMAND)?;
    let result = workspace_snapshot_data(identity, mode, runtime, workspaces)?;
    succeeded(trace, request.command_id, result)
}

pub fn workspace_join(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    runtime: &DesktopInterconnectState,
    components: &DesktopComponentState,
    network: &DesktopInterconnectNetworkState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<WorkspaceJoinRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    crate::interconnect_debug::Span::new("workspace.join").finish(workspace_join_inner(
        identity, mode, runtime, components, network, workspaces, request, None,
    ))
}

pub fn workspace_server_account_register(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    runtime: &DesktopInterconnectState,
    components: &DesktopComponentState,
    network: &DesktopInterconnectNetworkState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<WorkspaceServerAccountRegisterRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    validate_request(&request, WORKSPACE_SERVER_ACCOUNT_REGISTER_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|error| account_request_validation_code(error.field()))?;
    let joined_request = CommandEnvelope {
        protocol_version: request.protocol_version,
        trace: request.trace,
        command_id: request.command_id,
        command: request.command,
        payload: request.payload.join,
        idempotency: request.idempotency,
    };
    workspace_join_inner(
        identity,
        mode,
        runtime,
        components,
        network,
        workspaces,
        joined_request,
        Some(request.payload.account),
    )
}

pub fn workspace_server_account_login(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    runtime: &DesktopInterconnectState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<WorkspaceServerAccountLoginRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceServerAccountLoginResult>, &'static str> {
    let trace = validate_request(&request, WORKSPACE_SERVER_ACCOUNT_LOGIN_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|error| account_request_validation_code(error.field()))?;
    ensure_workspace_client(mode)?;
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let invitation = decode_invitation_code(&request.payload.invitation_code)
        .map_err(|_| "workspace.invitation_invalid")?;
    let WorkspaceInvitation::Server { server_license } = invitation else {
        return Err("workspace.invitation_target_mismatch");
    };
    let workspace_id = &server_license.claims.workspace_id;
    let gate = runtime.remote_authentication_gate(
        workspace_id,
        &scope.native.owner_person_id,
        &scope.native.device_id,
    )?;
    let _authentication = gate
        .lock()
        .map_err(|_| "remote.session_cache_unavailable")?;
    identity.check_interconnect_scope(&scope)?;
    let (workspace_scope, _) = workspaces.capture_remote_scope(
        scope.profile.personal_workspace_id(),
        workspace_id,
        false,
    )?;
    let expected = WorkspaceConnectionStore::load(&scope.profile)?
        .into_iter()
        .find(|connection| connection.workspace_id == *workspace_id);
    validate_known_server_invitation(expected.as_ref(), &server_license)?;
    let mut known = expected.clone().unwrap_or(KnownWorkspaceConnection {
        workspace_id: workspace_id.clone(),
        display_name: server_license.claims.display_name.clone(),
        kind: WorkspaceEntryKind::Server,
        invitation_code: request.payload.invitation_code.clone(),
        server_id: Some(server_license.claims.server_id.clone()),
        device_id: None,
        application_id: None,
        member_card: None,
        personal_workspace_descriptor: None,
        personal_link_id: None,
        local_alias: None,
        cached_role: None,
        cached_role_id: None,
        cached_role_display_name: None,
        public_description: None,
        cached_role_at_unix_ms: None,
        last_diagnostic: None,
    });
    if known.kind != WorkspaceEntryKind::Server
        || known.server_id.as_deref() != Some(server_license.claims.server_id.as_str())
    {
        return Err("workspace.invitation_target_mismatch");
    }
    known.invitation_code = request.payload.invitation_code;
    known.member_card = None;
    known.application_id = None;
    let update = crate::interconnect_runtime::login_server_account_scoped_with_locator(
        identity,
        runtime,
        &known,
        &server_license,
        &scope,
        ServerAccountAuthentication::Password {
            account_name: request.payload.account_name,
            password: request.payload.password,
        },
        request.payload.target_locator.as_deref(),
    )?;
    identity.check_interconnect_scope(&scope)?;
    workspaces.check_remote_scope(&workspace_scope)?;
    crate::interconnect_runtime::commit_authenticated_connection(identity, runtime, &scope,
        expected.as_ref(), update.updated_connection, update.selected_locator.as_ref())?;
    identity.with_current_interconnect_scope(&scope, |_| {
        workspaces.install_remote_projection_if_current(&workspace_scope, update.entry, update.page, false)
    })?;
    succeeded(
        trace,
        request.command_id,
        WorkspaceServerAccountLoginResult {
            workspace_id: workspace_id.clone(),
            snapshot: workspace_snapshot_data(identity, mode, runtime, workspaces)?,
        },
    )
}

fn server_account_login_trust_matches(
    previous: &yichen_contracts::ServerLicenseClaims,
    next: &yichen_contracts::ServerLicenseClaims,
) -> bool {
    previous.workspace_id == next.workspace_id
        && previous.server_id == next.server_id
        && previous.server_public_key == next.server_public_key
}

fn validate_known_server_invitation(
    known: Option<&KnownWorkspaceConnection>,
    next: &yichen_contracts::ServerLicense,
) -> Result<(), &'static str> {
    let Some(known) = known else {
        return Ok(());
    };
    if known.kind != WorkspaceEntryKind::Server
        || known.server_id.as_deref() != Some(next.claims.server_id.as_str())
    {
        return Err("workspace.invitation_target_mismatch");
    }
    let WorkspaceInvitation::Server {
        server_license: previous,
    } = decode_invitation_code(&known.invitation_code)
        .map_err(|_| "workspace.invitation_invalid")?
    else {
        return Err("workspace.invitation_target_mismatch");
    };
    yichen_interconnect::verify_known_server_license(&previous)
        .map_err(|_| "server.invitation_invalid")?;
    if !server_account_login_trust_matches(&previous.claims, &next.claims) {
        return Err("server.account.server_identity_changed");
    }
    Ok(())
}

pub fn workspace_server_account_manage(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    runtime: &DesktopInterconnectState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<yichen_contracts::WorkspaceServerAccountManageRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    let trace = validate_request(&request, WORKSPACE_SERVER_ACCOUNT_MANAGE_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|error| account_request_validation_code(error.field()))?;
    ensure_workspace_client(mode)?;
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let (workspace_scope, _) = workspaces.capture_remote_scope(
        scope.profile.personal_workspace_id(),
        &request.payload.workspace_id,
        false,
    )?;
    let known = WorkspaceConnectionStore::load(&scope.profile)?
        .into_iter()
        .find(|connection| connection.workspace_id == request.payload.workspace_id)
        .ok_or("workspace.remote_projection_unavailable")?;
    crate::interconnect_runtime::manage_server_account_scoped(
        identity,
        runtime,
        &known,
        &scope,
        &request.payload.action,
    )?;
    identity.check_interconnect_scope(&scope)?;
    workspaces.check_remote_scope(&workspace_scope)?;
    identity.with_current_interconnect_scope(&scope, |_| {
        workspaces.remember_disconnected_if_current(
            &workspace_scope,
            disconnected_entry(&known, WorkspaceConnectionState::MembershipRequired),
        )
    })?;
    succeeded(
        trace,
        request.command_id,
        workspace_snapshot_data(identity, mode, runtime, workspaces)?,
    )
}

pub(crate) fn workspace_server_authorization_manage(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    runtime: &DesktopInterconnectState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<yichen_contracts::WorkspaceServerAuthorizationManageRequest>,
    scope: &crate::auth::AuthenticatedInterconnectScope,
    workspace_scope: &crate::workspace_directory::RemoteWorkspaceScope,
) -> Result<CommandResponseEnvelope<yichen_contracts::ServerAuthorizationManagementResponse>, &'static str> {
    let trace = validate_request(&request, "workspace.server_authorization.manage")?;
    request.payload.validate().map_err(|_| "server.authorization_invalid")?;
    ensure_workspace_client(mode)?;
    identity.check_interconnect_scope(scope)?;
    workspaces.check_remote_scope(workspace_scope)?;
    let known = WorkspaceConnectionStore::load(&scope.profile)?.into_iter()
        .find(|connection| connection.workspace_id == request.payload.workspace_id && connection.kind == WorkspaceEntryKind::Server)
        .ok_or("workspace.remote_projection_unavailable")?;
    let outcome = crate::interconnect_runtime::manage_server_authorization_scoped(
        identity, runtime, &known, scope, &request.payload.request,
    )?;
    let result = outcome.response?;
    let mutation = !matches!(&request.payload.request,
        yichen_contracts::ServerAuthorizationManagementRequest::Snapshot
        | yichen_contracts::ServerAuthorizationManagementRequest::OperationReceipt { .. }
    );
    let after_response = |code| if mutation { "remote.mutation_effect_uncertain" } else { code };
    identity.check_interconnect_scope(scope).map_err(after_response)?;
    workspaces.check_remote_scope(workspace_scope).map_err(after_response)?;
    if let Some(update) = outcome.projection_update {
        crate::interconnect_runtime::commit_authenticated_connection(identity, runtime, scope,
            Some(&known), update.updated_connection, update.selected_locator.as_ref()).map_err(after_response)?;
        identity.with_current_interconnect_scope(scope, |_| {
            workspaces.refresh_remote_projection_if_current(workspace_scope, update.entry, update.page)
        }).map_err(after_response)?;
    }
    identity.with_current_interconnect_scope(scope, |_| workspaces.check_remote_scope(workspace_scope)).map_err(after_response)?;
    succeeded(trace, request.command_id, result).map_err(after_response)
}

pub fn server_account_password_reset(
    context: ServerControlContext<'_>,
    request: CommandEnvelope<yichen_contracts::ServerAccountPasswordResetRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    let trace = validate_request(&request, "server.control.account_password_reset")?;
    request
        .payload
        .validate()
        .map_err(|error| account_request_validation_code(error.field()))?;
    ensure_circle_service(context.mode)?;
    let now = ipc::unix_time_ms()?;
    let material =
        DesktopServerRuntimeMaterial::load(&context.postgres.primary_server_root(), now)?;
    let (person, device) = authenticated_owner(
        context.identity,
        context.postgres,
        &material.license.claims.workspace_id,
    )?;
    yichen_server::PostgresServerAccountStore::new(
        context
            .postgres
            .connect_primary_server_database(context.identity)?,
    )
    .owner_reset_password(
        &material.license.claims.workspace_id,
        &person,
        &device,
        &request.payload.member_id,
        &request.payload.new_password,
        now,
    )
    .map_err(|error| error.code())?;
    succeeded(
        trace,
        request.command_id,
        post_server_mutation_snapshot(context, &material.license.claims.workspace_id)?,
    )
}

fn workspace_join_inner(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    runtime: &DesktopInterconnectState,
    components: &DesktopComponentState,
    network: &DesktopInterconnectNetworkState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<WorkspaceJoinRequest>,
    account: Option<ServerAccountRegistration>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    let trace = validate_request(
        &request,
        if account.is_some() {
            WORKSPACE_SERVER_ACCOUNT_REGISTER_COMMAND
        } else {
            WORKSPACE_INTERCONNECT_JOIN_COMMAND
        },
    )?;
    request
        .payload
        .validate()
        .map_err(|error| connection_validation_code(error.field(), "workspace.join_request_invalid"))?;
    ensure_workspace_client(mode)?;
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let profile = &scope.profile;
    let invitation_code = request.payload.invitation_code.clone();
    let nickname = request.payload.server_nickname.clone();
    let join_password = request.payload.join_password.clone();
    let registration_policy_revision = request.payload.registration_policy_revision;
    let registration_answers = request.payload.registration_answers.clone();
    let target_override = request.payload.target_locator.clone();
    let invitation =
        decode_invitation_code(&invitation_code).map_err(|_| "workspace.invitation_invalid")?;
    if matches!(invitation, WorkspaceInvitation::PersonalDeviceLink { .. }) {
        return Err("personal.independent_root_link_retired");
    }
    let invitation_kind = match &invitation {
        WorkspaceInvitation::Server { .. } => WorkspaceEntryKind::Server,
        WorkspaceInvitation::TrustedDevice { .. }
        | WorkspaceInvitation::PersonalDeviceLink { .. } => WorkspaceEntryKind::TrustedDevice,
    };
    if !request.payload.target.matches(invitation_kind) {
        return Err("workspace.join_target_mismatch");
    }
    if let WorkspaceInvitation::TrustedDevice { invitation } = &invitation {
        if invitation.claims.host_person_id != scope.native.owner_person_id {
            return Err("personal.identity_mismatch");
        }
    }
    let remote_workspace_id = match &invitation {
        WorkspaceInvitation::Server { server_license } => &server_license.claims.workspace_id,
        WorkspaceInvitation::TrustedDevice { invitation } => &invitation.claims.workspace_id,
        WorkspaceInvitation::PersonalDeviceLink { invitation } => {
            &invitation.public.claims.host_workspace_id
        }
    };
    let (workspace_scope, _) = identity.with_current_interconnect_scope(&scope, |profile| {
        workspaces.capture_remote_scope(profile.personal_workspace_id(), remote_workspace_id, false)
    })?;
    let expected_connection = WorkspaceConnectionStore::load(profile)?
        .into_iter()
        .find(|connection| connection.workspace_id == *remote_workspace_id);
    match invitation {
        WorkspaceInvitation::Server { server_license } => {
            let account = account.ok_or("server.account_registration_required")?;
            let nickname = nickname.as_deref().ok_or("server.nickname_required")?;
            let gate = runtime.remote_authentication_gate(
                &server_license.claims.workspace_id,
                &scope.native.owner_person_id,
                &scope.native.device_id,
            )?;
            let _authentication = gate
                .lock()
                .map_err(|_| "remote.session_cache_unavailable")?;
            identity.check_interconnect_scope(&scope)?;
            if WorkspaceConnectionStore::load(profile)?
                .iter()
                .find(|connection| connection.workspace_id == server_license.claims.workspace_id)
                != expected_connection.as_ref()
            {
                return Err("remote.request_context_changed");
            }
            validate_known_server_invitation(expected_connection.as_ref(), &server_license)?;
            let registration_span = crate::interconnect_debug::Span::new("server.registration_submit");
            crate::interconnect_debug::record_command_trace(&trace.trace_id);
            let (_, known, locator) = registration_span.finish(
                crate::interconnect_runtime::submit_server_registration_scoped_with_locator(
                    identity,
                    &server_license,
                    nickname,
                    join_password,
                    registration_policy_revision,
                    registration_answers,
                    Some(account),
                    &scope,
                    target_override.as_deref(),
                ),
            )?;
            identity.check_interconnect_scope(&scope)?;
            workspaces.check_remote_scope(&workspace_scope)?;
            crate::interconnect_runtime::commit_authenticated_connection(
                identity, runtime, &scope,
                expected_connection.as_ref(),
                known.clone(),
                Some(&locator),
            )?;
            identity.with_current_interconnect_scope(&scope, |_| {
                workspaces.remember_disconnected_if_current(
                    &workspace_scope,
                    disconnected_entry(&known, WorkspaceConnectionState::MembershipRequired),
                )
            })?;
        }
        WorkspaceInvitation::TrustedDevice { invitation } => {
            if nickname.is_some() {
                return Err("workspace.peer_join_request_invalid");
            }
            PersonalHostingPreferenceStore::save(&profile, true)?;
            runtime.start_personal_listener(identity, components, network)?;
            let mut known = KnownWorkspaceConnection {
                workspace_id: invitation.claims.workspace_id.clone(),
                display_name: invitation.claims.display_name.clone(),
                kind: WorkspaceEntryKind::TrustedDevice,
                invitation_code,
                server_id: None,
                device_id: Some(invitation.claims.host_device_id),
                application_id: None,
                member_card: None,
                personal_workspace_descriptor: None,
                personal_link_id: None,
                local_alias: None,
                cached_role: None,
                cached_role_id: None,
                cached_role_display_name: None,
                public_description: None,
                cached_role_at_unix_ms: None,
                last_diagnostic: None,
            };
            let locator = crate::interconnect_runtime::resolve_authentication_locator(identity, runtime, &scope, &known)?
                .with_temporary_locator(target_override.as_deref())?;
            match crate::interconnect_runtime::authenticate_invited_workspace_scoped_with_resolved_locator(
                identity,
                runtime,
                &known,
                None,
                &scope,
                locator.clone(),
            ) {
                Ok(update) => {
                    identity.check_interconnect_scope(&scope)?;
                    workspaces.check_remote_scope(&workspace_scope)?;
                    crate::interconnect_runtime::commit_authenticated_connection(
                        identity, runtime, &scope,
                        expected_connection.as_ref(),
                        update.updated_connection,
                        update.selected_locator.as_ref(),
                    )?;
                    synchronize_personal_connection_store_for_profile(profile, runtime)?;
                    identity.with_current_interconnect_scope(&scope, |_| {
                        workspaces.install_remote_projection_if_current(
                            &workspace_scope,
                            update.entry,
                            update.page,
                            false,
                        )
                    })?;
                }
                Err("personal.device_approval_required") => {
                    let now = ipc::unix_time_ms()?.max(1);
                    known.application_id = Some(runtime.current_personal_application_id(&profile)?);
                    known.last_diagnostic = Some(WorkspaceConnectionDiagnostic {
                        kind: WorkspaceConnectionDiagnosticKind::ApprovalRequired,
                        code: "personal.device_approval_required".to_owned(),
                        retryable: true,
                        occurred_at_unix_ms: now,
                    });
                    identity.check_interconnect_scope(&scope)?;
                    workspaces.check_remote_scope(&workspace_scope)?;
                    crate::interconnect_runtime::commit_authenticated_connection(
                        identity, runtime, &scope,
                        expected_connection.as_ref(),
                        known.clone(),
                        Some(&locator),
                    )?;
                    identity.with_current_interconnect_scope(&scope, |_| {
                        workspaces.remember_disconnected_if_current(
                            &workspace_scope,
                            disconnected_entry(
                                &known,
                                WorkspaceConnectionState::MembershipRequired,
                            ),
                        )
                    })?;
                }
                Err(error) => return Err(error),
            }
        }
        WorkspaceInvitation::PersonalDeviceLink { invitation } => {
            if nickname.is_some() {
                return Err("workspace.peer_join_request_invalid");
            }
            PersonalHostingPreferenceStore::save(&profile, true)?;
            runtime.start_personal_listener(identity, components, network)?;
            let known = KnownWorkspaceConnection {
                workspace_id: invitation.public.claims.host_workspace_id.clone(),
                display_name: invitation.public.claims.display_name.clone(),
                kind: WorkspaceEntryKind::TrustedDevice,
                invitation_code,
                server_id: None,
                device_id: Some(invitation.public.claims.host_device_id.clone()),
                application_id: None,
                member_card: None,
                personal_workspace_descriptor: None,
                personal_link_id: Some(invitation.public.claims.link_id.clone()),
                local_alias: None,
                cached_role: None,
                cached_role_id: None,
                cached_role_display_name: None,
                public_description: None,
                cached_role_at_unix_ms: None,
                last_diagnostic: None,
            };
            let existing_connections = WorkspaceConnectionStore::load(&profile)?;
            let existing_same_link = existing_connections.iter().any(|existing| {
                existing.workspace_id == known.workspace_id
                    && existing.personal_link_id == known.personal_link_id
            });
            let staged_for_recovery = !existing_connections
                .iter()
                .any(|existing| existing.workspace_id == known.workspace_id);
            if staged_for_recovery {
                // Persist the one-time code before network I/O so a process interruption can
                // resume the same enrollment. Ordinary pre-proof failures remove this staging
                // record; a durable partial link keeps it for Commit recovery.
                identity.check_interconnect_scope(&scope)?;
                workspaces.check_remote_scope(&workspace_scope)?;
                WorkspaceConnectionStore::upsert_if_current(
                    profile,
                    expected_connection.as_ref(),
                    known.clone(),
                )?;
            }
            let known_before_authentication = known.clone();
            let (entry, page, known) = match authenticate_invited_workspace_scoped(
                identity,
                runtime,
                &known,
                join_password.as_deref(),
                &scope,
            ) {
                Ok(result) => result,
                Err(error) => {
                    identity.check_interconnect_scope(&scope)?;
                    workspaces.check_remote_scope(&workspace_scope)?;
                    let durable_progress =
                        personal_link_record(&profile, &invitation.public.claims.link_id)
                            .is_ok_and(|record| {
                                record.is_some_and(|record| record.revoked_at_unix_ms.is_none())
                            });
                    let preserve_staging =
                        personal_link_join_should_preserve_staging(error, durable_progress);
                    if staged_for_recovery && !preserve_staging {
                        let _ = WorkspaceConnectionStore::remove_if_current(
                            profile,
                            &known_before_authentication,
                        );
                    } else if preserve_staging && (staged_for_recovery || existing_same_link) {
                        let now = ipc::unix_time_ms()?.max(1);
                        let diagnostic = diagnostic_for_error(error, now);
                        let _ = WorkspaceConnectionStore::record_diagnostic(
                            &profile,
                            &known.workspace_id,
                            diagnostic.clone(),
                        );
                        let mut pending = known.clone();
                        pending.last_diagnostic = Some(diagnostic);
                        let _ = identity.with_current_interconnect_scope(&scope, |_| {
                            workspaces.remember_disconnected_if_current(
                                &workspace_scope,
                                disconnected_entry(&pending, connection_state_for_error(error)),
                            )
                        });
                    }
                    return Err(error);
                }
            };
            identity.check_interconnect_scope(&scope)?;
            workspaces.check_remote_scope(&workspace_scope)?;
            let expected = if staged_for_recovery {
                Some(&known_before_authentication)
            } else {
                expected_connection.as_ref()
            };
            WorkspaceConnectionStore::upsert_if_current(profile, expected, known)?;
            synchronize_personal_connection_store_for_profile(profile, runtime)?;
            identity.with_current_interconnect_scope(&scope, |_| {
                workspaces.install_remote_projection_if_current(
                    &workspace_scope,
                    entry,
                    page,
                    false,
                )
            })?;
        }
    }
    identity.check_interconnect_scope(&scope)?;
    let result = workspace_snapshot_data(identity, mode, runtime, workspaces)?;
    identity.check_interconnect_scope(&scope)?;
    succeeded(trace, request.command_id, result)
}

pub fn workspace_server_join_prepare(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    request: CommandEnvelope<WorkspaceServerJoinPrepareRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceServerJoinPrepareResult>, &'static str> {
    crate::interconnect_debug::Span::new("server.join_prepare")
        .finish(workspace_server_join_prepare_inner(identity, mode, request))
}

fn workspace_server_join_prepare_inner(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    request: CommandEnvelope<WorkspaceServerJoinPrepareRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceServerJoinPrepareResult>, &'static str> {
    let trace = validate_request(&request, WORKSPACE_INTERCONNECT_SERVER_JOIN_PREPARE_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|error| connection_validation_code(error.field(), "workspace.join_request_invalid"))?;
    ensure_workspace_client(mode)?;
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let WorkspaceInvitation::Server { server_license } =
        decode_invitation_code(&request.payload.invitation_code)
            .map_err(|_| "workspace.invitation_invalid")?
    else {
        return Err("workspace.join_target_mismatch");
    };
    let known = WorkspaceConnectionStore::load(&scope.profile)?
        .into_iter()
        .find(|connection| connection.workspace_id == server_license.claims.workspace_id);
    validate_known_server_invitation(known.as_ref(), &server_license)?;
    let registration_policy = crate::interconnect_runtime::prepare_server_join_scoped_with_locator(
        identity, &server_license, &scope, request.payload.target_locator.as_deref())?;
    identity.check_interconnect_scope(&scope)?;
    let result = WorkspaceServerJoinPrepareResult {
        server_id: server_license.claims.server_id,
        workspace_id: server_license.claims.workspace_id,
        display_name: server_license.claims.display_name,
        registration_policy,
    };
    succeeded(trace, request.command_id, result)
}

pub fn workspace_activate(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    runtime: &DesktopInterconnectState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<WorkspaceSwitchRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceListResult>, &'static str> {
    let trace = validate_request(&request, WORKSPACE_ACTIVATE_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|_| "workspace.switch_request_invalid")?;
    ensure_workspace_client(mode)?;
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let profile = &scope.profile;
    let target = request.payload.workspace_id.as_str();
    if target == profile.personal_workspace_id() {
        let result = identity.with_current_interconnect_scope(&scope, |profile| {
            workspaces.switch(profile.personal_workspace_id(), target)
        })?;
        return succeeded(trace, request.command_id, result);
    }
    let (workspace_scope, _) = identity.with_current_interconnect_scope(&scope, |profile| {
        workspaces.capture_remote_scope(profile.personal_workspace_id(), target, false)
    })?;
    match identity.with_current_interconnect_scope(&scope, |profile| {
        workspaces.switch(profile.personal_workspace_id(), target)
    }) {
        Ok(result) => return succeeded(trace, request.command_id, result),
        Err("workspace.remote_connection_required" | "workspace.remote_projection_unavailable") => {
        }
        Err(error) => return Err(error),
    }
    let known = WorkspaceConnectionStore::load(&profile)?
        .into_iter()
        .find(|connection| connection.workspace_id == target)
        .ok_or("workspace.remote_projection_unavailable")?;
    let update =
        match crate::interconnect_runtime::authenticate_known_workspace_scoped_with_locator(identity, runtime, &known, &scope, None) {
            Ok(value) => value,
            Err(error) => {
                identity.check_interconnect_scope(&scope)?;
                workspaces.check_remote_scope(&workspace_scope)?;
                let now = ipc::unix_time_ms()?;
                let diagnostic = diagnostic_for_error(error, now);
                let _ = WorkspaceConnectionStore::record_diagnostic(
                    &profile,
                    &known.workspace_id,
                    diagnostic.clone(),
                );
                let mut failed = known.clone();
                failed.last_diagnostic = Some(diagnostic);
                let _ = identity.with_current_interconnect_scope(&scope, |_| {
                    workspaces.remember_disconnected_if_current(
                        &workspace_scope,
                        disconnected_entry(&failed, connection_state_for_error(error)),
                    )
                });
                return Err(error);
            }
        };
    identity.check_interconnect_scope(&scope)?;
    workspaces.check_remote_scope(&workspace_scope)?;
    let trusted_device = update.updated_connection.kind == WorkspaceEntryKind::TrustedDevice;
    crate::interconnect_runtime::commit_authenticated_connection(identity, runtime, &scope,
        Some(&known), update.updated_connection, update.selected_locator.as_ref())?;
    if trusted_device {
        synchronize_personal_connection_store_for_profile(profile, runtime)?;
    }
    let result = identity.with_current_interconnect_scope(&scope, |profile| {
        workspaces.install_remote_projection_if_current(&workspace_scope, update.entry, update.page, true)?;
        workspaces.list(profile.personal_workspace_id())
    })?;
    succeeded(trace, request.command_id, result)
}

pub fn workspace_reconnect(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    runtime: &DesktopInterconnectState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<WorkspaceReconnectRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    crate::interconnect_debug::Span::new("workspace.reconnect").finish(workspace_reconnect_inner(
        identity, mode, runtime, workspaces, request,
    ))
}

fn workspace_reconnect_inner(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    runtime: &DesktopInterconnectState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<WorkspaceReconnectRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    let trace = validate_request(&request, WORKSPACE_INTERCONNECT_RECONNECT_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|error| connection_validation_code(error.field(), "workspace.reconnect_request_invalid"))?;
    ensure_workspace_client(mode)?;
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let profile = &scope.profile;
    let (workspace_scope, _) = identity.with_current_interconnect_scope(&scope, |profile| {
        workspaces.capture_remote_scope(
            profile.personal_workspace_id(),
            &request.payload.workspace_id,
            false,
        )
    })?;
    let known = WorkspaceConnectionStore::load(&profile)?
        .into_iter()
        .find(|connection| connection.workspace_id == request.payload.workspace_id)
        .ok_or("workspace.remote_projection_unavailable")?;
    if let Some(locator) = request.payload.target_locator.as_deref() {
        let (target, selector) = crate::interconnect_runtime::target_locator::verified_known_target(identity, runtime, &scope, &known)?;
        let observed = WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&selector))?;
        identity.check_interconnect_scope(&scope)?;
        WorkspaceConnectionStore::set_target_locator(&scope, &target, &selector, &known,
            Some(observed.locator_revision), Some(locator))?;
        identity.check_interconnect_scope(&scope)?;
        runtime.retire_locator_transports(&known.workspace_id)?;
    }
    let update =
        match crate::interconnect_runtime::authenticate_known_workspace_scoped_with_locator(identity, runtime, &known, &scope, None) {
            Ok(value) => value,
            Err(error) => {
                identity.check_interconnect_scope(&scope)?;
                workspaces.check_remote_scope(&workspace_scope)?;
                let state = connection_state_for_error(error);
                let now = ipc::unix_time_ms()?;
                let diagnostic = diagnostic_for_error(error, now);
                let _ = WorkspaceConnectionStore::record_diagnostic(
                    &profile,
                    &known.workspace_id,
                    diagnostic.clone(),
                );
                let mut failed = known.clone();
                failed.last_diagnostic = Some(diagnostic);
                let _ = identity.with_current_interconnect_scope(&scope, |_| {
                    workspaces.remember_disconnected_if_current(
                        &workspace_scope,
                        disconnected_entry(&failed, state),
                    )
                });
                return Err(error);
            }
        };
    identity.check_interconnect_scope(&scope)?;
    workspaces.check_remote_scope(&workspace_scope)?;
    let trusted_device = update.updated_connection.kind == WorkspaceEntryKind::TrustedDevice;
    crate::interconnect_runtime::commit_authenticated_connection(identity, runtime, &scope,
        Some(&known), update.updated_connection, update.selected_locator.as_ref())?;
    if trusted_device {
        synchronize_personal_connection_store_for_profile(profile, runtime)?;
    }
    identity.with_current_interconnect_scope(&scope, |_| {
        workspaces.install_remote_projection_if_current(&workspace_scope, update.entry, update.page, false)
    })?;
    let result = workspace_snapshot_data(identity, mode, runtime, workspaces)?;
    identity.check_interconnect_scope(&scope)?;
    succeeded(trace, request.command_id, result)
}

pub fn workspace_forget(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    runtime: &DesktopInterconnectState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<WorkspaceForgetRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    let trace = validate_request(&request, WORKSPACE_INTERCONNECT_FORGET_COMMAND)?;
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let profile = &scope.profile;
    let (workspace_scope, _) = identity.with_current_interconnect_scope(&scope, |profile| {
        workspaces.capture_remote_scope(
            profile.personal_workspace_id(),
            &request.payload.workspace_id,
            false,
        )
    })?;
    let known = WorkspaceConnectionStore::load(&profile)?
        .into_iter()
        .find(|connection| connection.workspace_id == request.payload.workspace_id)
        .ok_or("workspace.remote_projection_unavailable")?;
    // Final local removal and credential cleanup must exclude a new login.
    let removal_gate = if known.kind == WorkspaceEntryKind::Server {
        Some(runtime.remote_authentication_gate(
            &known.workspace_id,
            &scope.native.owner_person_id,
            &scope.native.device_id,
        )?)
    } else {
        None
    };
    let mut removal_guard = None;
    if !leave_then_remove(
        &known,
        || {
            if known
                .member_card
                .as_ref()
                .is_some_and(|card| card.claims.account_authorization.is_some())
            {
                crate::interconnect_runtime::manage_server_account_scoped(
                    identity,
                    runtime,
                    &known,
                    &scope,
                    &yichen_contracts::ServerAccountManagementRequest::Logout {
                        all_devices: false,
                    },
                )
            } else {
                leave_known_server_workspace_scoped(identity, &known, &scope)
            }
        },
        || {
            if let Some(gate) = removal_gate.as_ref() {
                removal_guard = Some(
                    gate.lock()
                        .map_err(|_| "remote.session_cache_unavailable")?,
                );
            }
            identity.check_interconnect_scope(&scope)?;
            workspaces.check_remote_scope(&workspace_scope)?;
            WorkspaceConnectionStore::remove_if_current(profile, &known)
        },
    )? {
        return Err("workspace.remote_projection_unavailable");
    }
    identity.with_current_interconnect_scope(&scope, |_| {
        workspaces.forget_remote_workspace_if_current(&workspace_scope)
    })?;
    runtime.invalidate_remote_session(&request.payload.workspace_id)?;
    let _ = WorkspaceJoinPasswordStore::delete(&profile, &request.payload.workspace_id);
    crate::interconnect_runtime::forget_server_account_grants(&scope, &known)?;
    drop(removal_guard);
    let result = workspace_snapshot_data(identity, mode, runtime, workspaces)?;
    identity.check_interconnect_scope(&scope)?;
    succeeded(trace, request.command_id, result)
}

fn leave_then_remove(
    connection: &KnownWorkspaceConnection,
    leave_server: impl FnOnce() -> Result<(), &'static str>,
    remove_local: impl FnOnce() -> Result<bool, &'static str>,
) -> Result<bool, &'static str> {
    if connection.kind == WorkspaceEntryKind::Server && connection.member_card.is_some() {
        if let Err(error) = leave_server() {
            let account_inactive = connection
                .member_card
                .as_ref()
                .is_some_and(|card| card.claims.account_authorization.is_some())
                && matches!(
                    error,
                    "server.account_login_required"
                        | "server.account.credentials_rejected"
                        | "server.membership_required"
                );
            if !account_inactive {
                return Err(error);
            }
        }
    }
    remove_local()
}

pub fn workspace_local_alias_set(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    runtime: &DesktopInterconnectState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<WorkspaceLocalAliasSetRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    let trace = validate_request(&request, WORKSPACE_INTERCONNECT_LOCAL_ALIAS_SET_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|_| "workspace.local_alias_invalid")?;
    let profile = identity
        .authenticated_interconnect_profile()?
        .ok_or("identity.authentication_required")?;
    let alias = request
        .payload
        .local_alias
        .map(|alias| alias.trim().to_owned())
        .filter(|alias| !alias.is_empty());
    if !WorkspaceConnectionStore::set_local_alias(&profile, &request.payload.workspace_id, alias)? {
        return Err("workspace.remote_projection_unavailable");
    }
    let result = workspace_snapshot_data(identity, mode, runtime, workspaces)?;
    succeeded(trace, request.command_id, result)
}

pub fn personal_beichen_set(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    runtime: &DesktopInterconnectState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<PersonalHostingSetRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    let trace = validate_request(&request, "workspace.interconnect.personal_beichen_set")?;
    let profile = identity
        .authenticated_interconnect_profile()?
        .ok_or("identity.authentication_required")?;
    crate::interconnect_preferences::PersonalBeichenPreferenceStore::save(
        &profile,
        request.payload.enabled,
    )?;
    let result = workspace_snapshot_data(identity, mode, runtime, workspaces)?;
    succeeded(trace, request.command_id, result)
}

pub fn personal_workspace_name_set(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    runtime: &DesktopInterconnectState,
    network: &DesktopInterconnectNetworkState,
    components: &DesktopComponentState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<yichen_contracts::PersonalWorkspaceNameSetRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    let trace = validate_request(&request, "workspace.interconnect.personal_name_set")?;
    request
        .payload
        .validate()
        .map_err(|_| "workspace.personal_name_invalid")?;
    let profile = identity
        .authenticated_interconnect_profile()?
        .ok_or("identity.authentication_required")?;
    runtime.update_personal_workspace_name(
        identity,
        components,
        network,
        &profile,
        &request.payload.display_name,
    )?;
    let result = workspace_snapshot_data(identity, mode, runtime, workspaces)?;
    succeeded(trace, request.command_id, result)
}

pub fn server_profile_set(
    context: ServerControlContext<'_>,
    network: &DesktopInterconnectNetworkState,
    request: CommandEnvelope<yichen_contracts::ServerProfileSetRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    let trace = validate_request(&request, "server.control.profile_set")?;
    request
        .payload
        .validate()
        .map_err(|_| "server.profile_invalid")?;
    let (mode_revision, _, circle_service) = context.mode.listener_hosting_revision()?;
    if !circle_service { return Err("server.circle_service_unavailable"); }
    let expected_scope = context.identity.authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let check = || {
        let (revision, _, circle_service) = context.mode.listener_hosting_revision()?;
        if revision != mode_revision || !circle_service {
            return Err(crate::interconnect_runtime::LISTENER_START_SUPERSEDED);
        }
        context.identity.check_interconnect_scope(&expected_scope)
    };
    let now = ipc::unix_time_ms()?;
    let root = context.postgres.primary_server_root();
    let material = DesktopServerRuntimeMaterial::load(&root, now)?;
    let (client, authorization) = crate::server_runtime_binding::authorize_active_client(
        context.identity,
        context
            .postgres
            .connect_primary_server_database(context.identity)?,
        &material.license,
    )?;
    let update = || {
        DesktopServerRuntimeMaterial::set_profile_authorized(
            &root,
            now,
            &authorization,
            client,
            &request.payload,
        )
    };
    if request.payload.display_name == material.license.claims.display_name {
        check()?;
        update()?;
    } else {
        context.runtime.update_server_profile(
            context.identity,
            context.postgres,
            current_server_content_catalog(context.identity, context.components, context.runtime)?,
            network,
            &expected_scope,
            &check,
            update,
        )?;
    }
    let result = post_server_mutation_snapshot(context, &material.license.claims.workspace_id)?;
    succeeded(trace, request.command_id, result)
}

pub fn personal_hosting_set(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    runtime: &DesktopInterconnectState,
    network: &DesktopInterconnectNetworkState,
    components: &DesktopComponentState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<PersonalHostingSetRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    let trace = validate_request(
        &request,
        WORKSPACE_INTERCONNECT_PERSONAL_HOSTING_SET_COMMAND,
    )?;
    let profile = identity
        .authenticated_interconnect_profile()?
        .ok_or("identity.authentication_required")?;
    if request.payload.enabled {
        if !mode.personal_device_service_available()? {
            return Err("interconnect.personal_device_service_unavailable");
        }
        runtime.start_personal_listener(identity, components, network)?;
        if let Err(error) = PersonalHostingPreferenceStore::save(&profile, true) {
            let _ = runtime.stop_personal_listener();
            return Err(error);
        }
    } else {
        PersonalHostingPreferenceStore::save(&profile, false)?;
        runtime.stop_personal_listener()?;
    }
    let result = workspace_snapshot_data(identity, mode, runtime, workspaces)?;
    succeeded(trace, request.command_id, result)
}

pub fn personal_join_password_set(
    identity: &DesktopIdentityState,
    _mode: &DesktopModeState,
    _runtime: &DesktopInterconnectState,
    _network: &DesktopInterconnectNetworkState,
    _components: &DesktopComponentState,
    _workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<PersonalJoinPasswordSetRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    validate_request(
        &request,
        WORKSPACE_INTERCONNECT_PERSONAL_JOIN_PASSWORD_SET_COMMAND,
    )?;
    identity
        .authenticated_interconnect_profile()?
        .ok_or("identity.authentication_required")?;
    Err("personal.join_password_retired")
}

pub fn personal_join_password_disable(
    identity: &DesktopIdentityState,
    _mode: &DesktopModeState,
    _runtime: &DesktopInterconnectState,
    _network: &DesktopInterconnectNetworkState,
    _components: &DesktopComponentState,
    _workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<PersonalJoinPasswordDisableRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceInterconnectSnapshot>, &'static str> {
    validate_request(
        &request,
        WORKSPACE_INTERCONNECT_PERSONAL_JOIN_PASSWORD_DISABLE_COMMAND,
    )?;
    identity
        .authenticated_interconnect_profile()?
        .ok_or("identity.authentication_required")?;
    Err("personal.join_password_retired")
}

pub fn personal_device_trust_snapshot(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    request: CommandEnvelope<PersonalDeviceTrustSnapshotRequest>,
) -> Result<CommandResponseEnvelope<PersonalDeviceTrustSnapshot>, &'static str> {
    let trace = validate_request(&request, PERSONAL_DEVICE_TRUST_SNAPSHOT_COMMAND)?;
    let profile = identity
        .authenticated_interconnect_profile()?
        .ok_or("identity.authentication_required")?;
    succeeded(
        trace,
        request.command_id,
        runtime.personal_trust_snapshot(&profile)?,
    )
}

pub fn personal_device_application_approve(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    request: CommandEnvelope<PersonalDeviceApplicationDecisionRequest>,
) -> Result<CommandResponseEnvelope<PersonalDeviceTrustSnapshot>, &'static str> {
    let trace = validate_request(&request, PERSONAL_DEVICE_APPLICATION_APPROVE_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|_| "personal.device_application_request_invalid")?;
    let now = ipc::unix_time_ms()?.max(1);
    identity
        .with_authenticated_interconnect_material(|_, device, profile| {
            runtime.approve_personal_device(profile, &request.payload.application_id, device, now)
        })?
        .ok_or("identity.authentication_required")??;
    let profile = identity
        .authenticated_interconnect_profile()?
        .ok_or("identity.authentication_required")?;
    synchronize_personal_connection_store(identity, runtime)?;
    succeeded(
        trace,
        request.command_id,
        runtime.personal_trust_snapshot(&profile)?,
    )
}

pub fn personal_device_application_reject(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    request: CommandEnvelope<PersonalDeviceApplicationDecisionRequest>,
) -> Result<CommandResponseEnvelope<PersonalDeviceTrustSnapshot>, &'static str> {
    let trace = validate_request(&request, PERSONAL_DEVICE_APPLICATION_REJECT_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|_| "personal.device_application_request_invalid")?;
    let profile = identity
        .authenticated_interconnect_profile()?
        .ok_or("identity.authentication_required")?;
    runtime.reject_personal_device(
        &profile,
        &request.payload.application_id,
        ipc::unix_time_ms()?.max(1),
    )?;
    succeeded(
        trace,
        request.command_id,
        runtime.personal_trust_snapshot(&profile)?,
    )
}

pub fn personal_trusted_device_revoke(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    request: CommandEnvelope<PersonalTrustedDeviceRevokeRequest>,
) -> Result<CommandResponseEnvelope<PersonalDeviceTrustSnapshot>, &'static str> {
    let trace = validate_request(&request, PERSONAL_TRUSTED_DEVICE_REVOKE_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|_| "personal.trusted_device_request_invalid")?;
    let now = ipc::unix_time_ms()?.max(1);
    identity
        .with_authenticated_interconnect_material(|_, device, profile| {
            runtime.revoke_personal_device(profile, &request.payload.device_id, device, now)
        })?
        .ok_or("identity.authentication_required")??;
    let profile = identity
        .authenticated_interconnect_profile()?
        .ok_or("identity.authentication_required")?;
    synchronize_personal_connection_store(identity, runtime)?;
    succeeded(
        trace,
        request.command_id,
        runtime.personal_trust_snapshot(&profile)?,
    )
}

pub fn server_snapshot(
    context: ServerControlContext<'_>,
    request: CommandEnvelope<ServerControlSnapshotRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    let trace = validate_request(&request, SERVER_CONTROL_SNAPSHOT_COMMAND)?;
    let result = read_only_server_snapshot_data(context)?;
    succeeded(trace, request.command_id, result)
}

pub fn server_health_refresh(
    context: ServerControlContext<'_>,
    request: CommandEnvelope<ServerControlSnapshotRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    let trace = validate_request(&request, SERVER_CONTROL_HEALTH_REFRESH_COMMAND)?;
    let result = read_only_server_health_refresh_data(context)?;
    succeeded(trace, request.command_id, result)
}

pub fn server_repair(
    context: ServerControlContext<'_>,
    network: &DesktopInterconnectNetworkState,
    firewall: &DesktopWindowsFirewallState,
    request: CommandEnvelope<ServerControlSnapshotRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    let trace = validate_request(&request, SERVER_CONTROL_REPAIR_COMMAND)?;
    let result = explicit_server_repair_data(context, network, firewall)?;
    succeeded(trace, request.command_id, result)
}

pub fn server_forum_snapshot(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    postgres: &DesktopPostgresState,
    request: CommandEnvelope<ServerForumControlSnapshotRequest>,
) -> Result<CommandResponseEnvelope<ServerForumControlSnapshot>, &'static str> {
    let trace = validate_request(&request, SERVER_CONTROL_FORUM_SNAPSHOT_COMMAND)?;
    ensure_circle_service(mode)?;
    let result = server_forum_snapshot_data(identity, postgres)?;
    succeeded(trace, request.command_id, result)
}

pub fn server_forum_board_create(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    postgres: &DesktopPostgresState,
    request: CommandEnvelope<ServerForumControlCreateBoardRequest>,
) -> Result<CommandResponseEnvelope<ServerForumControlSnapshot>, &'static str> {
    let trace = validate_request(&request, SERVER_CONTROL_FORUM_BOARD_CREATE_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|_| "server.forum_board_invalid")?;
    ensure_circle_service(mode)?;
    let now = ipc::unix_time_ms()?.max(1);
    let (workspace_id, actor_person_id, actor_device_id) = server_owner(identity, postgres, now)?;
    PostgresForumStore::new(postgres.connect_primary_server_database(identity)?)
        .create_board(&ServerForumBoardCreateRequest {
            actor: ServerForumAdminActor {
                workspace_id,
                actor_person_id,
                actor_device_id,
                updated_at_unix_ms: now,
            },
            display_name: request.payload.display_name,
            description: request.payload.description,
            sort_order: request.payload.sort_order,
        })
        .map_err(map_forum_control_error)?;
    let result = server_forum_snapshot_data(identity, postgres)?;
    succeeded(trace, request.command_id, result)
}

pub fn server_forum_tag_create(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    postgres: &DesktopPostgresState,
    request: CommandEnvelope<ServerForumControlCreateTagRequest>,
) -> Result<CommandResponseEnvelope<ServerForumControlSnapshot>, &'static str> {
    let trace = validate_request(&request, SERVER_CONTROL_FORUM_TAG_CREATE_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|_| "server.forum_tag_invalid")?;
    ensure_circle_service(mode)?;
    let now = ipc::unix_time_ms()?;
    let (workspace_id, actor_person_id, actor_device_id) = server_owner(identity, postgres, now)?;
    PostgresForumStore::new(postgres.connect_primary_server_database(identity)?)
        .create_tag(&ServerForumTagCreateRequest {
            actor: ServerForumAdminActor {
                workspace_id,
                actor_person_id,
                actor_device_id,
                updated_at_unix_ms: now,
            },
            label: request.payload.label,
        })
        .map_err(map_forum_control_error)?;
    let result = server_forum_snapshot_data(identity, postgres)?;
    succeeded(trace, request.command_id, result)
}

pub fn server_forum_board_merge(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    postgres: &DesktopPostgresState,
    request: CommandEnvelope<ServerForumControlMergeBoardRequest>,
) -> Result<CommandResponseEnvelope<ServerForumControlSnapshot>, &'static str> {
    let trace = validate_request(&request, SERVER_CONTROL_FORUM_BOARD_MERGE_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|_| "server.forum_board_merge_invalid")?;
    ensure_circle_service(mode)?;
    let now = ipc::unix_time_ms()?;
    let (workspace_id, actor_person_id, actor_device_id) = server_owner(identity, postgres, now)?;
    PostgresForumStore::new(postgres.connect_primary_server_database(identity)?)
        .merge_board(&ServerForumBoardMergeRequest {
            actor: ServerForumAdminActor {
                workspace_id,
                actor_person_id,
                actor_device_id,
                updated_at_unix_ms: now,
            },
            source_board_id: request.payload.source_board_id,
            target_board_id: request.payload.target_board_id,
        })
        .map_err(map_forum_control_error)?;
    let result = server_forum_snapshot_data(identity, postgres)?;
    succeeded(trace, request.command_id, result)
}

pub fn server_forum_board_roles_set(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    postgres: &DesktopPostgresState,
    request: CommandEnvelope<ServerForumControlSetBoardRolesRequest>,
) -> Result<CommandResponseEnvelope<ServerForumControlSnapshot>, &'static str> {
    let trace = validate_request(&request, SERVER_CONTROL_FORUM_BOARD_ROLES_SET_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|_| "server.forum_board_roles_invalid")?;
    ensure_circle_service(mode)?;
    let now = ipc::unix_time_ms()?;
    let (workspace_id, actor_person_id, actor_device_id) = server_owner(identity, postgres, now)?;
    PostgresForumStore::new(postgres.connect_primary_server_database(identity)?)
        .set_board_allowed_roles(&ServerForumBoardRolesSetRequest {
            actor: ServerForumAdminActor {
                workspace_id,
                actor_person_id,
                actor_device_id,
                updated_at_unix_ms: now,
            },
            board_id: request.payload.board_id,
            allowed_role_ids: request.payload.allowed_role_ids,
        })
        .map_err(map_forum_control_error)?;
    let result = server_forum_snapshot_data(identity, postgres)?;
    succeeded(trace, request.command_id, result)
}

pub fn server_application_review(
    context: ServerControlContext<'_>,
    request: CommandEnvelope<ServerApplicationReviewRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    let ServerControlContext {
        identity,
        mode,
        postgres,
        ..
    } = context;
    let trace = validate_request(&request, SERVER_CONTROL_APPLICATION_REVIEW_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|_| "server.application_review_invalid")?;
    ensure_circle_service(mode)?;
    let now = ipc::unix_time_ms()?;
    let material = DesktopServerRuntimeMaterial::load(&postgres.primary_server_root(), now)?;
    let reviewer = authenticated_owner(identity, postgres, &material.license.claims.workspace_id)?;
    let store = PostgresMembershipStore::new(postgres.connect_primary_server_database(identity)?);
    let service = ServerMembershipService::new(&store, &material.signing_key);
    let review = ServerMemberReviewRequest {
        application_id: request.payload.application_id,
        reviewer_person_id: reviewer.0,
        reviewer_device_id: reviewer.1,
        approve: request.payload.approve,
        primary_role_id: request.payload.primary_role_id,
        group_ids: if request.payload.approve {
            vec![SERVER_MEMBER_CARD_DEFAULT_GROUP.to_owned()]
        } else {
            Vec::new()
        },
        decided_at_unix_ms: now,
        member_card_expires_at_unix_ms: if request.payload.approve {
            now.saturating_add(180 * 24 * 60 * 60 * 1_000)
        } else {
            0
        },
    };
    if review.approve {
        service
            .approve(&review)
            .map_err(|_| "server.application_review_failed")?;
    } else {
        service
            .reject(&review)
            .map_err(|_| "server.application_review_failed")?;
    }
    let result = post_server_mutation_snapshot(context, &material.license.claims.workspace_id)?;
    succeeded(trace, request.command_id, result)
}

pub fn server_registration_policy_set(
    context: ServerControlContext<'_>,
    request: CommandEnvelope<ServerRegistrationPolicySetRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    let ServerControlContext {
        identity,
        mode,
        postgres,
        ..
    } = context;
    let trace = validate_request(&request, SERVER_CONTROL_REGISTRATION_POLICY_SET_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|_| "server.registration_policy_invalid")?;
    ensure_circle_service(mode)?;
    let now = ipc::unix_time_ms()?;
    let material = DesktopServerRuntimeMaterial::load(&postgres.primary_server_root(), now)?;
    let actor = authenticated_owner(identity, postgres, &material.license.claims.workspace_id)?;
    let workspace_id = material.license.claims.workspace_id;
    PostgresRegistrationStore::new(postgres.connect_primary_server_database(identity)?)
        .configure_registration_policy(&ServerRegistrationPolicyUpdateRequest {
            workspace_id: workspace_id.clone(),
            actor_person_id: actor.0,
            actor_device_id: actor.1,
            expected_revision: request.payload.expected_revision,
            password_required: request.payload.password_required,
            fields: request.payload.fields,
            updated_at_unix_ms: now,
        })
        .map_err(|error| match error.kind() {
            ServerRegistrationErrorKind::StateConflict => "server.registration_policy_changed",
            ServerRegistrationErrorKind::SecretMissing => "server.join_password_required",
            _ => "server.registration_policy_update_failed",
        })?;
    let result = post_server_mutation_snapshot(context, &workspace_id)?;
    succeeded(trace, request.command_id, result)
}

pub fn server_roles_set(
    context: ServerControlContext<'_>,
    request: CommandEnvelope<ServerRolesSetRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    let ServerControlContext {
        identity,
        mode,
        postgres,
        ..
    } = context;
    let trace = validate_request(&request, SERVER_CONTROL_ROLES_SET_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|_| "server.roles_invalid")?;
    ensure_circle_service(mode)?;
    let now = ipc::unix_time_ms()?;
    let material = DesktopServerRuntimeMaterial::load(&postgres.primary_server_root(), now)?;
    let workspace_id = material.license.claims.workspace_id;
    let actor = authenticated_owner(identity, postgres, &workspace_id)?;
    let store = PostgresPolicyStore::new(postgres.connect_primary_server_database(identity)?);
    let current = store
        .snapshot(&workspace_id)
        .map_err(|_| "server.policy_unavailable")?;
    let role_deletes = current
        .roles
        .iter()
        .filter(|role| {
            !role.system_role
                && !request
                    .payload
                    .roles
                    .iter()
                    .any(|replacement| replacement.role_id == role.role_id)
        })
        .map(|role| role.role_id.clone())
        .collect();
    store
        .configure(&ServerPolicyUpdateRequest {
            workspace_id: workspace_id.clone(),
            actor_person_id: actor.0,
            actor_device_id: actor.1,
            expected_policy_generation: request.payload.expected_policy_generation,
            role_upserts: request.payload.roles,
            role_deletes,
            visibility_upserts: Vec::new(),
            visibility_deletes: Vec::new(),
            updated_at_unix_ms: now,
        })
        .map_err(|_| "server.roles_update_failed")?;
    let result = post_server_mutation_snapshot(context, &workspace_id)?;
    succeeded(trace, request.command_id, result)
}

pub fn server_member_role_set(
    context: ServerControlContext<'_>,
    request: CommandEnvelope<ServerMemberRoleSetRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    let ServerControlContext {
        identity,
        mode,
        postgres,
        ..
    } = context;
    let trace = validate_request(&request, SERVER_CONTROL_MEMBER_ROLE_SET_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|_| "server.member_role_invalid")?;
    ensure_circle_service(mode)?;
    let now = ipc::unix_time_ms()?;
    let material = DesktopServerRuntimeMaterial::load(&postgres.primary_server_root(), now)?;
    let _ = authenticated_owner(identity, postgres, &material.license.claims.workspace_id)?;
    let store = PostgresMembershipStore::new(postgres.connect_primary_server_database(identity)?);
    ServerMembershipService::new(&store, &material.signing_key)
        .set_member_role(
            &material.license.claims.workspace_id,
            &request.payload.member_id,
            &request.payload.primary_role_id,
            now,
        )
        .map_err(|error| {
            map_legacy_member_management_error(error.kind(), "server.member_role_update_failed")
        })?;
    let result = post_server_mutation_snapshot(context, &material.license.claims.workspace_id)?;
    succeeded(trace, request.command_id, result)
}

pub fn server_member_profile_set(
    context: ServerControlContext<'_>,
    request: CommandEnvelope<yichen_contracts::ServerMemberProfileSetRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    let ServerControlContext {
        identity,
        mode,
        postgres,
        ..
    } = context;
    let trace = validate_request(&request, SERVER_CONTROL_MEMBER_PROFILE_SET_COMMAND)?;
    ensure_circle_service(mode)?;
    let now = ipc::unix_time_ms()?;
    let material = DesktopServerRuntimeMaterial::load(&postgres.primary_server_root(), now)?;
    let workspace_id = &material.license.claims.workspace_id;
    authenticated_owner(identity, postgres, workspace_id)?;
    PostgresMembershipStore::new(postgres.connect_primary_server_database(identity)?)
        .set_member_profile(workspace_id, &request.payload, now)
        .map_err(|_| "server.member_profile_update_failed")?;
    succeeded(
        trace,
        request.command_id,
        post_server_mutation_snapshot(context, workspace_id)?,
    )
}

pub fn server_member_status_set(
    context: ServerControlContext<'_>,
    request: CommandEnvelope<ServerMemberStatusSetRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    let ServerControlContext {
        identity,
        mode,
        postgres,
        ..
    } = context;
    let trace = validate_request(&request, SERVER_CONTROL_MEMBER_STATUS_SET_COMMAND)?;
    ensure_circle_service(mode)?;
    let now = ipc::unix_time_ms()?;
    let material = DesktopServerRuntimeMaterial::load(&postgres.primary_server_root(), now)?;
    let _ = authenticated_owner(identity, postgres, &material.license.claims.workspace_id)?;
    if !matches!(
        request.payload.status,
        ServerMemberStatus::Active | ServerMemberStatus::Suspended
    ) {
        return Err("server.member_status_invalid");
    }
    let store = PostgresMembershipStore::new(postgres.connect_primary_server_database(identity)?);
    ServerMembershipService::new(&store, &material.signing_key)
        .set_member_status(
            &material.license.claims.workspace_id,
            &request.payload.member_id,
            request.payload.status,
            now,
        )
        .map_err(|error| {
            map_legacy_member_management_error(error.kind(), "server.member_status_update_failed")
        })?;
    let result = post_server_mutation_snapshot(context, &material.license.claims.workspace_id)?;
    succeeded(trace, request.command_id, result)
}

pub fn server_member_device_revoke(
    context: ServerControlContext<'_>,
    request: CommandEnvelope<ServerMemberDeviceRevokeRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    let ServerControlContext {
        identity,
        mode,
        postgres,
        ..
    } = context;
    let trace = validate_request(&request, SERVER_CONTROL_MEMBER_DEVICE_REVOKE_COMMAND)?;
    ensure_circle_service(mode)?;
    request
        .payload
        .validate()
        .map_err(|_| "server.member_device_invalid")?;
    let now = ipc::unix_time_ms()?;
    let material = DesktopServerRuntimeMaterial::load(&postgres.primary_server_root(), now)?;
    let _ = authenticated_owner(identity, postgres, &material.license.claims.workspace_id)?;
    let store = PostgresMembershipStore::new(postgres.connect_primary_server_database(identity)?);
    ServerMembershipService::new(&store, &material.signing_key)
        .revoke_member_device(
            &material.license.claims.workspace_id,
            &request.payload.member_id,
            &request.payload.device_id,
            now,
        )
        .map_err(|error| {
            map_legacy_member_management_error(error.kind(), "server.member_device_revoke_failed")
        })?;
    let result = post_server_mutation_snapshot(context, &material.license.claims.workspace_id)?;
    succeeded(trace, request.command_id, result)
}

const fn map_legacy_member_management_error(
    kind: ServerMembershipErrorKind,
    fallback: &'static str,
) -> &'static str {
    match kind {
        ServerMembershipErrorKind::AuthorizationManagementRequired => {
            "server.authorization_management_required"
        }
        ServerMembershipErrorKind::InvalidInput
        | ServerMembershipErrorKind::ReviewerNotOwner
        | ServerMembershipErrorKind::Expired
        | ServerMembershipErrorKind::SignatureInvalid
        | ServerMembershipErrorKind::StateConflict
        | ServerMembershipErrorKind::DeviceLimitReached
        | ServerMembershipErrorKind::NotFound
        | ServerMembershipErrorKind::CorruptRecord
        | ServerMembershipErrorKind::CryptoFailed
        | ServerMembershipErrorKind::DatabaseFailure
        | ServerMembershipErrorKind::Unavailable => fallback,
    }
}

pub fn server_content_availability_set(
    context: ServerControlContext<'_>,
    request: CommandEnvelope<ServerContentAvailabilitySetRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    let ServerControlContext {
        identity,
        mode,
        runtime,
        components,
        postgres,
        ..
    } = context;
    let trace = validate_request(&request, SERVER_CONTROL_CONTENT_AVAILABILITY_SET_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|_| "server.content_availability_invalid")?;
    let now = ipc::unix_time_ms()?;
    ensure_circle_service(mode)?;
    let material = DesktopServerRuntimeMaterial::load(&postgres.primary_server_root(), now)?;
    let actor = authenticated_owner(identity, postgres, &material.license.claims.workspace_id)?;
    if request.payload.content_id == "server.forum" {
        PostgresForumStore::new(postgres.connect_primary_server_database(identity)?)
            .set_enabled_and_content_access(
                &ServerForumSettingsChangeRequest {
                    actor: ServerForumAdminActor {
                        workspace_id: material.license.claims.workspace_id.clone(),
                        actor_person_id: actor.0,
                        actor_device_id: actor.1,
                        updated_at_unix_ms: now,
                    },
                    enabled: request.payload.enabled,
                },
                Some(request.payload.expected_policy_generation),
                Some(&request.payload.allowed_role_ids),
            )
            .map_err(|_| "server.content_availability_update_failed")?;
    } else {
        let catalog = current_server_content_catalog(identity, components, runtime)?;
        let store = PostgresServerWorkspacePageStore::with_catalog(
            postgres.connect_primary_server_database(identity)?,
            catalog,
        );
        store
            .set_content_access(
                &material.license.claims.workspace_id,
                &request.payload.content_id,
                request.payload.enabled,
                &request.payload.allowed_role_ids,
                request.payload.expected_policy_generation,
                now,
            )
            .map_err(|_| "server.content_availability_update_failed")?;
    }
    let result = post_server_mutation_snapshot(context, &material.license.claims.workspace_id)?;
    succeeded(trace, request.command_id, result)
}

pub fn server_listener_enabled_set(
    context: ServerControlContext<'_>,
    network: &DesktopInterconnectNetworkState,
    request: CommandEnvelope<ServerListenerEnabledSetRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    let ServerControlContext {
        identity,
        mode,
        runtime,
        components,
        postgres,
        ..
    } = context;
    let trace = validate_request(&request, SERVER_CONTROL_LISTENER_ENABLED_SET_COMMAND)?;
    if request.payload.enabled {
        ensure_circle_service(mode)?;
    }
    let now = ipc::unix_time_ms()?;
    let server_root = postgres.primary_server_root();
    let workspace_id = if listener_control_requires_private_runtime(request.payload.enabled) {
        let material = DesktopServerRuntimeMaterial::load(&server_root, now)?;
        let _ = authenticated_owner(identity, postgres, &material.license.claims.workspace_id)?;
        material.license.claims.workspace_id
    } else {
        identity
            .with_authenticated_owner_initialization_material(|_, _| ())?
            .ok_or("server.owner_authentication_required")?;
        DesktopServerRuntimeMaterial::inspect_root_read_only(&server_root, now)?
            .public_material
            .ok_or("server.runtime_material_unavailable")?
            .license
            .claims
            .workspace_id
    };
    let mut listener_start_error = None;
    if request.payload.enabled {
        ServerListenerPreferenceStore::save(&server_root, &workspace_id, true)?;
        let start_result =
            current_server_content_catalog(identity, components, runtime).and_then(|catalog| {
                runtime.start_server_listener(identity, postgres, catalog, network)
            });
        if let Err(error) = start_result {
            runtime.record_server_listener_failure(error)?;
            listener_start_error = Some(error);
        }
    } else {
        ServerListenerPreferenceStore::save(&server_root, &workspace_id, false)?;
        runtime.stop_server_listener()?;
    }
    let result = if listener_control_returns_read_only_snapshot(
        request.payload.enabled,
        listener_start_error.is_some(),
    ) {
        read_only_server_snapshot_data(context)?
    } else {
        post_server_mutation_snapshot(context, &workspace_id)?
    };
    succeeded(trace, request.command_id, result)
}

pub fn server_listener_capacity_set(
    context: ServerControlContext<'_>,
    request: CommandEnvelope<ServerListenerCapacitySetRequest>,
) -> Result<CommandResponseEnvelope<ServerListenerStatus>, &'static str> {
    let trace = validate_request(&request, SERVER_CONTROL_LISTENER_CAPACITY_SET_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|_| "server.listener_capacity_invalid")?;
    ensure_circle_service(context.mode)?;
    let scope = context
        .identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let server_root = context.postgres.primary_server_root();
    let material = DesktopServerRuntimeMaterial::load(&server_root, ipc::unix_time_ms()?)?;
    let workspace_id = &material.license.claims.workspace_id;
    let (person_id, device_id) =
        authenticated_owner(context.identity, context.postgres, workspace_id)?;
    if person_id != scope.native.owner_person_id || device_id != scope.native.device_id {
        return Err("remote.request_context_changed");
    }
    let desired_enabled = ServerListenerPreferenceStore::load(&server_root, workspace_id)?;
    context.identity.check_interconnect_scope(&scope)?;
    ServerListenerPreferenceStore::save_capacity_and_apply(
        &server_root,
        workspace_id,
        request.payload.capacity,
        |capacity| {
            context
                .identity
                .with_current_interconnect_scope(&scope, |_| {
                    context.runtime.set_server_listener_capacity(capacity)
                })
        },
    )?;
    let result = current_server_listener_status(context.runtime, desired_enabled)?;
    context.identity.check_interconnect_scope(&scope)?;
    succeeded(trace, request.command_id, result)
}

pub fn server_pdi_exposure_set(
    app: &tauri::AppHandle,
    mode: &DesktopModeState,
    scope: &crate::auth::AuthenticatedInterconnectScope,
    request: CommandEnvelope<yichen_contracts::ServerPdiExposureSetRequest>,
) -> Result<CommandResponseEnvelope<yichen_contracts::ServerPdiExposureStatus>, &'static str> {
    let trace = validate_request(&request, SERVER_CONTROL_PDI_EXPOSURE_SET_COMMAND)?;
    request.payload.validate().map_err(|_| "server.pdi_exposure_invalid")?;
    if request.payload.exposed {
        ensure_circle_service(mode)?;
    }
    let result = crate::interconnect_runtime::pdi::set_local_server_pdi_exposure(
        app, scope, &request.payload.workspace_id, request.payload.exposed,
    )?;
    succeeded(trace, request.command_id, result)
}

const fn listener_control_requires_private_runtime(enabled: bool) -> bool {
    enabled
}

const fn listener_control_returns_read_only_snapshot(
    enabled: bool,
    listener_start_failed: bool,
) -> bool {
    !enabled || listener_start_failed
}

pub fn server_join_password_set(
    context: ServerControlContext<'_>,
    request: CommandEnvelope<ServerJoinPasswordSetRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    let ServerControlContext {
        identity,
        mode,
        postgres,
        ..
    } = context;
    let trace = validate_request(&request, SERVER_CONTROL_JOIN_PASSWORD_SET_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|_| "server.join_password_invalid")?;
    ensure_circle_service(mode)?;
    let now = ipc::unix_time_ms()?;
    let material = DesktopServerRuntimeMaterial::load(&postgres.primary_server_root(), now)?;
    let _ = authenticated_owner(identity, postgres, &material.license.claims.workspace_id)?;
    let secret = SecretBytes::from_bytes(request.payload.join_password.into_bytes())
        .map_err(|_| "server.join_password_invalid")?;
    let record =
        ServerEntrySecretRecord::create(material.license.claims.workspace_id.clone(), &secret, now)
            .map_err(|_| "server.join_password_invalid")?;
    PostgresRegistrationStore::new(postgres.connect_primary_server_database(identity)?)
        .upsert_entry_secret(&record)
        .map_err(|_| "server.join_password_update_failed")?;
    let result = post_server_mutation_snapshot(context, &material.license.claims.workspace_id)?;
    succeeded(trace, request.command_id, result)
}

pub fn server_join_password_disable(
    context: ServerControlContext<'_>,
    request: CommandEnvelope<ServerJoinPasswordDisableRequest>,
) -> Result<CommandResponseEnvelope<ServerControlSnapshot>, &'static str> {
    let ServerControlContext {
        identity,
        mode,
        postgres,
        ..
    } = context;
    let trace = validate_request(&request, SERVER_CONTROL_JOIN_PASSWORD_DISABLE_COMMAND)?;
    ensure_circle_service(mode)?;
    let now = ipc::unix_time_ms()?;
    let material = DesktopServerRuntimeMaterial::load(&postgres.primary_server_root(), now)?;
    let _ = authenticated_owner(identity, postgres, &material.license.claims.workspace_id)?;
    PostgresRegistrationStore::new(postgres.connect_primary_server_database(identity)?)
        .delete_entry_secret(&material.license.claims.workspace_id, now)
        .map_err(|_| "server.join_password_update_failed")?;
    let result = post_server_mutation_snapshot(context, &material.license.claims.workspace_id)?;
    succeeded(trace, request.command_id, result)
}

fn workspace_snapshot_data(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    runtime: &DesktopInterconnectState,
    workspaces: &DesktopWorkspaceState,
) -> Result<WorkspaceInterconnectSnapshot, &'static str> {
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let profile = &scope.profile;
    let local_display_name =
        crate::interconnect_preferences::PersonalWorkspaceNameStore::load(profile)?;
    if runtime.personal_snapshot()?.enabled {
        synchronize_personal_connection_store_for_profile(profile, runtime)?;
    }
    let known = WorkspaceConnectionStore::load(profile)?;
    let listener = runtime.personal_snapshot()?;
    let server_listener = runtime.server_snapshot()?;
    let mut directory = identity.with_current_interconnect_scope(&scope, |profile| {
        workspaces.set_local_display_name(profile.personal_workspace_id(), local_display_name)?;
        let existing = workspaces.list(profile.personal_workspace_id())?;
        for connection in &known {
            if !existing
                .entries
                .iter()
                .any(|entry| entry.workspace_id == connection.workspace_id)
            {
                let state = if connection.application_id.is_some() {
                    WorkspaceConnectionState::MembershipRequired
                } else {
                    WorkspaceConnectionState::Disconnected
                };
                workspaces.remember_disconnected_workspace(
                    profile.personal_workspace_id(),
                    disconnected_entry(connection, state),
                )?;
            }
        }
        workspaces.list(profile.personal_workspace_id())
    })?;
    let now = ipc::unix_time_ms()?.max(1);
    for entry in &mut directory.entries {
        if entry.kind == WorkspaceEntryKind::LocalPersonal {
            entry.cached_role = Some(WorkspaceCachedRole::CoreAdministrator);
            entry.cached_role_id = Some(SERVER_ROLE_CORE_ADMINISTRATOR_ID.to_owned());
            entry.cached_role_display_name = Some("核心管理员".to_owned());
            entry.cached_role_at_unix_ms = Some(now);
            entry.last_diagnostic = None;
        }
        if let Some(connection) = known
            .iter()
            .find(|connection| connection.workspace_id == entry.workspace_id)
        {
            entry.local_alias.clone_from(&connection.local_alias);
            entry
                .public_description
                .clone_from(&connection.public_description);
            entry.cached_role = connection.cached_role;
            entry.cached_role_id.clone_from(&connection.cached_role_id);
            entry
                .cached_role_display_name
                .clone_from(&connection.cached_role_display_name);
            entry.cached_role_at_unix_ms = connection.cached_role_at_unix_ms;
            entry
                .last_diagnostic
                .clone_from(&connection.last_diagnostic);
        }
    }
    let snapshot = WorkspaceInterconnectSnapshot {
        schema_version: DESKTOP_INTERCONNECT_SCHEMA_VERSION,
        workspaces: directory,
        personal_hosting: PersonalHostingStatus {
            supported: mode.personal_device_service_available()?,
            enabled: listener.enabled,
            beichen_enabled: crate::interconnect_preferences::PersonalBeichenPreferenceStore::load(
                &profile,
            )?,
            join_password_configured: false,
            listener_state: listener_state(listener.state),
            invitation_code: listener.invitation_code,
            listen_addresses: listener.listen_addresses,
            tls_fingerprint: listener.tls_fingerprint,
            error_code: listener.error_code,
        },
        hosting_mode: match (listener.enabled, server_listener.enabled) {
            (false, false) => InterconnectHostingMode::None,
            (true, false) => InterconnectHostingMode::PersonalDevice,
            (false, true) => InterconnectHostingMode::Server,
            (true, true) => InterconnectHostingMode::Both,
        },
    };
    identity.check_interconnect_scope(&scope)?;
    Ok(snapshot)
}

pub(crate) fn synchronize_personal_connection_store(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
) -> Result<(), &'static str> {
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    synchronize_personal_connection_store_for_profile(&scope.profile, runtime)?;
    identity.check_interconnect_scope(&scope)
}

fn synchronize_personal_connection_store_for_profile(
    profile: &yichen_identity::IdentityLocalProfile,
    runtime: &DesktopInterconnectState,
) -> Result<(), &'static str> {
    let now = ipc::unix_time_ms()?.max(1);
    let connections = runtime
        .trusted_personal_descriptors(profile)?
        .into_iter()
        .map(|descriptor| KnownWorkspaceConnection {
            workspace_id: descriptor.claims.workspace_id.clone(),
            display_name: descriptor.claims.display_name.clone(),
            kind: WorkspaceEntryKind::TrustedDevice,
            invitation_code: String::new(),
            server_id: None,
            device_id: Some(descriptor.claims.owner_device_id.clone()),
            application_id: None,
            member_card: None,
            personal_workspace_descriptor: Some(descriptor),
            personal_link_id: None,
            local_alias: None,
            cached_role: Some(WorkspaceCachedRole::CoreAdministrator),
            cached_role_id: Some(SERVER_ROLE_CORE_ADMINISTRATOR_ID.to_owned()),
            cached_role_display_name: Some("核心管理员".to_owned()),
            public_description: None,
            cached_role_at_unix_ms: Some(now),
            last_diagnostic: None,
        })
        .collect();
    WorkspaceConnectionStore::replace_trusted_devices(profile, connections)
}

fn server_forum_snapshot_data(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
) -> Result<ServerForumControlSnapshot, &'static str> {
    let now = ipc::unix_time_ms()?;
    let (workspace_id, actor_person_id, actor_device_id) = server_owner(identity, postgres, now)?;
    let actor = ServerForumAdminActor {
        workspace_id: workspace_id.clone(),
        actor_person_id,
        actor_device_id,
        updated_at_unix_ms: now,
    };
    let forum = PostgresForumStore::new(postgres.connect_primary_server_database(identity)?);
    let (service_enabled, content_enabled, roles, boards) = forum
        .owner_snapshot(&actor)
        .map_err(map_forum_control_error)?;
    let tags = forum.owner_tags(&actor).map_err(map_forum_control_error)?;
    let snapshot = ServerForumControlSnapshot {
        schema_version: SERVER_FORUM_SCHEMA_VERSION,
        workspace_id,
        enabled: service_enabled && content_enabled,
        service_enabled,
        content_enabled,
        roles,
        boards,
        tags,
        refreshed_at_unix_ms: now,
    };
    snapshot
        .validate()
        .map_err(|_| "server.forum_snapshot_invalid")?;
    Ok(snapshot)
}

pub(crate) fn server_owner(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    now_unix_ms: u64,
) -> Result<(String, String, String), &'static str> {
    let material =
        DesktopServerRuntimeMaterial::load(&postgres.primary_server_root(), now_unix_ms)?;
    let workspace_id = material.license.claims.workspace_id;
    let (person_id, device_id) = authenticated_owner(identity, postgres, &workspace_id)?;
    Ok((workspace_id, person_id, device_id))
}

const fn map_forum_control_error(error: yichen_server::ServerForumError) -> &'static str {
    match error.kind() {
        ServerForumErrorKind::InvalidInput => "server.forum_control_invalid",
        ServerForumErrorKind::NotFound => "server.forum_target_not_found",
        ServerForumErrorKind::AccessDenied => "server.owner_required",
        ServerForumErrorKind::StalePolicy => "server.policy_generation_changed",
        ServerForumErrorKind::ForumDisabled => "server.forum_disabled",
        ServerForumErrorKind::Unavailable | ServerForumErrorKind::DatabaseFailure => {
            "server.forum_unavailable"
        }
        ServerForumErrorKind::IdempotencyConflict
        | ServerForumErrorKind::IdempotencyCapacityReached
        | ServerForumErrorKind::CorruptRecord
        | ServerForumErrorKind::CryptoFailed => "server.forum_control_failed",
    }
}

fn read_only_server_snapshot_data(
    context: ServerControlContext<'_>,
) -> Result<ServerControlSnapshot, &'static str> {
    if !context.identity.is_authenticated()? {
        return Err("identity.authentication_required");
    }
    let now = ipc::unix_time_ms()?.max(1);
    let server_supported = context.mode.circle_service_available()?;
    let inspection = DesktopServerRuntimeMaterial::inspect_root_read_only(
        &context.postgres.primary_server_root(),
        now,
    )?;
    if inspection.condition == DesktopServerRootCondition::Missing {
        return Ok(partial_server_snapshot(
            context.network,
            server_supported,
            false,
            None,
            current_server_listener_status(context.runtime, false)?,
            now,
            None,
        ));
    }
    let root_reason = match inspection.condition {
        DesktopServerRootCondition::Incomplete => Some("server.runtime_material_incomplete"),
        DesktopServerRootCondition::Invalid => Some("server.runtime_material_invalid"),
        DesktopServerRootCondition::Missing | DesktopServerRootCondition::Ready => None,
    };
    let Some(public) = inspection.public_material.as_ref() else {
        return Ok(partial_server_snapshot(
            context.network,
            server_supported,
            true,
            None,
            current_server_listener_status(context.runtime, false)?,
            now,
            root_reason,
        ));
    };
    let listener_desired = ServerListenerPreferenceStore::load(
        &context.postgres.primary_server_root(),
        &public.license.claims.workspace_id,
    )?;
    let listener = configured_server_listener_status(
        context.runtime,
        &context.postgres.primary_server_root(),
        &public.license.claims.workspace_id,
        listener_desired,
    )?;
    if inspection.condition != DesktopServerRootCondition::Ready || !server_supported {
        return snapshot_or_cached_partial(context, public, listener, now, root_reason);
    }

    let database = context
        .postgres
        .try_connect_primary_server_database_if_running(context.identity);
    let failure = match database {
        Ok(Some(client)) => match server_snapshot_data_with_warnings_using_client(
            context,
            Some(client),
        ) {
            Ok(mut result) => {
                attach_cached_health(context, &mut result.snapshot)?;
                return Ok(result.snapshot);
            }
            Err(error) => error,
        },
        Ok(None) => "server.database_not_running",
        Err(error) => error,
    };
    snapshot_or_cached_partial(context, public, listener, now, Some(failure))
}

fn read_only_server_health_refresh_data(
    context: ServerControlContext<'_>,
) -> Result<ServerControlSnapshot, &'static str> {
    let baseline = read_only_server_snapshot_data(context)?;
    let Some(workspace_id) = baseline.workspace_id.clone() else {
        return Ok(baseline);
    };
    if !baseline.server_supported {
        return Ok(baseline);
    }
    let scope = server_health_cache_scope(context.identity, &workspace_id)?;
    let generation = context.health.invalidation_generation()?;
    let _lease = match context.health.refresh_lease() {
        Ok(lease) => lease,
        Err("server.health_check_in_progress") => {
            return Ok(ServerControlSnapshot {
                stale: true,
                stale_reason_code: Some("server.health_check_in_progress".to_owned()),
                ..baseline
            });
        }
        Err(error) => return Err(error),
    };
    context.health.select_scope(scope, generation)?;
    match collect_server_snapshot_health_read_only(context, &workspace_id) {
        Ok((mut result, observation)) => {
            result.snapshot.health = Some(context.health.record_observation(
                observation,
                ipc::unix_time_ms()?.max(1),
                generation,
            )?);
            result.snapshot.stale = false;
            result.snapshot.stale_reason_code = None;
            context
                .health
                .remember_success(&result.snapshot, generation)?;
            Ok(result.snapshot)
        }
        Err(error) => health_failure_snapshot(context, baseline, &workspace_id, generation, error),
    }
}

fn explicit_server_repair_data(
    context: ServerControlContext<'_>,
    network: &DesktopInterconnectNetworkState,
    firewall: &DesktopWindowsFirewallState,
) -> Result<ServerControlSnapshot, &'static str> {
    if !context.identity.is_authenticated()? {
        return Err("identity.authentication_required");
    }
    ensure_circle_service(context.mode)?;
    let now = ipc::unix_time_ms()?.max(1);
    // Read every cryptographically valid generation without touching swap
    // files, then select the first one that also matches the authenticated
    // owner and descriptor-selected database. A valid but foreign `.previous`
    // generation must not mask the valid current generation.
    let candidates = DesktopServerRuntimeMaterial::load_explicit_repair_candidates_read_only(
        &context.postgres.primary_server_root(),
        now,
    )?;
    let (material, client) = match select_first_bound_repair_candidate(candidates, |material| {
        context
            .postgres
            .connect_primary_server_database_for_explicit_repair(
                context.identity,
                &material.license,
            )
    }) {
        Ok(selected) => selected,
        Err((material, error)) => {
            let material = material.ok_or("server.runtime_material_unavailable")?;
            let candidate_license = material.license.clone();
            let workspace_id = candidate_license.claims.workspace_id.clone();
            let scope = server_health_cache_scope(context.identity, &workspace_id)?;
            let generation = context.health.invalidation_generation()?;
            let _lease = context.health.refresh_lease()?;
            context.health.select_scope(scope, generation)?;
            let public = DesktopServerPublicMaterial {
                license: candidate_license,
            };
            let listener_desired = ServerListenerPreferenceStore::load(
                &context.postgres.primary_server_root(),
                &workspace_id,
            )?;
            let baseline = snapshot_or_cached_partial(
                context,
                &public,
                current_server_listener_status(context.runtime, listener_desired)?,
                now,
                Some(error),
            )?;
            return health_failure_snapshot(context, baseline, &workspace_id, generation, error);
        }
    };
    let candidate_license = material.license.clone();
    let workspace_id = candidate_license.claims.workspace_id.clone();
    let scope = server_health_cache_scope(context.identity, &workspace_id)?;
    let generation = context.health.invalidation_generation()?;
    let _lease = context.health.refresh_lease()?;
    context.health.select_scope(scope, generation)?;
    let (client, authorization) = crate::server_runtime_binding::recover_activation(
        context.identity,
        client,
        &candidate_license,
        now,
    )?;
    drop(client);
    drop(material);
    recover_pending_network_update_for_explicit_repair(
        context.identity,
        network,
        context.runtime,
        firewall,
        context.components,
        context.postgres,
    )?;
    // Journal convergence may itself have reissued the selected generation.
    // Reload the exact signed bytes after that convergence instead of trying to
    // commit a stale pre-recovery candidate a second time.
    network.with_stable_listen_settings(|settings| {
        let server_port = settings.ports.circle_server_port;
        let repaired_candidate =
            DesktopServerRuntimeMaterial::load_explicit_repair_candidates_read_only(
                &context.postgres.primary_server_root(),
                now,
            )?
            .into_iter()
            .find(|candidate| authorization.verify_license(&candidate.license).is_ok())
            .ok_or("server.runtime_binding_invalid")?;
        DesktopServerRuntimeMaterial::repair_selected_candidate_for_port_authorized(
            &context.postgres.primary_server_root(),
            server_port,
            now,
            &authorization,
            &repaired_candidate,
            (!settings.scope.is_all_interfaces()).then(|| {
                vec![crate::network_addresses::loopback_https_candidate(server_port)]
            }),
        ).map(drop)
    })?;

    let listener_expected = ServerListenerPreferenceStore::load(
        &context.postgres.primary_server_root(),
        &workspace_id,
    )?;
    if listener_expected {
        // A PostgreSQL recovery invalidates every client held by the existing
        // listener data plane even when its socket still reports "listening".
        // Explicit repair therefore rebuilds the complete listener context.
        context.runtime.stop_server_listener()?;
        context.runtime.start_server_listener(
            context.identity,
            context.postgres,
            current_server_content_catalog(context.identity, context.components, context.runtime)?,
            network,
        )?;
    }

    let (mut result, observation) = collect_server_snapshot_health_read_only(context, &workspace_id)?;
    result.snapshot.health = Some(context.health.record_observation(
        observation,
        ipc::unix_time_ms()?.max(1),
        generation,
    )?);
    result.snapshot.stale = false;
    result.snapshot.stale_reason_code = None;
    context
        .health
        .remember_success(&result.snapshot, generation)?;
    Ok(result.snapshot)
}

fn collect_server_snapshot_health_read_only(
    context: ServerControlContext<'_>,
    workspace_id: &str,
) -> Result<(ServerSnapshotData, ServerHealthObservation), &'static str> {
    let ServerControlContext { identity, runtime, postgres, .. } = context;
    let listener = runtime.server_snapshot()?;
    let listener_expected =
        ServerListenerPreferenceStore::load(&postgres.primary_server_root(), workspace_id)?;
    let client = postgres
        .try_connect_primary_server_database_if_running(identity)?
        .ok_or("server.database_not_running")?;
    let self_check_store = PostgresServerSelfCheckStore::new(client);
    let report = self_check_store
        .run(workspace_id)
        .map_err(|_| "server.self_check_unavailable")?;
    let client = self_check_store
        .into_client()
        .map_err(|_| "server.self_check_unavailable")?;
    let result = server_snapshot_data_with_warnings_using_client(context, Some(client))?;
    let listener_healthy = listener.enabled
        && listener.state == 1
        && runtime.probe_server_data_plane(workspace_id).is_ok();
    let observation =
        ServerHealthObservation::from_database_report(&report, listener_expected, listener_healthy)
            .with_monitor_warnings(&result.monitor_warnings);
    Ok((result, observation))
}

fn health_failure_snapshot(
    context: ServerControlContext<'_>,
    mut baseline: ServerControlSnapshot,
    workspace_id: &str,
    generation: u64,
    error: &'static str,
) -> Result<ServerControlSnapshot, &'static str> {
    // A repair candidate or a snapshot taken before the failure may no longer
    // describe the effective listener policy.
    baseline.invitation_code = None;
    let observation =
        snapshot_failure_observation(error, context.runtime, context.postgres, workspace_id)?
            .ok_or(error)?;
    baseline.health = Some(context.health.record_observation(
        observation,
        ipc::unix_time_ms()?.max(1),
        generation,
    )?);
    baseline.stale = true;
    baseline.pdi_server_exposed = None;
    baseline.stale_reason_code = Some(error.to_owned());
    Ok(baseline)
}

fn snapshot_or_cached_partial(
    context: ServerControlContext<'_>,
    public: &DesktopServerPublicMaterial,
    listener: ServerListenerStatus,
    now: u64,
    reason: Option<&'static str>,
) -> Result<ServerControlSnapshot, &'static str> {
    let scope = server_health_cache_scope(context.identity, &public.license.claims.workspace_id)?;
    let generation = context.health.invalidation_generation()?;
    if let Some(reason) = reason
        && let Some(mut cached) = context.health.stale_snapshot(&scope, generation, reason)?
    {
        cached.server_supported = context.mode.circle_service_available()?;
        cached.listener = listener;
        cached.pdi_server_exposed = None;
        cached.invitation_code = None;
        return Ok(cached);
    }
    let mut snapshot = partial_server_snapshot(
        context.network,
        context.mode.circle_service_available()?,
        true,
        Some(public),
        listener,
        now,
        reason,
    );
    snapshot.health = context.health.cached_health(&scope, generation)?;
    Ok(snapshot)
}

fn attach_cached_health(
    context: ServerControlContext<'_>,
    snapshot: &mut ServerControlSnapshot,
) -> Result<(), &'static str> {
    let Some(workspace_id) = snapshot.workspace_id.as_deref() else {
        return Ok(());
    };
    let scope = server_health_cache_scope(context.identity, workspace_id)?;
    let generation = context.health.invalidation_generation()?;
    snapshot.health = context.health.cached_health(&scope, generation)?;
    Ok(())
}

fn partial_server_snapshot(
    network: &DesktopInterconnectNetworkState,
    server_supported: bool,
    initialized: bool,
    public: Option<&DesktopServerPublicMaterial>,
    listener: ServerListenerStatus,
    now: u64,
    stale_reason: Option<&'static str>,
) -> ServerControlSnapshot {
    let invitation_code = public
        .filter(|_| server_supported)
        .and_then(|public| publish_server_invitation(network, &public.license));
    ServerControlSnapshot {
        schema_version: DESKTOP_INTERCONNECT_SCHEMA_VERSION,
        server_supported,
        initialized,
        server_id: public.map(|material| material.license.claims.server_id.clone()),
        workspace_id: public.map(|material| material.license.claims.workspace_id.clone()),
        display_name: public.map(|material| material.license.claims.display_name.clone()),
        public_description: None,
        invitation_code,
        join_password_configured: false,
        registration_policy: None,
        policy_generation: 0,
        roles: Vec::new(),
        listener,
        pdi_server_exposed: None,
        pending_applications: Vec::new(),
        members: Vec::new(),
        content: Vec::new(),
        health: None,
        stale: stale_reason.is_some(),
        stale_reason_code: stale_reason.map(str::to_owned),
        refreshed_at_unix_ms: now,
    }
}

fn current_server_listener_status(
    runtime: &DesktopInterconnectState,
    desired_enabled: bool,
) -> Result<ServerListenerStatus, &'static str> {
    let listener = runtime.server_snapshot()?;
    let state = listener_state(listener.state);
    let recovery_state = server_listener_recovery_state(
        desired_enabled,
        listener.enabled,
        state,
        listener.restore_in_progress,
        listener.error_code.as_deref(),
    );
    Ok(ServerListenerStatus {
        desired_enabled,
        enabled: listener.enabled,
        state,
        recovery_state,
        connection_capacity: listener.admission.connection_capacity,
        active_connections: listener.admission.active_connections,
        rejected_connections: listener.admission.rejected_connections,
        worker_spawn_failures: listener.admission.worker_spawn_failures,
        listen_addresses: listener.listen_addresses,
        tls_fingerprint: listener.tls_fingerprint,
        error_code: listener.error_code,
    })
}

fn configured_server_listener_status(
    runtime: &DesktopInterconnectState,
    server_root: &std::path::Path,
    workspace_id: &str,
    desired_enabled: bool,
) -> Result<ServerListenerStatus, &'static str> {
    let mut status = current_server_listener_status(runtime, desired_enabled)?;
    if !status.enabled {
        status.connection_capacity =
            ServerListenerPreferenceStore::load_capacity(server_root, workspace_id)?;
    }
    Ok(status)
}

fn server_listener_recovery_state(
    desired_enabled: bool,
    enabled: bool,
    state: InterconnectListenerState,
    restore_in_progress: bool,
    error_code: Option<&str>,
) -> ServerListenerRecoveryState {
    if restore_in_progress {
        ServerListenerRecoveryState::Restoring
    } else if desired_enabled && enabled && state == InterconnectListenerState::Listening {
        ServerListenerRecoveryState::Succeeded
    } else if error_code.is_some() || state == InterconnectListenerState::Failed {
        ServerListenerRecoveryState::Failed
    } else if desired_enabled || enabled {
        ServerListenerRecoveryState::Pending
    } else {
        ServerListenerRecoveryState::NotRequested
    }
}

fn snapshot_failure_observation(
    error: &'static str,
    runtime: &DesktopInterconnectState,
    postgres: &DesktopPostgresState,
    workspace_id: &str,
) -> Result<Option<ServerHealthObservation>, &'static str> {
    let kind = server_snapshot_failure_kind(error);
    if kind == ServerSnapshotFailureKind::Passthrough {
        return Ok(None);
    }
    let listener = runtime.server_snapshot()?;
    let listener_expected =
        ServerListenerPreferenceStore::load(&postgres.primary_server_root(), workspace_id)?;
    let target_version =
        server_health_migration_target_version().map_err(|_| "server.health_state_unavailable")?;
    let listener_healthy = listener.enabled
        && listener.state == 1
        && runtime.probe_server_data_plane(workspace_id).is_ok();
    Ok(Some(match kind {
        ServerSnapshotFailureKind::RecoverableDatabase => {
            ServerHealthObservation::database_unavailable(
                target_version,
                listener_expected,
                listener_healthy,
                error,
            )
        }
        ServerSnapshotFailureKind::InvalidDatabase => ServerHealthObservation::database_invalid(
            target_version,
            None,
            listener_expected,
            listener_healthy,
            error,
        ),
        ServerSnapshotFailureKind::Passthrough => unreachable!(),
    }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ServerSnapshotFailureKind {
    RecoverableDatabase,
    InvalidDatabase,
    Passthrough,
}

fn server_snapshot_failure_kind(error: &str) -> ServerSnapshotFailureKind {
    if error == "server.migration_status_unavailable" {
        return ServerSnapshotFailureKind::RecoverableDatabase;
    }
    if error.starts_with("server.migration_")
        || matches!(
            error,
            "server.workspace_database_key_invalid"
                | "server.runtime_material_invalid"
                | "server.required_table_missing"
                | "server.workspace_record_missing"
                | "server.core_record_invalid"
        )
    {
        return ServerSnapshotFailureKind::InvalidDatabase;
    }
    if matches!(
        error,
        "server.self_check_unavailable"
            | "server.database_not_running"
            | "server.database_connection_failed"
            | "server.runtime_credential_unavailable"
            | "postgres.runtime_state_unavailable"
            | "postgres.runtime_start_failed"
            | "postgres.runtime_unavailable"
            | "server.monitor_unavailable"
            | "server.registration_policy_unavailable"
            | "server.registration_secret_unavailable"
            | "server.content_availability_unavailable"
            | "server.policy_unavailable"
            | "server.owner_unavailable"
    ) {
        ServerSnapshotFailureKind::RecoverableDatabase
    } else {
        ServerSnapshotFailureKind::Passthrough
    }
}

fn post_server_mutation_snapshot(
    context: ServerControlContext<'_>,
    workspace_id: &str,
) -> Result<ServerControlSnapshot, &'static str> {
    post_server_mutation_snapshot_with_diagnostic(context, workspace_id, None)
}

fn post_server_mutation_snapshot_with_diagnostic(
    context: ServerControlContext<'_>,
    workspace_id: &str,
    diagnostic_code: Option<&'static str>,
) -> Result<ServerControlSnapshot, &'static str> {
    let generation = context.health.invalidation_generation()?;
    let scope = server_health_cache_scope(context.identity, workspace_id)?;
    context.health.select_scope(scope.clone(), generation)?;
    match server_snapshot_data_with_warnings_using_client(context, None) {
        Ok(ServerSnapshotData { mut snapshot, .. }) => {
            let _ = context.health.accept_mutation_snapshot(
                &scope,
                generation,
                &mut snapshot,
                diagnostic_code,
            )?;
            Ok(snapshot)
        }
        Err(error) => context
            .health
            .stale_snapshot(&scope, generation, error)?
            .map(|mut snapshot| {
                snapshot.invitation_code = None;
                snapshot
            })
            .ok_or(error),
    }
}

fn server_health_cache_scope(
    identity: &DesktopIdentityState,
    workspace_id: &str,
) -> Result<ServerHealthCacheScope, &'static str> {
    let (owner_person_id, owner_device_id) = identity
        .with_authenticated_owner_initialization_material(|person, device| {
            (
                person.person_id().as_str().to_owned(),
                device.license().device_id().as_str().to_owned(),
            )
        })?
        .ok_or("identity.authentication_required")?;
    ServerHealthCacheScope::new(workspace_id.to_owned(), owner_person_id, owner_device_id)
}

struct ServerSnapshotData {
    snapshot: ServerControlSnapshot,
    monitor_warnings: Vec<ServerMonitorWarning>,
}

fn publish_server_invitation(
    network: &DesktopInterconnectNetworkState,
    license: &ServerLicense,
) -> Option<String> {
    network
        .with_stable_listen_settings(|settings| {
            if !crate::network_addresses::https_candidates_match_scope(
                &license.claims.candidate_addresses,
                settings.ports.circle_server_port,
                settings.scope,
            ) {
                return Err("server.invitation_scope_mismatch");
            }
            encode_invitation_code(&WorkspaceInvitation::Server {
                server_license: license.clone(),
            })
            .map_err(|_| "server.invitation_invalid")
        })
        .ok()
}

fn server_snapshot_data_with_warnings_using_client(
    context: ServerControlContext<'_>,
    reusable_client: Option<Client>,
) -> Result<ServerSnapshotData, &'static str> {
    let ServerControlContext { identity, mode, runtime, components, postgres, network, .. } = context;
    if !identity.is_authenticated()? {
        return Err("identity.authentication_required");
    }
    let now = ipc::unix_time_ms()?.max(1);
    let server_root = postgres.primary_server_root();
    let root = DesktopServerRuntimeMaterial::inspect_root_read_only(&server_root, now)?;
    let listener_desired = root
        .public_material
        .as_ref()
        .map(|material| {
            ServerListenerPreferenceStore::load(&server_root, &material.license.claims.workspace_id)
        })
        .transpose()?
        .unwrap_or(false);
    let listener_status = match root.public_material.as_ref() {
        Some(material) => configured_server_listener_status(
            runtime,
            &server_root,
            &material.license.claims.workspace_id,
            listener_desired,
        )?,
        None => current_server_listener_status(runtime, listener_desired)?,
    };
    let initialized = root.condition == DesktopServerRootCondition::Ready;
    let server_supported = mode.circle_service_available()?;
    if !initialized {
        return Ok(ServerSnapshotData {
            monitor_warnings: Vec::new(),
            snapshot: ServerControlSnapshot {
                schema_version: DESKTOP_INTERCONNECT_SCHEMA_VERSION,
                server_supported,
                initialized: false,
                server_id: None,
                workspace_id: None,
                display_name: None,
                public_description: None,
                invitation_code: None,
                join_password_configured: false,
                registration_policy: None,
                policy_generation: 0,
                roles: Vec::new(),
                listener: listener_status,
                pdi_server_exposed: None,
                pending_applications: Vec::new(),
                members: Vec::new(),
                content: Vec::new(),
                health: None,
                stale: false,
                stale_reason_code: None,
                refreshed_at_unix_ms: now,
            },
        });
    }
    let material = root
        .public_material
        .ok_or("server.runtime_material_invalid")?;
    if !server_supported {
        return Ok(ServerSnapshotData {
            monitor_warnings: Vec::new(),
            snapshot: ServerControlSnapshot {
                schema_version: DESKTOP_INTERCONNECT_SCHEMA_VERSION,
                server_supported,
                initialized: true,
                server_id: Some(material.license.claims.server_id),
                workspace_id: Some(material.license.claims.workspace_id),
                display_name: Some(material.license.claims.display_name),
                public_description: None,
                invitation_code: None,
                join_password_configured: false,
                registration_policy: None,
                policy_generation: 0,
                roles: Vec::new(),
                listener: listener_status,
                pdi_server_exposed: None,
                pending_applications: Vec::new(),
                members: Vec::new(),
                content: Vec::new(),
                health: None,
                stale: false,
                stale_reason_code: None,
                refreshed_at_unix_ms: now,
            },
        });
    }
    let mut client = match reusable_client {
        Some(client) => client,
        None => postgres.connect_primary_server_database(identity)?,
    };
    let public_description = client
        .query_one(
            "SELECT public_description FROM yichen_server.workspaces WHERE workspace_id = $1",
            &[&material.license.claims.workspace_id],
        )
        .map_err(|_| "server.profile_unavailable")?
        .get(0);
    let monitor_store = PostgresServerMonitorStore::new(client);
    let monitor = monitor_store
        .snapshot(&material.license.claims.workspace_id, 100)
        .map_err(|_| "server.monitor_unavailable")?;
    let client = monitor_store
        .into_client()
        .map_err(|_| "server.monitor_unavailable")?;
    crate::server_runtime_binding::verify_active_records(
        identity,
        &monitor.workspace,
        &monitor.owner,
        &material.license,
    )?;
    let registration_store = PostgresRegistrationStore::new(client);
    let registration_policy = registration_store
        .registration_policy(&material.license.claims.workspace_id)
        .map_err(|_| "server.registration_policy_unavailable")?;
    let join_password_configured =
        match registration_store.entry_secret(&material.license.claims.workspace_id) {
            Ok(_) => true,
            Err(error) if error.kind() == ServerRegistrationErrorKind::NotFound => false,
            Err(_) => return Err("server.registration_secret_unavailable"),
        };
    let client = registration_store
        .into_client()
        .map_err(|_| "server.registration_policy_unavailable")?;
    let catalog = current_server_content_catalog(identity, components, runtime)?;
    let workspace_page_store = PostgresServerWorkspacePageStore::with_catalog(client, catalog);
    let mut content = workspace_page_store
        .content_exports(&material.license.claims.workspace_id)
        .map_err(|_| "server.content_availability_unavailable")?
        .into_iter()
        .map(|content| ServerContentAvailability {
            content_id: content.content_id,
            display_name: content.display_name,
            kind: content.kind,
            module_kind: content.module_kind,
            source_availability: content.source_availability,
            enabled: content.enabled,
            allowed_role_ids: content.allowed_role_ids,
        })
        .collect::<Vec<_>>();
    let client = workspace_page_store
        .into_client()
        .map_err(|_| "server.content_availability_unavailable")?;
    content.sort_by(|left, right| left.content_id.cmp(&right.content_id));
    let profile_store = PostgresMembershipStore::new(client);
    let creator_scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
    let creator = crate::server_runtime_binding::capture_local_server_creator(
        identity, &creator_scope, &profile_store, &material.license.claims.workspace_id,
    )?;
    let mut profiles = profile_store
        .member_profiles(&material.license.claims.workspace_id)
        .map_err(|_| "server.member_profile_unavailable")?;
    let client = profile_store
        .into_client()
        .map_err(|_| "server.member_profile_unavailable")?;
    let monitor_warnings = monitor.warnings.clone();
    let members = monitor
        .members
        .into_iter()
        .map(|record| {
            let profile = profiles
                .remove(&record.member.member_id)
                .unwrap_or_default();
            ServerMemberSummary {
                business_account_id: Some(creator.as_ref().map_or_else(
                    || record.member.member_id.clone(), |creator| creator.project_member(&record.member.member_id))),
                member_id: record.member.member_id,
                display_name: record.member.display_name,
                admin_note: profile.admin_note,
                profile_answers: profile.answers,
                role: record.member.role,
                primary_role_id: record.member.primary_role_id,
                status: record.member.status,
                devices: record
                    .devices
                    .into_iter()
                    .map(|device| ServerMemberDeviceSummary {
                        device_id: device.device.device_id,
                        device_name: device.device.device_name,
                        status: match device.device.status {
                            ServerMemberDeviceStatus::Allowed => "allowed".to_owned(),
                            ServerMemberDeviceStatus::Revoked => "revoked".to_owned(),
                        },
                        last_interaction_at_unix_ms: device.last_successful_interaction_at_unix_ms,
                    })
                    .collect(),
                last_interaction_at_unix_ms: record.last_successful_interaction_at_unix_ms,
            }
        })
        .collect::<Vec<_>>();
    let policy = PostgresPolicyStore::new(client)
        .snapshot(&material.license.claims.workspace_id)
        .map_err(|_| "server.policy_unavailable")?;
    let pdi_server_exposed = runtime.app_handle().ok().and_then(|app| {
        crate::interconnect_runtime::pdi::get_local_server_pdi_exposure(
            &app, &creator_scope, &material.license.claims.workspace_id,
        ).ok().flatten()
    });
    Ok(ServerSnapshotData {
        monitor_warnings,
        snapshot: ServerControlSnapshot {
            schema_version: DESKTOP_INTERCONNECT_SCHEMA_VERSION,
            server_supported,
            initialized: true,
            server_id: Some(monitor.workspace.server_id),
            workspace_id: Some(monitor.workspace.workspace_id),
            display_name: Some(monitor.workspace.display_name),
            public_description,
            invitation_code: publish_server_invitation(network, &material.license),
            join_password_configured,
            registration_policy: Some(registration_policy),
            policy_generation: policy.policy_generation,
            roles: policy.roles,
            listener: listener_status,
            pdi_server_exposed,
            pending_applications: monitor
                .pending_applications
                .into_iter()
                .map(|application| ServerPendingApplicationSummary {
                    application_id: application.application_id,
                    display_name: application.display_name,
                    device_name: application.device_name,
                    answers: application
                        .answers
                        .into_iter()
                        .map(|answer| ServerPendingApplicationAnswerSummary {
                            field_id: answer.field_id,
                            title: answer.title,
                            value: answer.value,
                        })
                        .collect(),
                    status: application.status,
                    submitted_at_unix_ms: application.submitted_at_unix_ms,
                    expires_at_unix_ms: application.expires_at_unix_ms,
                })
                .collect(),
            members,
            content,
            health: None,
            stale: false,
            stale_reason_code: None,
            refreshed_at_unix_ms: now,
        },
    })
}

fn current_server_content_catalog(
    identity: &DesktopIdentityState,
    components: &DesktopComponentState,
    runtime: &DesktopInterconnectState,
) -> Result<yichen_server::ServerWorkspaceContentCatalog, &'static str> {
    let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
    if let Ok(app) = runtime.app_handle() {
        return crate::remote_component_ports::with_captured_ports(&app, &scope, |ports| {
            Ok(crate::workspace_page::server_content_catalog_with_standard_tools(
                components.catalog_snapshot()?.components, &components.remote_instance_service(), ports,
            ))
        });
    }
    Ok(crate::workspace_page::server_content_catalog(
        components.catalog_snapshot()?.components,
    ))
}

fn authenticated_owner(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    workspace_id: &str,
) -> Result<(String, String), &'static str> {
    let now = ipc::unix_time_ms()?.max(1);
    let material = DesktopServerRuntimeMaterial::load(&postgres.primary_server_root(), now)?;
    if material.license.claims.workspace_id != workspace_id {
        return Err("server.runtime_binding_invalid");
    }
    let client = crate::server_runtime_binding::verify_active_client(
        identity,
        postgres.connect_primary_server_database(identity)?,
        &material.license,
    )?;
    drop(client);
    identity
        .with_authenticated_owner_initialization_material(|person, device| {
            (
                person.person_id().as_str().to_owned(),
                device.license().device_id().as_str().to_owned(),
            )
        })?
        .ok_or("server.owner_authentication_required")
}

fn ensure_circle_service(mode: &DesktopModeState) -> Result<(), &'static str> {
    if mode.circle_service_available()? {
        Ok(())
    } else {
        Err("server.circle_service_unavailable")
    }
}

fn ensure_workspace_client(mode: &DesktopModeState) -> Result<(), &'static str> {
    if mode.workspace_client_available()? {
        Ok(())
    } else {
        Err("workspace.client_unavailable")
    }
}

fn disconnected_entry(
    connection: &KnownWorkspaceConnection,
    state: WorkspaceConnectionState,
) -> WorkspaceEntry {
    WorkspaceEntry {
        workspace_id: connection.workspace_id.clone(),
        display_name: connection.display_name.clone(),
        kind: connection.kind,
        connection_state: state,
        is_current: false,
        server_id: connection.server_id.clone(),
        device_id: connection.device_id.clone(),
        local_alias: connection.local_alias.clone(),
        cached_role: connection.cached_role,
        cached_role_id: connection.cached_role_id.clone(),
        cached_role_display_name: connection.cached_role_display_name.clone(),
        public_description: connection.public_description.clone(),
        cached_role_at_unix_ms: connection.cached_role_at_unix_ms,
        last_diagnostic: connection.last_diagnostic.clone(),
    }
}

fn connection_state_for_error(error: &str) -> WorkspaceConnectionState {
    match error {
        "server.membership_required" | "personal.device_approval_required" => {
            WorkspaceConnectionState::MembershipRequired
        }
        "remote.session_expired" => WorkspaceConnectionState::SessionExpired,
        "workspace.invitation_invalid" | "server.invitation_invalid" => {
            WorkspaceConnectionState::FingerprintChanged
        }
        "remote.connection_timed_out" | "remote.tls_handshake_timed_out" => {
            WorkspaceConnectionState::Connecting
        }
        "server.join_password_required"
        | "personal.join_password_required"
        | "server.join_password_rejected"
        | "personal.join_password_rejected" => WorkspaceConnectionState::Authenticating,
        _ => WorkspaceConnectionState::Unavailable,
    }
}

fn personal_link_join_should_preserve_staging(error: &str, durable_progress: bool) -> bool {
    durable_progress
        || !matches!(
            error,
            "workspace.invitation_invalid"
                | "workspace.join_target_mismatch"
                | "workspace.peer_join_request_invalid"
                | "personal.link_invitation_invalid"
                | "personal.link_invitation_binding_invalid"
                | "personal.link_invitation_secret_rejected"
                | "personal.link_invitation_unknown"
                | "personal.link_invitation_already_consumed"
                | "personal.link_invitation_revoked"
                | "personal.link_peer_license_invalid"
                | "personal.link_peer_descriptor_invalid"
                | "personal.link_peer_identity_invalid"
                | "personal.link_join_proof_invalid"
                | "personal.link_join_proof_rejected"
                | "remote.authentication_rejected"
                | "remote.tls_rejected"
                | "remote.tls_configuration_failed"
                | "remote.tls_handshake_failed"
                | "remote.protocol_mismatch"
        )
}

fn diagnostic_for_error(code: &'static str, now: u64) -> WorkspaceConnectionDiagnostic {
    let (kind, retryable) = match code {
        "workspace.invitation_invalid" | "server.invitation_invalid" => {
            (WorkspaceConnectionDiagnosticKind::InvalidInvitation, false)
        }
        "workspace.join_target_mismatch" => {
            (WorkspaceConnectionDiagnosticKind::TargetMismatch, false)
        }
        "remote.no_candidate_addresses" => (WorkspaceConnectionDiagnosticKind::NoAddress, false),
        "remote.name_resolution_failed" => (
            WorkspaceConnectionDiagnosticKind::NameResolutionFailed,
            true,
        ),
        "remote.port_closed_or_unreachable" => {
            (WorkspaceConnectionDiagnosticKind::PortClosed, true)
        }
        "remote.connection_timed_out" | "remote.tls_handshake_timed_out" => {
            (WorkspaceConnectionDiagnosticKind::NetworkTimeout, true)
        }
        "remote.connection_failed" => (WorkspaceConnectionDiagnosticKind::NetworkUnavailable, true),
        "remote.tls_rejected"
        | "remote.tls_configuration_failed"
        | "remote.tls_handshake_failed"
        | "remote.protocol_mismatch" => (WorkspaceConnectionDiagnosticKind::TlsRejected, false),
        "server.join_password_required" | "personal.join_password_required" => {
            (WorkspaceConnectionDiagnosticKind::PasswordRequired, true)
        }
        "server.join_password_rejected" | "personal.join_password_rejected" => {
            (WorkspaceConnectionDiagnosticKind::PasswordRejected, true)
        }
        "server.membership_required" => (WorkspaceConnectionDiagnosticKind::ApprovalRequired, true),
        "remote.member_card_invalid" | "remote.member_card_binding_invalid" => {
            (WorkspaceConnectionDiagnosticKind::MembershipInvalid, false)
        }
        "remote.authentication_rejected" | "remote.peer_identity_rejected" => (
            WorkspaceConnectionDiagnosticKind::AuthenticationRejected,
            false,
        ),
        _ => (WorkspaceConnectionDiagnosticKind::Unknown, true),
    };
    WorkspaceConnectionDiagnostic {
        kind,
        code: code.to_owned(),
        retryable,
        occurred_at_unix_ms: now.max(1),
    }
}

fn rollback_personal_password(
    profile: &yichen_identity::IdentityLocalProfile,
    previous: Option<&SecretBytes>,
) {
    match previous {
        Some(password) => {
            let _ = PersonalJoinPasswordStore::set(profile, password);
        }
        None => {
            let _ = PersonalJoinPasswordStore::disable(profile);
        }
    }
}

fn listener_state(value: u8) -> InterconnectListenerState {
    match value {
        1 => InterconnectListenerState::Listening,
        2 => InterconnectListenerState::Failed,
        3 => InterconnectListenerState::Stopping,
        _ => InterconnectListenerState::Stopped,
    }
}

fn validate_request<T>(
    request: &CommandEnvelope<T>,
    expected_command: &str,
) -> Result<yichen_contracts::TraceContext, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected_command {
        return Err("desktop.invalid_command_name");
    }
    request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

fn connection_validation_code(field: &str, fallback: &'static str) -> &'static str {
    match field {
        "target_locator" => "workspace.target_locator_invalid",
        "invitation_code" => "workspace.invitation_invalid",
        _ => fallback,
    }
}

fn account_request_validation_code(field: &str) -> &'static str {
    match field {
        "account_name" => "server.account.name_invalid",
        "password" => "server.account.password_invalid",
        _ => connection_validation_code(field, "server.account.request_invalid"),
    }
}

fn succeeded<T>(
    trace: yichen_contracts::TraceContext,
    command_id: String,
    data: T,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    CommandResponseEnvelope::succeeded(trace, command_id, data)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use yichen_contracts::{
        SERVER_MEMBER_CARD_DEFAULT_GROUP, SERVER_MEMBER_CARD_SCHEMA_VERSION, SERVER_ROLE_MEMBER_ID,
        ServerMemberCard, ServerMemberCardClaims, ServerMemberDeviceClaim,
    };

    #[test]
    fn legacy_member_management_requires_a1_only_for_its_exact_active_guard() {
        for fallback in [
            "server.member_role_update_failed",
            "server.member_status_update_failed",
            "server.member_device_revoke_failed",
        ] {
            assert_eq!(
                map_legacy_member_management_error(
                    ServerMembershipErrorKind::AuthorizationManagementRequired,
                    fallback,
                ),
                "server.authorization_management_required"
            );
            for kind in [
                ServerMembershipErrorKind::InvalidInput,
                ServerMembershipErrorKind::ReviewerNotOwner,
                ServerMembershipErrorKind::Expired,
                ServerMembershipErrorKind::SignatureInvalid,
                ServerMembershipErrorKind::StateConflict,
                ServerMembershipErrorKind::DeviceLimitReached,
                ServerMembershipErrorKind::NotFound,
                ServerMembershipErrorKind::CorruptRecord,
                ServerMembershipErrorKind::CryptoFailed,
                ServerMembershipErrorKind::DatabaseFailure,
                ServerMembershipErrorKind::Unavailable,
            ] {
                assert_eq!(map_legacy_member_management_error(kind, fallback), fallback);
            }
        }
    }

    #[test]
    fn join_rejects_a_manual_loopback_override_without_blurring_the_field() {
        let mut request = WorkspaceServerJoinPrepareRequest {
            invitation_code: "test-invitation".to_owned(),
            target_locator: Some("https://127.0.0.1:28451".to_owned()),
        };
        let error = request.validate().expect_err("manual loopback remains forbidden");
        let expected = "workspace.target_locator_invalid";
        for fallback in ["workspace.join_request_invalid", "workspace.reconnect_request_invalid"] {
            assert_eq!(connection_validation_code(error.field(), fallback), expected);
            assert_eq!(connection_validation_code("workspace_id", fallback), fallback);
        }
        assert_eq!(account_request_validation_code(error.field()), expected);
        request.target_locator = None;
        request.validate().expect("use the signed invitation for routing");
    }

    #[test]
    fn account_validation_reports_the_failed_field_not_a_generic_password_error() {
        assert_eq!(
            account_request_validation_code("account_name"),
            "server.account.name_invalid"
        );
        assert_eq!(
            account_request_validation_code("password"),
            "server.account.password_invalid"
        );
        assert_eq!(
            account_request_validation_code("invitation_code"),
            "workspace.invitation_invalid"
        );
        assert_eq!(
            account_request_validation_code("join.target"),
            "server.account.request_invalid"
        );
    }

    #[test]
    fn tls_diagnostics_do_not_claim_the_fingerprint_changed() {
        for code in [
            "remote.tls_rejected",
            "remote.tls_configuration_failed",
            "remote.tls_handshake_failed",
            "remote.protocol_mismatch",
        ] {
            assert_eq!(
                connection_state_for_error(code),
                WorkspaceConnectionState::Unavailable
            );
            let diagnostic = diagnostic_for_error(code, 1);
            assert_eq!(
                diagnostic.kind,
                WorkspaceConnectionDiagnosticKind::TlsRejected
            );
            assert_eq!(diagnostic.code, code);
            assert!(!personal_link_join_should_preserve_staging(code, false));
            assert!(personal_link_join_should_preserve_staging(code, true));
        }
        let timeout = "remote.tls_handshake_timed_out";
        assert_eq!(
            connection_state_for_error(timeout),
            WorkspaceConnectionState::Connecting
        );
        let diagnostic = diagnostic_for_error(timeout, 1);
        assert_eq!(
            diagnostic.kind,
            WorkspaceConnectionDiagnosticKind::NetworkTimeout
        );
        assert!(diagnostic.retryable);
        assert!(personal_link_join_should_preserve_staging(timeout, false));
    }

    #[test]
    fn personal_link_join_staging_survives_uncertain_progress_but_not_definitive_rejection() {
        assert!(personal_link_join_should_preserve_staging(
            "remote.response_receive_failed",
            false
        ));
        assert!(personal_link_join_should_preserve_staging(
            "personal.link_local_binding_not_ready",
            false
        ));
        assert!(!personal_link_join_should_preserve_staging(
            "personal.link_invitation_secret_rejected",
            false
        ));
        assert!(personal_link_join_should_preserve_staging(
            "personal.link_invitation_secret_rejected",
            true
        ));
    }

    fn server_connection() -> KnownWorkspaceConnection {
        KnownWorkspaceConnection {
            workspace_id: "2".repeat(32),
            display_name: "Server".to_owned(),
            kind: WorkspaceEntryKind::Server,
            invitation_code: "invite".to_owned(),
            server_id: Some("1".repeat(32)),
            device_id: None,
            application_id: None,
            member_card: Some(ServerMemberCard {
                claims: ServerMemberCardClaims {
                    account_authorization: None,
                    schema_version: SERVER_MEMBER_CARD_SCHEMA_VERSION,
                    server_id: "1".repeat(32),
                    workspace_id: "2".repeat(32),
                    member_id: "3".repeat(32),
                    person_id: "4".repeat(64),
                    role: ServerMemberRole::Member,
                    primary_role_id: SERVER_ROLE_MEMBER_ID.to_owned(),
                    status: ServerMemberStatus::Active,
                    group_ids: vec![SERVER_MEMBER_CARD_DEFAULT_GROUP.to_owned()],
                    allowed_devices: vec![ServerMemberDeviceClaim {
                        device_id: "5".repeat(32),
                        device_public_key: "6".repeat(64),
                    }],
                    policy_generation: 1,
                    issued_at_unix_ms: 1,
                    expires_at_unix_ms: 2,
                },
                signature: "7".repeat(128),
            }),
            personal_workspace_descriptor: None,
            personal_link_id: None,
            local_alias: None,
            cached_role: Some(WorkspaceCachedRole::Member),
            cached_role_id: Some(SERVER_ROLE_MEMBER_ID.to_owned()),
            cached_role_display_name: Some("普通用户".to_owned()),
            public_description: None,
            cached_role_at_unix_ms: Some(1),
            last_diagnostic: None,
        }
    }

    #[test]
    fn server_account_login_preserves_signing_identity_before_sending_password() {
        let previous = yichen_contracts::ServerLicenseClaims {
            schema_version: 2,
            server_id: "1".repeat(32),
            workspace_id: "2".repeat(32),
            display_name: "Server".to_owned(),
            server_public_key: "3".repeat(64),
            tls_server_name: format!("{}.yichen.local", "1".repeat(32)),
            tls_certificate_der_base64: "certificate".to_owned(),
            tls_certificate_sha256: "4".repeat(64),
            candidate_addresses: vec!["127.0.0.1:443".to_owned()],
            registration_path: "/v1/registration".to_owned(),
            created_at_unix_ms: 1,
            expires_at_unix_ms: None,
        };
        let mut next = previous.clone();
        next.tls_certificate_sha256 = "5".repeat(64);
        next.candidate_addresses = vec!["127.0.0.1:444".to_owned()];
        assert!(server_account_login_trust_matches(&previous, &next));
        next.server_public_key = "6".repeat(64);
        assert!(!server_account_login_trust_matches(&previous, &next));
        next = previous.clone();
        next.workspace_id = "7".repeat(32);
        assert!(!server_account_login_trust_matches(&previous, &next));
        next = previous.clone();
        next.server_id = "8".repeat(32);
        assert!(!server_account_login_trust_matches(&previous, &next));
    }

    #[test]
    fn server_record_is_removed_only_after_remote_leave_succeeds() {
        let removed = Cell::new(false);
        let error = leave_then_remove(
            &server_connection(),
            || Err("remote.connection_failed"),
            || {
                removed.set(true);
                Ok(true)
            },
        )
        .expect_err("remote failure must preserve local state");
        assert_eq!(error, "remote.connection_failed");
        assert!(!removed.get());

        let left = Cell::new(false);
        let removed = Cell::new(false);
        assert!(
            leave_then_remove(
                &server_connection(),
                || {
                    left.set(true);
                    Ok(())
                },
                || {
                    assert!(left.get());
                    removed.set(true);
                    Ok(true)
                },
            )
            .expect("successful leave")
        );
        assert!(removed.get());
    }

    #[test]
    fn inactive_account_can_be_forgotten_without_removing_the_shared_member() {
        let mut account = server_connection();
        account
            .member_card
            .as_mut()
            .unwrap()
            .claims
            .account_authorization = Some(yichen_contracts::ServerAccountAuthorization {
            grant_id: "8".repeat(32),
            credential_generation: 1,
        });
        for code in [
            "server.account_login_required",
            "server.account.credentials_rejected",
            "server.membership_required",
        ] {
            let removed = Cell::new(false);
            assert!(
                leave_then_remove(
                    &account,
                    || Err(code),
                    || {
                        removed.set(true);
                        Ok(true)
                    }
                )
                .unwrap()
            );
            assert!(removed.get());
        }
        for code in [
            "remote.connection_failed",
            "remote.request_context_changed",
            "identity.authentication_required",
        ] {
            let removed = Cell::new(false);
            assert_eq!(
                leave_then_remove(
                    &account,
                    || Err(code),
                    || {
                        removed.set(true);
                        Ok(true)
                    }
                )
                .unwrap_err(),
                code
            );
            assert!(!removed.get());
        }
    }

    #[test]
    fn stopped_database_is_a_partial_snapshot_condition_not_a_fatal_passthrough() {
        assert_eq!(
            server_snapshot_failure_kind("server.database_not_running"),
            ServerSnapshotFailureKind::RecoverableDatabase
        );
        assert_eq!(
            server_snapshot_failure_kind("server.migration_history_mismatch"),
            ServerSnapshotFailureKind::InvalidDatabase
        );
    }

    #[test]
    fn server_listener_recovery_state_keeps_desired_and_actual_separate() {
        assert_eq!(listener_state(3), InterconnectListenerState::Stopping);
        assert_eq!(
            server_listener_recovery_state(false, true, listener_state(3), false, None),
            ServerListenerRecoveryState::Pending,
        );
        assert_eq!(
            server_listener_recovery_state(
                true,
                false,
                InterconnectListenerState::Stopped,
                false,
                None,
            ),
            ServerListenerRecoveryState::Pending
        );
        assert_eq!(
            server_listener_recovery_state(
                true,
                false,
                InterconnectListenerState::Stopped,
                true,
                None,
            ),
            ServerListenerRecoveryState::Restoring
        );
        assert_eq!(
            server_listener_recovery_state(
                true,
                false,
                InterconnectListenerState::Failed,
                false,
                Some("server.listener_bind_failed"),
            ),
            ServerListenerRecoveryState::Failed
        );
        assert_eq!(
            server_listener_recovery_state(
                true,
                true,
                InterconnectListenerState::Listening,
                false,
                None,
            ),
            ServerListenerRecoveryState::Succeeded
        );
        assert_eq!(
            server_listener_recovery_state(
                false,
                true,
                InterconnectListenerState::Listening,
                false,
                None,
            ),
            ServerListenerRecoveryState::Pending
        );
        assert_eq!(
            server_listener_recovery_state(
                false,
                false,
                InterconnectListenerState::Stopped,
                false,
                None,
            ),
            ServerListenerRecoveryState::NotRequested
        );
    }

    #[test]
    fn listener_cancellation_avoids_the_failed_private_runtime() {
        assert!(listener_control_requires_private_runtime(true));
        assert!(!listener_control_requires_private_runtime(false));
        assert!(!listener_control_returns_read_only_snapshot(true, false));
        assert!(listener_control_returns_read_only_snapshot(true, true));
        assert!(listener_control_returns_read_only_snapshot(false, false));
    }
}
