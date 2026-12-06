use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tauri::State;
use yichen_contracts::TraceContext;
use yichen_xingshi_runtime::{
    AssignPersonGroupRequest, BEICHEN_NATIVE_STABLE_ENDPOINT, BindNativePrincipalRequest,
    CreateGovernanceProposalRequest, CreatePermissionGroupRequest, DeletePermissionGroupRequest,
    ExternalCoreAdminRecord, ExternalCoreAdminStatus, FORMAL_BUSINESS_SAVE_REAUTH_PURPOSE,
    GovernanceCredentialState, GovernanceProposalKind, GovernanceProposalRecord,
    GovernanceProposalState, HardPermission, NativePrincipalBindingReceipt, PermissionGroupRecord,
    PostgresGovernanceStore, RecordGovernanceApplyReceiptRequest, RuntimeIdentityResolution,
    RuntimeIdentityResolveRequest, UpdatePermissionGroupRequest, VerifiedFormalBusinessSaveReauth,
    XingshiFormalErrorKind, YICHEN_NATIVE_INGRESS_DOMAIN, new_permission_group_id,
};

use crate::auth::DesktopIdentityState;
use crate::beichen::{
    DesktopBeichenState, GovernanceContentFreezeRequest, GovernanceContentFreezeResult,
    GovernanceContentReadRequest,
};
use crate::ipc;
use crate::postgres::DesktopPostgresState;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceGroupCreateRequest {
    pub display_name: String,
    pub soft_prompt_description: String,
    pub hard_permissions: Vec<HardPermission>,
    pub expected_governance_revision: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceGroupUpdateRequest {
    pub group_id: String,
    pub display_name: String,
    pub soft_prompt_description: String,
    pub hard_permissions: Vec<HardPermission>,
    pub expected_group_revision: u64,
    pub expected_governance_revision: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceGroupDeleteRequest {
    pub group_id: String,
    pub expected_group_revision: u64,
    pub expected_governance_revision: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernancePersonGroupAssignRequest {
    pub target_person_id: String,
    pub target_group_id: String,
    pub expected_relationship_revision: u64,
    pub expected_governance_revision: u64,
}

/// The settings surface uses this one protected write route instead of its
/// older direct governance mutation commands.  The authenticated Desktop
/// identity supplies the actor and workspace; a browser cannot select either.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceSettingsSaveRequest {
    pub password: String,
    pub mutation: GovernanceSettingsMutation,
}

/// A bounded set of social-governance table changes.  Keep this distinct from
/// the legacy commands: other native callers may retain their existing
/// authorization contract while the settings iframe must reauthenticate each
/// write.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum GovernanceSettingsMutation {
    GroupCreate {
        display_name: String,
        soft_prompt_description: String,
        hard_permissions: Vec<HardPermission>,
        expected_governance_revision: u64,
    },
    GroupUpdate {
        group_id: String,
        display_name: String,
        soft_prompt_description: String,
        hard_permissions: Vec<HardPermission>,
        expected_group_revision: u64,
        expected_governance_revision: u64,
    },
    GroupDelete {
        group_id: String,
        expected_group_revision: u64,
        expected_governance_revision: u64,
    },
    PersonGroupAssign {
        target_person_id: String,
        target_group_id: String,
        expected_relationship_revision: u64,
        expected_governance_revision: u64,
    },
}

#[derive(Clone, Debug, Serialize)]
pub struct GovernanceSettingsSaveResponse {
    pub operation: String,
    pub candidate_sha256: String,
    pub reauth_receipt_id: String,
    pub authentication_source: yichen_xingshi_runtime::PrivilegedReauthAuthenticationSource,
    pub result: Value,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceProposalCreateRequest {
    pub kind: GovernanceProposalKind,
    pub reason: String,
    pub target_person_id: Option<String>,
    pub personality: Option<String>,
    pub work_mode_id: Option<u64>,
    pub work_mode_prompt: Option<String>,
    pub work_mode_title: Option<String>,
    pub basic_persona: Option<Value>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceProposalListRequest {
    pub limit: Option<u32>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GovernanceSettingsDataset {
    PermissionGroups,
    ExternalCoreAdmins,
    GovernanceProposals,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceSettingsPageRequest {
    pub dataset: GovernanceSettingsDataset,
    pub limit: u32,
    pub offset: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceProposalIdRequest {
    pub proposal_id: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceNativeDeviceBindRequest {
    pub native_principal_id: String,
    pub expected_relationship_revision: u64,
    pub expected_governance_revision: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct GovernanceRevisionResponse {
    pub governance_revision: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct GovernanceRelationshipRevisionResponse {
    pub relationship_revision: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct GovernanceProposalDetailResponse {
    pub proposal: GovernanceProposalRecord,
    pub candidate_content: Value,
    pub requested_change: Value,
    pub failure_code: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GovernanceGroupActor {
    person_id: String,
    workspace_id: String,
}

#[tauri::command]
pub fn governance_group_list(
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
) -> Result<Vec<PermissionGroupRecord>, String> {
    require_authenticated_identity(&identity)?;
    postgres
        .governance()
        .map_err(public_error)?
        .list_permission_groups()
        .map_err(store_error)
}

/// Database-backed settings pagination. The actor is always resolved from the
/// authenticated native identity; neither workspace nor principal is accepted
/// from the embedded settings surface.
#[tauri::command]
pub fn governance_settings_page(
    request: GovernanceSettingsPageRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
) -> Result<Value, String> {
    let store = postgres.governance().map_err(public_error)?;
    let _actor = authenticated_group_actor(&identity, &postgres, &store)?;
    let page = match request.dataset {
        GovernanceSettingsDataset::PermissionGroups => serde_json::to_value(
            store
                .permission_groups_page(request.limit, request.offset)
                .map_err(store_error)?,
        ),
        GovernanceSettingsDataset::ExternalCoreAdmins => serde_json::to_value(
            store
                .external_core_admins_page(request.limit, request.offset)
                .map_err(store_error)?,
        ),
        GovernanceSettingsDataset::GovernanceProposals => serde_json::to_value(
            store
                .governance_proposals_page(request.limit, request.offset)
                .map_err(store_error)?,
        ),
    }
    .map_err(|_| "beichen.governance.integrity_unavailable".to_owned())?;
    Ok(page)
}

#[tauri::command]
pub fn governance_group_create(
    request: GovernanceGroupCreateRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
) -> Result<PermissionGroupRecord, String> {
    let store = postgres.governance().map_err(public_error)?;
    let actor = authenticated_group_actor(&identity, &postgres, &store)?;
    store
        .create_permission_group(&CreatePermissionGroupRequest {
            actor_person_id: actor.person_id,
            group_id: new_permission_group_id().map_err(store_error)?,
            display_name: request.display_name,
            soft_prompt_description: request.soft_prompt_description,
            hard_permissions: permission_set(request.hard_permissions)?,
            expected_governance_revision: request.expected_governance_revision,
        })
        .map_err(store_error)
}

#[tauri::command]
pub fn governance_group_update(
    request: GovernanceGroupUpdateRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
) -> Result<PermissionGroupRecord, String> {
    let store = postgres.governance().map_err(public_error)?;
    let actor = authenticated_group_actor(&identity, &postgres, &store)?;
    store
        .update_permission_group(&UpdatePermissionGroupRequest {
            actor_person_id: actor.person_id,
            group_id: request.group_id,
            display_name: request.display_name,
            soft_prompt_description: request.soft_prompt_description,
            hard_permissions: permission_set(request.hard_permissions)?,
            expected_group_revision: request.expected_group_revision,
            expected_governance_revision: request.expected_governance_revision,
        })
        .map_err(store_error)
}

#[tauri::command]
pub fn governance_group_delete(
    request: GovernanceGroupDeleteRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
) -> Result<GovernanceRevisionResponse, String> {
    let store = postgres.governance().map_err(public_error)?;
    let actor = authenticated_group_actor(&identity, &postgres, &store)?;
    let governance_revision = store
        .delete_permission_group(&DeletePermissionGroupRequest {
            actor_person_id: actor.person_id,
            group_id: request.group_id,
            expected_group_revision: request.expected_group_revision,
            expected_governance_revision: request.expected_governance_revision,
        })
        .map_err(store_error)?;
    Ok(GovernanceRevisionResponse {
        governance_revision,
    })
}

#[tauri::command]
pub fn governance_person_group_assign(
    request: GovernancePersonGroupAssignRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
) -> Result<GovernanceRelationshipRevisionResponse, String> {
    let store = postgres.governance().map_err(public_error)?;
    let actor = authenticated_group_actor(&identity, &postgres, &store)?;
    let relationship_revision = store
        .assign_person_group(&AssignPersonGroupRequest {
            actor_person_id: actor.person_id,
            workspace_id: actor.workspace_id,
            target_person_id: request.target_person_id,
            target_group_id: request.target_group_id,
            expected_relationship_revision: request.expected_relationship_revision,
            expected_governance_revision: request.expected_governance_revision,
        })
        .map_err(store_error)?;
    Ok(GovernanceRelationshipRevisionResponse {
        relationship_revision,
    })
}

/// Password-protected settings write path for the social-governance tables.
///
/// This intentionally wraps, rather than changes, the legacy governance
/// commands.  The settings iframe submits a bounded mutation and one password;
/// this host derives the actor/workspace, binds every field and CAS revision to
/// a short-lived native receipt, then invokes the same authoritative store
/// operations which enforce hard permissions and compare-and-swap.
#[tauri::command]
pub fn governance_settings_save(
    mut request: GovernanceSettingsSaveRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
) -> Result<GovernanceSettingsSaveResponse, String> {
    let store = postgres.governance().map_err(public_error)?;
    let actor = authenticated_group_actor(&identity, &postgres, &store)?;
    let candidate_sha256 = governance_settings_save_candidate_sha256(&actor, &request.mutation)?;
    let now_unix_ms = ipc::unix_time_ms().map_err(public_error)?;
    let proposal_id = governance_settings_save_proposal_id(&candidate_sha256)?;
    let reauth = crate::governance_credentials::issue_formal_business_save_reauth(
        &identity,
        &postgres,
        &actor.person_id,
        std::mem::take(&mut request.password),
        proposal_id,
        candidate_sha256.clone(),
        now_unix_ms,
    )
    // A wrong password must fail before the store is touched.  Do not expose
    // credential details to the embedded settings page.
    .map_err(|_| "beichen.governance.settings_save_reauth_failed".to_owned())?;
    validate_governance_settings_save_reauth(&reauth, &actor, &candidate_sha256, now_unix_ms)?;
    crate::governance_credentials::validate_privileged_reauth_authority(&identity, &postgres,
        &reauth.actor_person_id, &reauth.authentication_source, reauth.credential_revision, reauth.issued_at_unix_ms,
        reauth.expires_at_unix_ms, false).map_err(|_| "beichen.governance.settings_save_reauth_failed".to_owned())?;
    let (operation, result) = apply_governance_settings_mutation(&store, &actor, request.mutation)?;
    Ok(GovernanceSettingsSaveResponse {
        operation,
        candidate_sha256,
        reauth_receipt_id: reauth.receipt_id,
        authentication_source: reauth.authentication_source,
        result,
    })
}

#[tauri::command]
pub fn governance_core_list(
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
) -> Result<Vec<ExternalCoreAdminRecord>, String> {
    require_authenticated_identity(&identity)?;
    postgres
        .governance()
        .map_err(public_error)?
        .list_external_core_admins()
        .map_err(store_error)
}

#[tauri::command]
pub fn governance_native_device_bind(
    request: GovernanceNativeDeviceBindRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
) -> Result<NativePrincipalBindingReceipt, String> {
    let store = postgres.governance().map_err(public_error)?;
    let actor = require_active_core(&identity, &postgres, &store)?;
    let root = store
        .installation_root_binding()
        .map_err(store_error)?
        .ok_or_else(|| "beichen.governance.unavailable".to_owned())?;
    store
        .bind_native_principal(&BindNativePrincipalRequest {
            actor_person_id: actor.person_id.clone(),
            workspace_id: root.workspace_id,
            target_person_id: actor.person_id,
            native_principal_id: request.native_principal_id,
            expected_relationship_revision: request.expected_relationship_revision,
            expected_governance_revision: request.expected_governance_revision,
        })
        .map_err(store_error)
}

#[tauri::command]
pub fn governance_proposal_create(
    request: GovernanceProposalCreateRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    beichen: State<'_, DesktopBeichenState>,
) -> Result<GovernanceProposalRecord, String> {
    let store = postgres.governance().map_err(public_error)?;
    let actor = require_active_core(&identity, &postgres, &store)?;
    let (frozen, target_person_id) = freeze_governance_proposal_input(&request, &beichen)?;
    store
        .create_governance_proposal(&CreateGovernanceProposalRequest {
            kind: request.kind,
            reason: request.reason,
            candidate_ref: frozen.candidate_ref,
            candidate_sha256: frozen.candidate_sha256,
            candidate_byte_length: frozen.candidate_byte_length,
            base_revision: frozen.base_revision,
            target_person_id,
            target_identity_person_id: None,
            desired_beichen_core_enabled: None,
            removal_destination_group_id: None,
            requested_by_person_id: Some(actor.person_id),
        })
        .map_err(store_error)
}

fn freeze_governance_proposal_input(
    request: &GovernanceProposalCreateRequest,
    beichen: &DesktopBeichenState,
) -> Result<(GovernanceContentFreezeResult, Option<String>), String> {
    match request.kind {
        GovernanceProposalKind::AddExternalCoreAdmin
        | GovernanceProposalKind::RemoveExternalCoreAdmin => {
            if request.personality.is_some()
                || request.basic_persona.is_some()
                || request.work_mode_id.is_some()
                || request.work_mode_prompt.is_some()
                || request.work_mode_title.is_some()
            {
                return Err("beichen.governance.candidate_input_invalid".to_owned());
            }
            let target = request
                .target_person_id
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| "beichen.governance.proposal_target_invalid".to_owned())?;
            let mut metadata = BTreeMap::new();
            metadata.insert("kind", proposal_kind_name(request.kind).to_owned());
            metadata.insert("reason", request.reason.trim().to_owned());
            metadata.insert("target_person_id", target.to_owned());
            let bytes = serde_json::to_vec(&metadata)
                .map_err(|_| "beichen.governance.candidate_input_invalid".to_owned())?;
            let digest = format!("{:x}", Sha256::digest(&bytes));
            Ok((
                GovernanceContentFreezeResult {
                    candidate_ref: format!("governance/metadata/{digest}.json"),
                    candidate_sha256: digest,
                    candidate_byte_length: bytes.len() as u64,
                    base_revision: "governance:current".to_owned(),
                },
                Some(target.to_owned()),
            ))
        }
        GovernanceProposalKind::PersonaUpdate | GovernanceProposalKind::WorkModeUpdate => {
            if request.target_person_id.is_some()
                || (request.kind == GovernanceProposalKind::PersonaUpdate
                    && ((request.personality.is_none() == request.basic_persona.is_none())
                        || request.work_mode_id.is_some()
                        || request.work_mode_prompt.is_some()
                        || request.work_mode_title.is_some()))
                || (request.kind == GovernanceProposalKind::WorkModeUpdate
                    && (request.personality.is_some()
                        || request.basic_persona.is_some()
                        || request.work_mode_id.is_none()
                        || request.work_mode_prompt.is_none()))
            {
                return Err("beichen.governance.candidate_input_invalid".to_owned());
            }
            let trace = TraceContext::root(ipc::random_hex(16)?, ipc::random_hex(8)?)
                .map_err(|_| "beichen.governance.trace_unavailable".to_owned())?;
            let frozen = beichen.governance_content_freeze(
                &trace,
                &GovernanceContentFreezeRequest {
                    kind: proposal_kind_name(request.kind).to_owned(),
                    personality: request.personality.clone(),
                    work_mode_id: request.work_mode_id,
                    work_mode_prompt: request.work_mode_prompt.clone(),
                    work_mode_title: request.work_mode_title.clone(),
                    basic_persona: request.basic_persona.clone(),
                },
                &AtomicBool::new(false),
            )?;
            Ok((frozen, None))
        }
        GovernanceProposalKind::CanvasReplace | GovernanceProposalKind::BeichenCoreSwitch => {
            Err("beichen.governance.proposal_kind_invalid".to_owned())
        }
    }
}

const fn proposal_kind_name(kind: GovernanceProposalKind) -> &'static str {
    match kind {
        GovernanceProposalKind::AddExternalCoreAdmin => "add_external_core_admin",
        GovernanceProposalKind::RemoveExternalCoreAdmin => "remove_external_core_admin",
        GovernanceProposalKind::PersonaUpdate => "persona_update",
        GovernanceProposalKind::WorkModeUpdate => "work_mode_update",
        GovernanceProposalKind::CanvasReplace => "canvas_replace",
        GovernanceProposalKind::BeichenCoreSwitch => "beichen_core_switch",
    }
}

#[tauri::command]
pub fn governance_proposal_list(
    request: GovernanceProposalListRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    beichen: State<'_, DesktopBeichenState>,
) -> Result<Vec<GovernanceProposalRecord>, String> {
    require_authenticated_identity(&identity)?;
    let store = postgres.governance().map_err(public_error)?;
    let _ = recover_content_apply(&store, &beichen);
    store
        .list_governance_proposals(request.limit.unwrap_or(50))
        .map_err(store_error)
}

#[tauri::command]
pub fn governance_proposal_get(
    request: GovernanceProposalIdRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    beichen: State<'_, DesktopBeichenState>,
) -> Result<GovernanceProposalDetailResponse, String> {
    require_authenticated_identity(&identity)?;
    let proposal = postgres
        .governance()
        .map_err(public_error)?
        .governance_proposal(&request.proposal_id)
        .map_err(store_error)?;
    let candidate_content = match proposal.kind {
        GovernanceProposalKind::PersonaUpdate | GovernanceProposalKind::WorkModeUpdate => {
            let trace = TraceContext::root(ipc::random_hex(16)?, ipc::random_hex(8)?)
                .map_err(|_| "beichen.governance.trace_unavailable".to_owned())?;
            beichen
                .governance_content_read(
                    &trace,
                    &GovernanceContentReadRequest {
                        candidate_ref: proposal.candidate_ref.clone(),
                        candidate_sha256: proposal.candidate_sha256.clone(),
                        candidate_byte_length: proposal.candidate_byte_length,
                    },
                    &AtomicBool::new(false),
                )
                .map_err(str::to_owned)?
        }
        GovernanceProposalKind::AddExternalCoreAdmin
        | GovernanceProposalKind::RemoveExternalCoreAdmin => serde_json::json!({
            "target_person_id": proposal.target_person_id.clone(),
            "reason": proposal.reason.clone(),
        }),
        GovernanceProposalKind::CanvasReplace | GovernanceProposalKind::BeichenCoreSwitch => {
            serde_json::json!({"legacy_proposal": true, "reason": proposal.reason.clone()})
        }
    };
    let requested_change = match proposal.kind {
        GovernanceProposalKind::PersonaUpdate => serde_json::json!({
            "personality": candidate_content.get("personality").cloned().unwrap_or(Value::Null),
        }),
        GovernanceProposalKind::WorkModeUpdate => {
            let work_mode_id = work_mode_id_from_candidate_ref(&proposal.candidate_ref)?;
            let mode = candidate_content
                .get("work_modes")
                .and_then(Value::as_array)
                .and_then(|modes| {
                    modes.iter().find(|mode| {
                        mode.get("mode_id").and_then(Value::as_u64) == Some(work_mode_id)
                    })
                })
                .ok_or_else(|| "beichen.governance.candidate_read_unavailable".to_owned())?;
            let prompt = mode
                .get("prompt")
                .cloned()
                .ok_or_else(|| "beichen.governance.candidate_read_unavailable".to_owned())?;
            serde_json::json!({
                "work_mode_id": work_mode_id,
                "work_mode_title": mode.get("title"),
                "work_mode_prompt": prompt,
            })
        }
        GovernanceProposalKind::AddExternalCoreAdmin
        | GovernanceProposalKind::RemoveExternalCoreAdmin => serde_json::json!({
            "target_person_id": proposal.target_person_id.clone(),
            "reason": proposal.reason.clone(),
        }),
        GovernanceProposalKind::CanvasReplace | GovernanceProposalKind::BeichenCoreSwitch => {
            serde_json::json!({"legacy_proposal": true})
        }
    };
    let failure_code = postgres
        .governance()
        .map_err(public_error)?
        .content_apply_receipt(&request.proposal_id)
        .map_err(store_error)?
        .and_then(|receipt| receipt.failure_code)
        .map(|code| safe_content_apply_failure(&code));
    Ok(GovernanceProposalDetailResponse {
        proposal,
        candidate_content,
        requested_change,
        failure_code,
    })
}

fn work_mode_id_from_candidate_ref(candidate_ref: &str) -> Result<u64, String> {
    let name = candidate_ref
        .rsplit('/')
        .next()
        .ok_or_else(|| "beichen.governance.candidate_read_unavailable".to_owned())?;
    let suffix = name
        .strip_prefix("work-mode-")
        .and_then(|value| value.split_once('-'))
        .ok_or_else(|| "beichen.governance.candidate_read_unavailable".to_owned())?;
    suffix
        .0
        .parse::<u64>()
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| "beichen.governance.candidate_read_unavailable".to_owned())
}

#[tauri::command]
pub fn governance_proposal_apply_governance_change(
    request: GovernanceProposalIdRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    beichen: State<'_, DesktopBeichenState>,
) -> Result<GovernanceProposalRecord, String> {
    let store = postgres.governance().map_err(public_error)?;
    require_active_core(&identity, &postgres, &store)?;
    apply_approved_proposal(&store, &beichen, &request.proposal_id)
}

pub(crate) fn apply_approved_proposal(
    store: &PostgresGovernanceStore,
    beichen: &DesktopBeichenState,
    proposal_id: &str,
) -> Result<GovernanceProposalRecord, String> {
    let proposal = store
        .governance_proposal(proposal_id)
        .map_err(store_error)?;
    if matches!(
        proposal.state,
        GovernanceProposalState::Applied | GovernanceProposalState::ApplyFailed
    ) {
        return Ok(proposal);
    }
    match proposal.kind {
        GovernanceProposalKind::AddExternalCoreAdmin
        | GovernanceProposalKind::RemoveExternalCoreAdmin
        | GovernanceProposalKind::BeichenCoreSwitch => store
            .apply_approved_governance_change(proposal_id)
            .map_err(store_error),
        GovernanceProposalKind::PersonaUpdate
        | GovernanceProposalKind::WorkModeUpdate
        | GovernanceProposalKind::CanvasReplace => {
            let command = store
                .prepare_content_apply(proposal_id)
                .map_err(store_error)?;
            let trace = TraceContext::root(ipc::random_hex(16)?, ipc::random_hex(8)?)
                .map_err(|_| "beichen.governance.trace_unavailable".to_owned())?;
            let result = beichen
                .governance_content_apply(&trace, &command, &AtomicBool::new(false))
                .map_err(str::to_owned)?;
            let failure_code = result.failure_code.clone();
            let applied = store
                .record_content_apply_receipt(&RecordGovernanceApplyReceiptRequest {
                    proposal_id: command.proposal_id,
                    candidate_sha256: command.candidate_sha256,
                    governance_revision: command.governance_revision,
                    applied: result.applied,
                    owner_receipt_sha256: result.owner_receipt_sha256,
                    failure_code: failure_code.as_deref().map(safe_content_apply_failure),
                })
                .map_err(store_error)?;
            if let Some(code) = failure_code {
                return Err(safe_content_apply_failure(&code));
            }
            Ok(applied)
        }
    }
}

pub(crate) fn safe_content_apply_failure(code: &str) -> String {
    match code {
        "beichen.governance.persona.base_revision_mismatch"
        | "beichen.governance.active_work_mode_delete_forbidden"
        | "beichen.governance.persona.active_work_modes_change_forbidden"
        | "beichen.governance.persona.capability_switch_change_forbidden"
        | "beichen.governance.candidate_integrity_mismatch"
        | "beichen.governance.content_apply_unavailable"
        | "beichen.governance.persona_fence_release_failed" => code.to_owned(),
        _ => "beichen.governance.content_apply_failed".to_owned(),
    }
}

pub(crate) fn recover_content_apply(
    store: &PostgresGovernanceStore,
    beichen: &DesktopBeichenState,
) -> Result<u32, String> {
    let proposals = store
        .list_recoverable_content_proposals(32)
        .map_err(store_error)?;
    let mut completed = 0_u32;
    for proposal in proposals {
        if apply_approved_proposal(store, beichen, &proposal.proposal_id).is_ok() {
            completed = completed.saturating_add(1);
        }
    }
    Ok(completed)
}

const GOVERNANCE_SETTINGS_SAVE_PROPOSAL_PREFIX: &str = "govsettings:";
// Must match the signed credential receipt lifetime.  The bound receipt is
// consumed in-process immediately; this check detects an incompatible or
// malformed projection rather than creating a second unlock window.
const GOVERNANCE_SETTINGS_SAVE_REAUTH_TTL_MS: u64 = 5 * 60 * 1_000;

/// Canonicalize every value which the store will persist before asking for a
/// password.  In particular, permissions are treated as a set, matching the
/// store's authorization check rather than binding an incidental UI ordering.
fn governance_settings_save_candidate_sha256(
    actor: &GovernanceGroupActor,
    mutation: &GovernanceSettingsMutation,
) -> Result<String, String> {
    let mutation = match mutation {
        GovernanceSettingsMutation::GroupCreate {
            display_name,
            soft_prompt_description,
            hard_permissions,
            expected_governance_revision,
        } => serde_json::json!({
            "operation": "group_create",
            "display_name": display_name.trim(),
            "soft_prompt_description": soft_prompt_description.trim(),
            "hard_permissions": canonical_permission_names(hard_permissions)?,
            "expected_governance_revision": expected_governance_revision,
        }),
        GovernanceSettingsMutation::GroupUpdate {
            group_id,
            display_name,
            soft_prompt_description,
            hard_permissions,
            expected_group_revision,
            expected_governance_revision,
        } => serde_json::json!({
            "operation": "group_update",
            "group_id": group_id,
            "display_name": display_name.trim(),
            "soft_prompt_description": soft_prompt_description.trim(),
            "hard_permissions": canonical_permission_names(hard_permissions)?,
            "expected_group_revision": expected_group_revision,
            "expected_governance_revision": expected_governance_revision,
        }),
        GovernanceSettingsMutation::GroupDelete {
            group_id,
            expected_group_revision,
            expected_governance_revision,
        } => serde_json::json!({
            "operation": "group_delete",
            "group_id": group_id,
            "expected_group_revision": expected_group_revision,
            "expected_governance_revision": expected_governance_revision,
        }),
        GovernanceSettingsMutation::PersonGroupAssign {
            target_person_id,
            target_group_id,
            expected_relationship_revision,
            expected_governance_revision,
        } => serde_json::json!({
            "operation": "person_group_assign",
            "target_person_id": target_person_id,
            "target_group_id": target_group_id,
            "expected_relationship_revision": expected_relationship_revision,
            "expected_governance_revision": expected_governance_revision,
        }),
    };
    let candidate = serde_json::json!({
        "schema_version": 1,
        "purpose": "beichen.governance.settings.save",
        "workspace_id": actor.workspace_id.as_str(),
        "actor_person_id": actor.person_id.as_str(),
        "mutation": mutation,
    });
    let encoded = serde_json::to_vec(&candidate)
        .map_err(|_| "beichen.governance.settings_save_invalid".to_owned())?;
    Ok(format!("{:x}", Sha256::digest(encoded)))
}

fn canonical_permission_names(values: &[HardPermission]) -> Result<Vec<&'static str>, String> {
    Ok(permission_set(values.to_vec())?
        .into_iter()
        .map(HardPermission::as_contract_str)
        .collect())
}

fn governance_settings_save_proposal_id(candidate_sha256: &str) -> Result<String, String> {
    let short_hash = candidate_sha256
        .get(..32)
        .ok_or_else(|| "beichen.governance.settings_save_invalid".to_owned())?;
    Ok(format!(
        "{GOVERNANCE_SETTINGS_SAVE_PROPOSAL_PREFIX}{short_hash}"
    ))
}

fn validate_governance_settings_save_reauth(
    reauth: &VerifiedFormalBusinessSaveReauth,
    actor: &GovernanceGroupActor,
    candidate_sha256: &str,
    now_unix_ms: u64,
) -> Result<(), String> {
    let expected_proposal_id = governance_settings_save_proposal_id(candidate_sha256)?;
    if reauth.actor_person_id.as_str() != actor.person_id.as_str()
        || reauth.candidate_sha256.as_str() != candidate_sha256
        || reauth.proposal_id != expected_proposal_id
        || reauth.purpose != FORMAL_BUSINESS_SAVE_REAUTH_PURPOSE
        || reauth.decision != "yes"
        || reauth.credential_revision == 0
        || reauth.issued_at_unix_ms == 0
        || reauth.issued_at_unix_ms > now_unix_ms
        || reauth.expires_at_unix_ms <= now_unix_ms
        || reauth.expires_at_unix_ms <= reauth.issued_at_unix_ms
        || reauth
            .expires_at_unix_ms
            .saturating_sub(reauth.issued_at_unix_ms)
            > GOVERNANCE_SETTINGS_SAVE_REAUTH_TTL_MS
    {
        return Err("beichen.governance.settings_save_reauth_invalid".to_owned());
    }
    Ok(())
}

fn apply_governance_settings_mutation(
    store: &PostgresGovernanceStore,
    actor: &GovernanceGroupActor,
    mutation: GovernanceSettingsMutation,
) -> Result<(String, Value), String> {
    match mutation {
        GovernanceSettingsMutation::GroupCreate {
            display_name,
            soft_prompt_description,
            hard_permissions,
            expected_governance_revision,
        } => {
            let group = store
                .create_permission_group(&CreatePermissionGroupRequest {
                    actor_person_id: actor.person_id.clone(),
                    group_id: new_permission_group_id().map_err(store_error)?,
                    display_name,
                    soft_prompt_description,
                    hard_permissions: permission_set(hard_permissions)?,
                    expected_governance_revision,
                })
                .map_err(store_error)?;
            Ok((
                "group_create".to_owned(),
                serde_json::to_value(group)
                    .map_err(|_| "beichen.governance.response_unavailable".to_owned())?,
            ))
        }
        GovernanceSettingsMutation::GroupUpdate {
            group_id,
            display_name,
            soft_prompt_description,
            hard_permissions,
            expected_group_revision,
            expected_governance_revision,
        } => {
            let group = store
                .update_permission_group(&UpdatePermissionGroupRequest {
                    actor_person_id: actor.person_id.clone(),
                    group_id,
                    display_name,
                    soft_prompt_description,
                    hard_permissions: permission_set(hard_permissions)?,
                    expected_group_revision,
                    expected_governance_revision,
                })
                .map_err(store_error)?;
            Ok((
                "group_update".to_owned(),
                serde_json::to_value(group)
                    .map_err(|_| "beichen.governance.response_unavailable".to_owned())?,
            ))
        }
        GovernanceSettingsMutation::GroupDelete {
            group_id,
            expected_group_revision,
            expected_governance_revision,
        } => {
            let governance_revision = store
                .delete_permission_group(&DeletePermissionGroupRequest {
                    actor_person_id: actor.person_id.clone(),
                    group_id: group_id.clone(),
                    expected_group_revision,
                    expected_governance_revision,
                })
                .map_err(store_error)?;
            if store
                .project_group(&group_id)
                .map_err(store_error)?
                .is_some()
            {
                return Err("beichen.governance.integrity_unavailable".to_owned());
            }
            Ok((
                "group_delete".to_owned(),
                serde_json::json!({
                    "group_id": group_id,
                    "deleted": true,
                    "governance_revision": governance_revision,
                }),
            ))
        }
        GovernanceSettingsMutation::PersonGroupAssign {
            target_person_id,
            target_group_id,
            expected_relationship_revision,
            expected_governance_revision,
        } => {
            let relationship_revision = store
                .assign_person_group(&AssignPersonGroupRequest {
                    actor_person_id: actor.person_id.clone(),
                    workspace_id: actor.workspace_id.clone(),
                    target_person_id: target_person_id.clone(),
                    target_group_id: target_group_id.clone(),
                    expected_relationship_revision,
                    expected_governance_revision,
                })
                .map_err(store_error)?;
            let readback = store
                .authorize_person_effect(
                    &actor.workspace_id,
                    &target_person_id,
                    HardPermission::SystemSettings,
                )
                .map_err(store_error)?;
            if readback.group_id != target_group_id {
                return Err("beichen.governance.integrity_unavailable".to_owned());
            }
            Ok((
                "person_group_assign".to_owned(),
                serde_json::json!({
                    "target_person_id": target_person_id,
                    "target_group_id": readback.group_id,
                    "relationship_revision": relationship_revision,
                    "governance_revision": readback.governance_revision,
                }),
            ))
        }
    }
}

fn permission_set(values: Vec<HardPermission>) -> Result<BTreeSet<HardPermission>, String> {
    let set = values.iter().copied().collect::<BTreeSet<_>>();
    if set.len() == values.len() {
        Ok(set)
    } else {
        Err("beichen.governance.invalid_request".to_owned())
    }
}

fn authenticated_actor(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    store: &PostgresGovernanceStore,
) -> Result<ExternalCoreAdminRecord, String> {
    let actor = authenticated_group_actor(identity, postgres, store)?;
    store
        .get_external_core_admin(&actor.person_id)
        .map_err(store_error)?
        .ok_or_else(|| "beichen.governance.forbidden".to_owned())
}

fn authenticated_group_actor(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    governance: &PostgresGovernanceStore,
) -> Result<GovernanceGroupActor, String> {
    let native_identity = identity
        .authenticated_native_identity_context()
        .map_err(public_error)?
        .ok_or_else(|| "authentication_required".to_owned())?;
    let root = governance
        .installation_root_binding()
        .map_err(store_error)?
        .ok_or_else(|| "beichen.governance.unavailable".to_owned())?;
    let resolution = postgres
        .xingshi_formal()
        .map_err(public_error)?
        .resolve_runtime_identity(&native_governance_identity_request(
            root.workspace_id.clone(),
            native_identity.native_principal_id,
        ))
        .map_err(store_error)?;
    resolved_group_actor(root.workspace_id, resolution)
}

fn native_governance_identity_request(
    workspace_id: String,
    identity_person_id: String,
) -> RuntimeIdentityResolveRequest {
    RuntimeIdentityResolveRequest {
        workspace_id,
        ingress_domain: YICHEN_NATIVE_INGRESS_DOMAIN.to_owned(),
        stable_endpoint: BEICHEN_NATIVE_STABLE_ENDPOINT.to_owned(),
        channel_account_id: identity_person_id,
    }
}

fn resolved_group_actor(
    workspace_id: String,
    resolution: Option<RuntimeIdentityResolution>,
) -> Result<GovernanceGroupActor, String> {
    let resolution = resolution.ok_or_else(|| "beichen.governance.forbidden".to_owned())?;
    Ok(GovernanceGroupActor {
        person_id: resolution.person_id,
        workspace_id,
    })
}

fn require_active_core(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    store: &PostgresGovernanceStore,
) -> Result<ExternalCoreAdminRecord, String> {
    let record = authenticated_actor(identity, postgres, store)?;
    if record.status == ExternalCoreAdminStatus::Active
        && record.credential_state == GovernanceCredentialState::Ready
    {
        Ok(record)
    } else {
        Err("beichen.governance.forbidden".to_owned())
    }
}

fn require_authenticated_identity(identity: &DesktopIdentityState) -> Result<String, String> {
    identity
        .authenticated_person_id()
        .map_err(public_error)?
        .ok_or_else(|| "authentication_required".to_owned())
}

fn store_error(error: yichen_xingshi_runtime::XingshiFormalError) -> String {
    store_error_kind(error.kind())
}

fn store_error_kind(kind: XingshiFormalErrorKind) -> String {
    match kind {
        XingshiFormalErrorKind::InvalidRequest => "beichen.governance.invalid_request",
        XingshiFormalErrorKind::NotFound => "beichen.governance.not_found",
        XingshiFormalErrorKind::Conflict => "beichen.governance.state_changed",
        XingshiFormalErrorKind::InvalidTransition => "beichen.governance.forbidden",
        XingshiFormalErrorKind::StorageIntegrity => "beichen.governance.integrity_unavailable",
        _ => "beichen.governance.unavailable",
    }
    .to_owned()
}

fn public_error(error: &'static str) -> String {
    error.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_apply_failures_disclose_only_fixed_safe_codes() {
        let code = "beichen.governance.persona.base_revision_mismatch";
        assert_eq!(safe_content_apply_failure(code), code);
        assert_eq!(
            safe_content_apply_failure("private filesystem path or credential"),
            "beichen.governance.content_apply_failed"
        );
    }

    #[test]
    fn permission_payload_is_a_set_of_known_fixed_values() {
        let permissions = HardPermission::ALL.to_vec();
        assert_eq!(
            permission_set(permissions).expect("fixed set").len(),
            HardPermission::ALL.len()
        );
        assert!(
            permission_set(vec![
                HardPermission::WorkspaceWrite,
                HardPermission::WorkspaceWrite,
            ])
            .is_err()
        );
    }

    #[test]
    fn proposal_request_rejects_unknown_fields() {
        let value = serde_json::json!({
            "kind": "persona_update",
            "reason": "test",
            "candidate_ref": "candidate.json",
            "candidate_sha256": "a".repeat(64),
            "candidate_byte_length": 12,
            "base_revision": "persona:1",
            "direct_apply": true,
        });
        assert!(serde_json::from_value::<GovernanceProposalCreateRequest>(value).is_err());
    }

    #[test]
    fn group_actor_uses_the_single_native_m2_identity_path() {
        let request =
            native_governance_identity_request("workspace-one".to_owned(), "a".repeat(64));
        assert_eq!(request.ingress_domain, "yichen_native");
        assert_eq!(request.stable_endpoint, "beichen-global");
        assert_eq!(request.channel_account_id, "a".repeat(64));

        let actor = resolved_group_actor(
            request.workspace_id.clone(),
            Some(RuntimeIdentityResolution {
                account_key: "account-key".to_owned(),
                record_id: "REL_0001".to_owned(),
                person_id: "PID_NON_CORE".to_owned(),
                permission_group_id: "PGR_CUSTOM".to_owned(),
                revision: 7,
                person_profile: None,
            }),
        )
        .expect("a resolved non-core actor reaches store authorization");
        assert_eq!(actor.person_id, "PID_NON_CORE");
        assert_eq!(actor.workspace_id, "workspace-one");
    }

    #[test]
    fn unresolved_or_conflicting_group_actor_fails_closed() {
        assert!(resolved_group_actor("workspace-one".to_owned(), None).is_err());
        assert_eq!(
            store_error_kind(XingshiFormalErrorKind::StorageIntegrity),
            "beichen.governance.integrity_unavailable"
        );
    }

    #[test]
    fn settings_save_candidate_binds_actor_workspace_values_and_cas() {
        let actor = GovernanceGroupActor {
            person_id: "PID_CORE_ADMIN".to_owned(),
            workspace_id: "workspace-one".to_owned(),
        };
        let mutation = GovernanceSettingsMutation::GroupUpdate {
            group_id: "PGR_0123456789ABCDEFGHJKMNPQRS".to_owned(),
            display_name: "研究组".to_owned(),
            soft_prompt_description: "只处理已核实的研究资料。".to_owned(),
            hard_permissions: vec![
                HardPermission::WorkspaceWrite,
                HardPermission::GroupMembershipAssign,
            ],
            expected_group_revision: 7,
            expected_governance_revision: 11,
        };
        let baseline =
            governance_settings_save_candidate_sha256(&actor, &mutation).expect("candidate");

        let GovernanceSettingsMutation::GroupUpdate {
            group_id,
            display_name,
            soft_prompt_description,
            expected_group_revision,
            expected_governance_revision,
            ..
        } = &mutation
        else {
            unreachable!("test mutation is a group update")
        };
        let reordered_permissions = GovernanceSettingsMutation::GroupUpdate {
            group_id: group_id.clone(),
            display_name: display_name.clone(),
            soft_prompt_description: soft_prompt_description.clone(),
            hard_permissions: vec![
                HardPermission::GroupMembershipAssign,
                HardPermission::WorkspaceWrite,
            ],
            expected_group_revision: *expected_group_revision,
            expected_governance_revision: *expected_governance_revision,
        };
        assert_eq!(
            baseline,
            governance_settings_save_candidate_sha256(&actor, &reordered_permissions)
                .expect("same permission set"),
        );

        let stale_cas = GovernanceSettingsMutation::GroupUpdate {
            group_id: group_id.clone(),
            display_name: display_name.clone(),
            soft_prompt_description: soft_prompt_description.clone(),
            hard_permissions: vec![
                HardPermission::WorkspaceWrite,
                HardPermission::GroupMembershipAssign,
            ],
            expected_group_revision: 8,
            expected_governance_revision: *expected_governance_revision,
        };
        assert_ne!(
            baseline,
            governance_settings_save_candidate_sha256(&actor, &stale_cas).expect("changed CAS"),
        );
        let another_actor = GovernanceGroupActor {
            person_id: "PID_ANOTHER_ADMIN".to_owned(),
            workspace_id: actor.workspace_id.clone(),
        };
        assert_ne!(
            baseline,
            governance_settings_save_candidate_sha256(&another_actor, &reordered_permissions)
                .expect("changed actor"),
        );
    }

    #[test]
    fn settings_save_reauth_rejects_a_tampered_candidate_before_store_apply() {
        let actor = GovernanceGroupActor {
            person_id: "PID_CORE_ADMIN".to_owned(),
            workspace_id: "workspace-one".to_owned(),
        };
        let candidate_sha256 = "a".repeat(64);
        let now_unix_ms = 2_000_000;
        let receipt = VerifiedFormalBusinessSaveReauth {
            receipt_id: "reauth_settings_01".to_owned(),
            actor_person_id: actor.person_id.clone(),
            proposal_id: governance_settings_save_proposal_id(&candidate_sha256)
                .expect("proposal id"),
            candidate_sha256: candidate_sha256.clone(),
            purpose: FORMAL_BUSINESS_SAVE_REAUTH_PURPOSE.to_owned(),
            decision: "yes".to_owned(),
            credential_revision: 1,
            issued_at_unix_ms: now_unix_ms,
            expires_at_unix_ms: now_unix_ms + GOVERNANCE_SETTINGS_SAVE_REAUTH_TTL_MS,
            authentication_source: Default::default(),
        };
        assert!(
            validate_governance_settings_save_reauth(
                &receipt,
                &actor,
                &candidate_sha256,
                now_unix_ms,
            )
            .is_ok()
        );

        let mut tampered = receipt;
        tampered.candidate_sha256 = "b".repeat(64);
        assert!(
            validate_governance_settings_save_reauth(
                &tampered,
                &actor,
                &candidate_sha256,
                now_unix_ms,
            )
            .is_err()
        );
    }
}
