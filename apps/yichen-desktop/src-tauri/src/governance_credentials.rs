use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager, State};
use yichen_identity::{
    ExternalCoreAdminCredentialState, GovernanceCredentialError, GovernanceCredentialErrorKind,
    GovernanceCredentialHost, GovernanceCredentialStatus, GovernanceVoteDecision, ReauthPurpose,
    ReauthReceiptRequest, SecretInput,
};
use yichen_platform_windows::WindowsProtectedSecretStore;
use yichen_xingshi_runtime::{
    BEICHEN_NATIVE_STABLE_ENDPOINT, BootstrapInstallationRootRequest,
    EnrollPendingExternalCoreRequest, ExternalCoreAdminRecord, ExternalCoreAdminStatus,
    ForceActivateExternalCoreRequest, GovernanceCredentialState, GovernanceProposalRecord,
    GovernanceReauthPurpose, GovernanceVoteDecision as StoredVoteDecision, PostgresGovernanceStore,
    RuntimeIdentityResolveRequest, STRANGER_GROUP_ID, UpsertExternalCoreAdminRequest,
    VerifiedExternalVoteReceipt, VerifiedFormalBusinessSaveReauth,
    VerifiedFormalMemoryMaintenanceReauth, XingshiFormalErrorKind, YICHEN_NATIVE_INGRESS_DOMAIN,
    PrivilegedReauthAuthenticationSource, HardPermission, InstallationRootBinding,
    new_person_id,
};

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState, NativeLoginReauthPurpose};
use crate::beichen::DesktopBeichenState;
use crate::governance_commands::apply_approved_proposal;
use crate::postgres::DesktopPostgresState;

#[path = "governance_credential_retirement.rs"]
mod retirement;

#[cfg(test)]
#[path = "governance_credentials_fixture_store.rs"]
pub(crate) mod fixture_store;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceCredentialPersonRequest {
    pub voter_person_id: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceCredentialPasswordRequest {
    pub voter_person_id: String,
    pub password: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceCredentialEnrollmentRequest {
    pub voter_person_id: String,
    pub proposal_id: String,
    pub password: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceCredentialReceiptRequest {
    pub voter_person_id: String,
    pub password: String,
    pub proposal_id: String,
    pub proposal_hash: String,
    pub decision: GovernanceVoteDecision,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceCredentialOverrideAdoptRequest {
    pub voter_person_id: String,
    pub password: String,
    pub proposal_id: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceRootBeichenSwitchRequest {
    pub voter_person_id: String,
    pub password: String,
    pub enabled: bool,
    pub reason: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceRootForceCoreRequest {
    pub voter_person_id: String,
    pub password: String,
    pub target_person_id: String,
    pub target_password: String,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct GovernanceRootOverrideResponse {
    pub governance_revision: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct GovernanceCredentialStatusResponse {
    pub voter_person_id: String,
    pub registered: bool,
    pub status: Option<GovernanceCredentialStatus>,
    pub credential_revision: Option<u64>,
    pub key_id: String,
}

/// Short-lived native receipt for one active-notebook candidate.  It never
/// carries the password; `xingshi_formal` verifies its candidate binding again
/// immediately before contacting the person-bound sidecar operation.
#[derive(Clone, Debug)]
pub(crate) struct VerifiedNotebookSaveReauth {
    pub(crate) receipt_id: String,
    pub(crate) actor_person_id: String,
    pub(crate) proposal_id: String,
    pub(crate) candidate_sha256: String,
    pub(crate) credential_revision: u64,
    pub(crate) issued_at_unix_ms: u64,
    pub(crate) expires_at_unix_ms: u64,
    pub(crate) authentication_source: PrivilegedReauthAuthenticationSource,
}

/// Short-lived receipt for exactly one authenticated Desktop work-mode switch.
/// The signed candidate binds the current person and requested mode before the
/// sidecar can mutate the active-mode selection.
#[derive(Clone, Debug)]
pub(crate) struct VerifiedWorkModeSwitchReauth {
    pub(crate) receipt_id: String,
    pub(crate) actor_person_id: String,
    pub(crate) governance_actor_person_id: String,
    pub(crate) proposal_id: String,
    pub(crate) candidate_sha256: String,
    pub(crate) credential_revision: u64,
    pub(crate) issued_at_unix_ms: u64,
    pub(crate) expires_at_unix_ms: u64,
    pub(crate) authentication_source: PrivilegedReauthAuthenticationSource,
}

#[tauri::command]
pub fn governance_credential_status(
    request: GovernanceCredentialPersonRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
) -> Result<GovernanceCredentialStatusResponse, String> {
    let store = postgres.governance().map_err(public_error)?;
    let record = require_bound_self(&identity, &postgres, &store, &request.voter_person_id)?;
    let host = load_host(&store, &identity)?;
    let state = host.state(&record.person_id).map_err(credential_error)?;
    Ok(GovernanceCredentialStatusResponse {
        voter_person_id: record.person_id,
        registered: state.is_some(),
        status: state.as_ref().map(ExternalCoreAdminCredentialState::status),
        credential_revision: state
            .as_ref()
            .map(ExternalCoreAdminCredentialState::credential_revision),
        key_id: host.key_id().to_owned(),
    })
}

#[tauri::command]
pub fn governance_credential_register(
    request: GovernanceCredentialEnrollmentRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
) -> Result<GovernanceCredentialStatusResponse, String> {
    let (identity_person_id, _) = authenticated_context(&identity)?;
    let password =
        SecretInput::from_utf8(request.password).map_err(|_| "invalid_request".to_owned())?;
    let store = postgres.governance().map_err(public_error)?;
    if store
        .get_external_core_admin_by_identity(&identity_person_id)
        .map_err(store_error)?
        .is_some()
    {
        return Err("governance_credential.already_registered".to_owned());
    }
    let host = load_host(&store, &identity)?;
    let state = host
        .register_persisted(&request.voter_person_id, &password, |_, next| {
            store
                .enroll_pending_external_core_for_proposal(&EnrollPendingExternalCoreRequest {
                    yichen_identity_id: identity_person_id,
                    proposal_id: request.proposal_id,
                    person_id: next.voter_person_id().to_owned(),
                    credential_record_id: next.credential_id().to_owned(),
                    credential_revision: next.credential_revision(),
                })
                .map(|_| ())
                .map_err(persistence_error)
        })
        .map_err(credential_error)?;
    status_response(&host, state)
}

#[tauri::command]
pub fn governance_credential_bootstrap_installation_root(
    request: GovernanceCredentialPasswordRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
) -> Result<GovernanceCredentialStatusResponse, String> {
    let native = identity
        .authenticated_native_identity_context()
        .map_err(public_error)?
        .ok_or_else(|| "authentication_required".to_owned())?;
    let (identity_person_id, workspace_id) = authenticated_context(&identity)?;
    let password =
        SecretInput::from_utf8(request.password).map_err(|_| "invalid_request".to_owned())?;
    let store = postgres.governance().map_err(public_error)?;
    if store
        .get_external_core_admin_by_identity(&identity_person_id)
        .map_err(store_error)?
        .is_some()
    {
        return Err("governance_credential.already_registered".to_owned());
    }
    let governance_revision = store
        .project_group(STRANGER_GROUP_ID)
        .map_err(store_error)?
        .ok_or_else(|| "governance_credential.unavailable".to_owned())?
        .governance_revision;
    let host = load_host(&store, &identity)?;
    let state = host
        .register_persisted(&request.voter_person_id, &password, |_, next| {
            store
                .bind_installation_root_and_bootstrap(&BootstrapInstallationRootRequest {
                    yichen_identity_id: identity_person_id,
                    workspace_id,
                    person_id: next.voter_person_id().to_owned(),
                    account_name: native.account_name.clone(),
                    display_name: native.display_name.clone(),
                    credential_record_id: next.credential_id().to_owned(),
                    credential_revision: next.credential_revision(),
                    expected_governance_revision: governance_revision,
                })
                .map(|_| ())
                .map_err(persistence_error)
        })
        .map_err(credential_error)?;
    status_response(&host, state)
}

pub(crate) fn ensure_native_installation_root(
    app: &AppHandle,
    expected_owner_person_id: &str,
) -> Result<(), &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    let native = identity
        .authenticated_native_identity_context()?
        .ok_or("identity.authentication_required")?;
    if native.owner_person_id != expected_owner_person_id {
        return Err("identity.native_principal_mismatch");
    }
    let (owner_person_id, workspace_id) = identity
        .authenticated_workspace_database_context()?
        .ok_or("identity.authentication_required")?;
    if owner_person_id != expected_owner_person_id {
        return Err("identity.native_principal_mismatch");
    }
    let postgres = app.state::<DesktopPostgresState>();
    let store = postgres.governance()?;
    if let Some(root) = store
        .installation_root_binding()
        .map_err(|_| "beichen.governance.storage_unavailable")?
    {
        if root.workspace_id != workspace_id {
            identity.discard_pending_governance_passphrase(&native.native_principal_id)?;
            return Err("beichen.governance.integrity_violation");
        }
        let resolution = postgres
            .xingshi_formal()?
            .resolve_runtime_identity(&RuntimeIdentityResolveRequest {
                workspace_id: workspace_id.clone(),
                ingress_domain: YICHEN_NATIVE_INGRESS_DOMAIN.to_owned(),
                stable_endpoint: BEICHEN_NATIVE_STABLE_ENDPOINT.to_owned(),
                channel_account_id: native.native_principal_id.clone(),
            })
            .map_err(|_| "beichen.governance.storage_unavailable")?;
        if resolution.is_none() && root.yichen_identity_id == native.native_principal_id {
            // The immutable installation device must always retain its exact M2
            // binding. Treat its absence as corruption, not as an ordinary new
            // device awaiting enrollment.
            return Err("beichen.governance.integrity_violation");
        }
        if let Some(resolution) = resolution {
            if resolution.person_id != root.person_id {
                identity.discard_pending_governance_passphrase(&native.native_principal_id)?;
                return Err("beichen.governance.integrity_violation");
            }
            let core = store
                .get_external_core_admin(&resolution.person_id)
                .map_err(|_| "beichen.governance.storage_unavailable")?
                .ok_or("beichen.governance.integrity_violation")?;
            if core.status != ExternalCoreAdminStatus::Active
                || core.credential_state != GovernanceCredentialState::Ready
            {
                return Err("beichen.governance.integrity_violation");
            }
            if root.yichen_identity_id == native.native_principal_id {
                store
                    .bind_installation_root_and_bootstrap(&BootstrapInstallationRootRequest {
                        yichen_identity_id: root.yichen_identity_id.clone(),
                        workspace_id: root.workspace_id.clone(),
                        person_id: root.person_id.clone(),
                        account_name: native.account_name.clone(),
                        display_name: native.display_name.clone(),
                        credential_record_id: core.credential_record_id,
                        credential_revision: core.credential_revision,
                        expected_governance_revision: root.governance_revision,
                    })
                    .map_err(|_| "beichen.governance.integrity_violation")?;
            }
        }
        // A different, not-yet-bound device deliberately remains unresolved.
        // Its login password must not become a root or voter credential.
        identity.discard_pending_governance_passphrase(&native.native_principal_id)?;
        return Ok(());
    }
    let governance_revision = store
        .project_group(STRANGER_GROUP_ID)
        .map_err(|_| "beichen.governance.storage_unavailable")?
        .ok_or("beichen.governance.integrity_violation")?
        .governance_revision;
    let person_id = new_person_id().map_err(|_| "beichen.governance.identity_unavailable")?;
    let host = load_host(&store, &identity).map_err(|_| "beichen.governance.credential_unavailable")?;
    let principal_id = native.native_principal_id.clone();
    let account_name = native.account_name.clone();
    let display_name = native.display_name.clone();
    let bootstrapped = identity.with_pending_governance_passphrase(&principal_id, |password| {
        host.register_persisted(&person_id, password, |_, next| {
            store
                .bind_installation_root_and_bootstrap(&BootstrapInstallationRootRequest {
                    yichen_identity_id: principal_id.clone(),
                    workspace_id: workspace_id.clone(),
                    person_id: next.voter_person_id().to_owned(),
                    account_name: account_name.clone(),
                    display_name: display_name.clone(),
                    credential_record_id: next.credential_id().to_owned(),
                    credential_revision: next.credential_revision(),
                    expected_governance_revision: governance_revision,
                })
                .map(|_| ())
                .map_err(persistence_error)
        })
        .map(|_| ())
        .map_err(|error| {
            eprintln!("YICHEN-GOVERNANCE-BOOTSTRAP-FAILED code={}", credential_error(error));
            "beichen.governance.bootstrap_failed"
        })
    })?;
    if bootstrapped.is_none() {
        return Err("beichen.governance.bootstrap_passphrase_unavailable");
    }
    let resolution = postgres
        .xingshi_formal()?
        .resolve_runtime_identity(&RuntimeIdentityResolveRequest {
            workspace_id,
            ingress_domain: YICHEN_NATIVE_INGRESS_DOMAIN.to_owned(),
            stable_endpoint: BEICHEN_NATIVE_STABLE_ENDPOINT.to_owned(),
            channel_account_id: principal_id,
        })
        .map_err(|_| "beichen.governance.storage_unavailable")?
        .ok_or("beichen.governance.integrity_violation")?;
    if resolution.person_id != person_id {
        return Err("beichen.governance.integrity_violation");
    }
    Ok(())
}

#[tauri::command]
pub fn governance_credential_rotate(
    request: GovernanceCredentialPasswordRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
) -> Result<GovernanceCredentialStatusResponse, String> {
    mutate_with_password(
        request,
        &identity,
        &postgres,
        |host, person_id, password, record, store| {
            host.rotate_persisted(person_id, password, |_, next| {
                persist_state(
                    store,
                    Some(record),
                    record.status,
                    next,
                    record.governance_revision,
                )
            })
        },
    )
}

#[tauri::command]
pub fn governance_credential_lock(
    request: GovernanceCredentialPersonRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
) -> Result<GovernanceCredentialStatusResponse, String> {
    mutate_status(
        request,
        &identity,
        &postgres,
        |host, person_id, record, store| {
            host.lock_persisted(person_id, |_, next| {
                persist_state(
                    store,
                    Some(record),
                    record.status,
                    next,
                    record.governance_revision,
                )
            })
        },
    )
}

#[tauri::command]
pub fn governance_credential_revoke(
    request: GovernanceCredentialPersonRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
) -> Result<GovernanceCredentialStatusResponse, String> {
    mutate_status(
        request,
        &identity,
        &postgres,
        |host, person_id, record, store| {
            host.revoke_persisted(person_id, |_, next| {
                persist_state(
                    store,
                    Some(record),
                    record.status,
                    next,
                    record.governance_revision,
                )
            })
        },
    )
}

#[tauri::command]
pub fn governance_credential_cast_vote(
    request: GovernanceCredentialReceiptRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    beichen: State<'_, DesktopBeichenState>,
) -> Result<GovernanceProposalRecord, String> {
    let password =
        SecretInput::from_utf8(request.password).map_err(|_| "invalid_request".to_owned())?;
    let store = postgres.governance().map_err(public_error)?;
    let record = require_bound_self(&identity, &postgres, &store, &request.voter_person_id)?;
    if !may_issue_core_reauth_receipt(&record) {
        return Err("governance_credential.forbidden".to_owned());
    }
    let host = load_host(&store, &identity)?;
    let issued_at_unix_ms = unix_time_ms()?;
    let receipt_request = ReauthReceiptRequest::new(
        record.person_id.clone(),
        request.proposal_id,
        request.proposal_hash,
        ReauthPurpose::Vote,
        request.decision,
        issued_at_unix_ms,
    )
    .map_err(credential_error)?;
    let receipt = host
        .verify_and_issue(&password, &receipt_request)
        .map_err(credential_error)?;
    receipt
        .verify(&host.public_signing_key(), issued_at_unix_ms)
        .map_err(credential_error)?;
    let proposal = store
        .cast_external_vote(&VerifiedExternalVoteReceipt {
            receipt_id: receipt.receipt_id().to_owned(),
            person_id: record.person_id,
            proposal_id: receipt.proposal_id().to_owned(),
            candidate_sha256: receipt.proposal_hash().to_owned(),
            purpose: stored_reauth_purpose(receipt.purpose())?,
            decision: match receipt.decision() {
                GovernanceVoteDecision::Yes => StoredVoteDecision::Yes,
                GovernanceVoteDecision::No => StoredVoteDecision::No,
            },
            credential_revision: receipt.credential_revision(),
            issued_at_unix_ms: receipt.issued_at_unix_ms(),
            expires_at_unix_ms: receipt.expires_at_unix_ms(),
        })
        .map_err(store_error)?;
    if proposal.state != yichen_xingshi_runtime::GovernanceProposalState::Approved {
        return Ok(proposal);
    }
    match apply_approved_proposal(&store, &beichen, &proposal.proposal_id) {
        Ok(applied) => Ok(applied),
        Err(_) => store
            .governance_proposal(&proposal.proposal_id)
            .map_err(store_error),
    }
}

#[tauri::command]
pub fn governance_credential_override_adopt(
    request: GovernanceCredentialOverrideAdoptRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
    beichen: State<'_, DesktopBeichenState>,
) -> Result<GovernanceProposalRecord, String> {
    let password =
        SecretInput::from_utf8(request.password).map_err(|_| "invalid_request".to_owned())?;
    let store = postgres.governance().map_err(public_error)?;
    let record = require_bound_self(&identity, &postgres, &store, &request.voter_person_id)?;
    if !may_issue_core_reauth_receipt(&record) {
        return Err("governance_credential.forbidden".to_owned());
    }
    let proposal = store
        .governance_proposal(&request.proposal_id)
        .map_err(store_error)?;
    if !credential_override_kind_allowed(proposal.kind)
        || proposal.state != yichen_xingshi_runtime::GovernanceProposalState::Pending
    {
        return Err("governance_credential.forbidden".to_owned());
    }
    let host = load_host(&store, &identity)?;
    let issued_at_unix_ms = unix_time_ms()?;
    let receipt_request = ReauthReceiptRequest::new(
        record.person_id.clone(),
        proposal.proposal_id.clone(),
        proposal.candidate_sha256.clone(),
        ReauthPurpose::OverrideContentAdopt,
        GovernanceVoteDecision::Yes,
        issued_at_unix_ms,
    )
    .map_err(credential_error)?;
    let receipt = host
        .verify_and_issue(&password, &receipt_request)
        .map_err(credential_error)?;
    receipt
        .verify(&host.public_signing_key(), issued_at_unix_ms)
        .map_err(credential_error)?;
    let outcome = store
        .adopt_content_proposal_with_override(&VerifiedExternalVoteReceipt {
            receipt_id: receipt.receipt_id().to_owned(),
            person_id: record.person_id,
            proposal_id: receipt.proposal_id().to_owned(),
            candidate_sha256: receipt.proposal_hash().to_owned(),
            purpose: stored_reauth_purpose(receipt.purpose())?,
            decision: StoredVoteDecision::Yes,
            credential_revision: receipt.credential_revision(),
            issued_at_unix_ms: receipt.issued_at_unix_ms(),
            expires_at_unix_ms: receipt.expires_at_unix_ms(),
        })
        .map_err(store_error)?;
    apply_approved_proposal(&store, &beichen, &outcome.proposal.proposal_id)
}

#[tauri::command]
pub fn governance_beichen_core_status(
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
) -> Result<serde_json::Value, String> {
    authenticated_context(&identity)?;
    let store = postgres.governance().map_err(public_error)?;
    let (enabled, governance_revision) = store.beichen_core_status().map_err(store_error)?;
    Ok(serde_json::json!({"enabled": enabled, "governance_revision": governance_revision}))
}

#[tauri::command]
pub fn governance_tool_approval_settings(
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
) -> Result<serde_json::Value, String> {
    authenticated_context(&identity)?;
    let store = postgres.governance().map_err(public_error)?;
    // Display-only identity hint. Every protected write still resolves the actor
    // and verifies its password against the exact candidate independently.
    let protected_actor_hint = match resolve_authenticated_core_admin(&identity, &postgres, &store) {
        Ok(record) => serde_json::json!({
            "schema_version": 1,
            "actor_person_id": record.person_id,
            "reauth_available": may_issue_core_reauth_receipt(&record),
        }),
        Err(_) => serde_json::json!({
            "schema_version": 1,
            "actor_person_id": null,
            "reauth_available": false,
        }),
    };
    Ok(serde_json::json!({
        "enabled": store.tool_auto_approve().map_err(store_error)?,
        "protected_actor_hint": protected_actor_hint,
    }))
}

#[tauri::command]
pub fn governance_root_set_tool_auto_approve(
    request: GovernanceRootBeichenSwitchRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
) -> Result<GovernanceRootOverrideResponse, String> {
    let password =
        SecretInput::from_utf8(request.password).map_err(|_| "invalid_request".to_owned())?;
    let store = postgres.governance().map_err(public_error)?;
    verify_installation_root_override(
        &identity,
        &postgres,
        &store,
        &request.voter_person_id,
        &password,
        &format!(
            "set-tool-auto-approve:{}:{}",
            request.enabled, request.reason
        ),
    )?;
    let governance_revision = store
        .set_tool_auto_approve_override(&request.voter_person_id, request.enabled, &request.reason)
        .map_err(store_error)?;
    Ok(GovernanceRootOverrideResponse {
        governance_revision,
    })
}

#[tauri::command]
pub fn governance_root_set_beichen_core_enabled(
    request: GovernanceRootBeichenSwitchRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
) -> Result<GovernanceRootOverrideResponse, String> {
    let password =
        SecretInput::from_utf8(request.password).map_err(|_| "invalid_request".to_owned())?;
    let store = postgres.governance().map_err(public_error)?;
    verify_installation_root_override(
        &identity,
        &postgres,
        &store,
        &request.voter_person_id,
        &password,
        &format!("set-beichen-core:{}:{}", request.enabled, request.reason),
    )?;
    let governance_revision = store
        .set_beichen_core_enabled_override(
            &request.voter_person_id,
            request.enabled,
            &request.reason,
        )
        .map_err(store_error)?;
    Ok(GovernanceRootOverrideResponse {
        governance_revision,
    })
}

#[tauri::command]
pub fn governance_root_force_add_core_admin(
    request: GovernanceRootForceCoreRequest,
    identity: State<'_, DesktopIdentityState>,
    postgres: State<'_, DesktopPostgresState>,
) -> Result<GovernanceCredentialStatusResponse, String> {
    let password =
        SecretInput::from_utf8(request.password).map_err(|_| "invalid_request".to_owned())?;
    let target_password = SecretInput::from_utf8(request.target_password)
        .map_err(|_| "invalid_request".to_owned())?;
    let store = postgres.governance().map_err(public_error)?;
    let host = verify_installation_root_override(
        &identity,
        &postgres,
        &store,
        &request.voter_person_id,
        &password,
        &format!(
            "force-add-core:{}:{}",
            request.target_person_id, request.reason
        ),
    )?;
    let approved_proposal = store
        .approved_add_core_proposal_for_target(&request.target_person_id)
        .map_err(store_error)?;
    let state = host
        .register_persisted(&request.target_person_id, &target_password, |_, next| {
            if let Some(proposal) = approved_proposal.as_ref() {
                let target_identity =
                    proposal
                        .target_identity_person_id
                        .as_deref()
                        .ok_or_else(|| {
                            GovernanceCredentialError::new(
                                GovernanceCredentialErrorKind::StateUnavailable,
                            )
                        })?;
                store
                    .enroll_pending_external_core_for_proposal(&EnrollPendingExternalCoreRequest {
                        yichen_identity_id: target_identity.to_owned(),
                        proposal_id: proposal.proposal_id.clone(),
                        person_id: request.target_person_id.clone(),
                        credential_record_id: next.credential_id().to_owned(),
                        credential_revision: next.credential_revision(),
                    })
                    .map_err(persistence_error)?;
                store
                    .apply_approved_governance_change(&proposal.proposal_id)
                    .map(|_| ())
                    .map_err(persistence_error)?;
                return Ok(());
            }
            store
                .force_activate_external_core_admin(&ForceActivateExternalCoreRequest {
                    actor_person_id: request.voter_person_id.clone(),
                    target_person_id: request.target_person_id.clone(),
                    credential_record_id: next.credential_id().to_owned(),
                    credential_revision: next.credential_revision(),
                    reason: request.reason.clone(),
                })
                .map(|_| ())
                .map_err(persistence_error)
        })
        .map_err(credential_error)?;
    status_response(&host, state)
}

fn verify_installation_root_override(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    store: &Arc<PostgresGovernanceStore>,
    voter_person_id: &str,
    password: &SecretInput,
    action_binding: &str,
) -> Result<GovernanceCredentialHost, String> {
    let record = require_bound_self(identity, postgres, store, voter_person_id)?;
    let root = store
        .installation_root_binding()
        .map_err(store_error)?
        .ok_or_else(|| "governance_credential.forbidden".to_owned())?;
    if root.person_id != record.person_id || !may_issue_core_reauth_receipt(&record) {
        return Err("governance_credential.forbidden".to_owned());
    }
    let host = load_host(store, identity)?;
    let issued_at_unix_ms = unix_time_ms()?;
    let action_hash = format!("{:x}", Sha256::digest(action_binding.as_bytes()));
    let receipt_request = ReauthReceiptRequest::new(
        record.person_id,
        format!("root-override-{issued_at_unix_ms}"),
        action_hash,
        ReauthPurpose::OverrideContentAdopt,
        GovernanceVoteDecision::Yes,
        issued_at_unix_ms,
    )
    .map_err(credential_error)?;
    let receipt = host
        .verify_and_issue(password, &receipt_request)
        .map_err(credential_error)?;
    receipt
        .verify(&host.public_signing_key(), issued_at_unix_ms)
        .map_err(credential_error)?;
    Ok(host)
}

fn stored_reauth_purpose(purpose: ReauthPurpose) -> Result<GovernanceReauthPurpose, String> {
    match purpose {
        ReauthPurpose::Vote => Ok(GovernanceReauthPurpose::Vote),
        ReauthPurpose::OverrideContentAdopt => Ok(GovernanceReauthPurpose::OverrideContentAdopt),
        ReauthPurpose::MemoryPrivilegedMaintain
        | ReauthPurpose::MigrationMemoryReplace
        | ReauthPurpose::BusinessPrivilegedSave
        | ReauthPurpose::NotebookPrivilegedSave
        | ReauthPurpose::WorkModePrivilegedSwitch => {
            Err("governance_credential.receipt_invalid".to_owned())
        }
    }
}

pub(crate) fn issue_migration_memory_replace_reauth(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    candidate: &yichen_xingshi_runtime::MigrationMemoryCandidate,
    current_scope_sha256: &str,
    password: String,
    now_ms: u64,
) -> Result<yichen_xingshi_runtime::VerifiedMigrationMemoryReplaceReauth, String> {
    let native_scope = identity.authenticated_interconnect_scope().map_err(public_error)?
        .ok_or_else(|| "authentication_required".to_owned())?;
    crate::xingshi_migration_workspace::check_candidate_workspace(candidate, &native_scope).map_err(str::to_owned)?;
    if candidate.captured_scope_sha256 != current_scope_sha256 {
        return Err("xingshi.migration.scope_changed".to_owned());
    }
    let password = SecretInput::from_utf8(password).map_err(|_| "invalid_request".to_owned())?;
    let store = postgres.governance().map_err(public_error)?;
    let record = require_bound_self(identity, postgres, &store, &candidate.actor_person_id)?;
    if !may_issue_core_reauth_receipt(&record) {
        return Err("governance_credential.forbidden".to_owned());
    }
    let host = load_host(&store, &identity)?;
    let receipt_request = ReauthReceiptRequest::new(record.person_id.clone(), candidate.proposal_id(),
        candidate.sha256().map_err(str::to_owned)?, ReauthPurpose::MigrationMemoryReplace,
        GovernanceVoteDecision::Yes, now_ms).map_err(credential_error)?;
    let receipt = host.verify_and_issue(&password, &receipt_request).map_err(credential_error)?;
    receipt.verify(&host.public_signing_key(), now_ms).map_err(credential_error)?;
    if receipt.purpose() != ReauthPurpose::MigrationMemoryReplace
        || receipt.decision() != GovernanceVoteDecision::Yes {
        return Err("governance_credential.receipt_invalid".to_owned());
    }
    let verified = yichen_xingshi_runtime::VerifiedMigrationMemoryReplaceReauth {
        receipt_id: receipt.receipt_id().to_owned(), actor_person_id: record.person_id,
        proposal_id: receipt.proposal_id().to_owned(), candidate_sha256: receipt.proposal_hash().to_owned(),
        purpose: yichen_xingshi_runtime::MIGRATION_MEMORY_REPLACE_REAUTH_PURPOSE.to_owned(),
        credential_revision: receipt.credential_revision(), issued_at_unix_ms: receipt.issued_at_unix_ms(),
        expires_at_unix_ms: receipt.expires_at_unix_ms(),
    };
    // Re-read live governance after password verification. Rotation/revocation
    // cannot leave a usable receipt for this pending candidate.
    let current = require_bound_self(identity, postgres, &store, &candidate.actor_person_id)?;
    if !may_issue_core_reauth_receipt(&current) { return Err("governance_credential.forbidden".to_owned()); }
    identity.check_interconnect_scope(&native_scope).map_err(public_error)?;
    verified.validate_for(candidate, current_scope_sha256, current.credential_revision, now_ms)
        .map_err(str::to_owned)?;
    Ok(verified)
}

pub(crate) fn validate_migration_memory_replace_reauth(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    candidate: &yichen_xingshi_runtime::MigrationMemoryCandidate,
    receipt: &yichen_xingshi_runtime::VerifiedMigrationMemoryReplaceReauth,
    current_scope_sha256: &str,
    now_ms: u64,
) -> Result<(), String> {
    let scope = identity.authenticated_interconnect_scope().map_err(public_error)?
        .ok_or_else(|| "authentication_required".to_owned())?;
    crate::xingshi_migration_workspace::check_candidate_workspace(candidate, &scope).map_err(str::to_owned)?;
    let store = postgres.governance().map_err(public_error)?;
    let current = require_bound_self(identity, postgres, &store, &candidate.actor_person_id)?;
    if !may_issue_core_reauth_receipt(&current) { return Err("governance_credential.forbidden".to_owned()); }
    receipt.validate_for(candidate, current_scope_sha256, current.credential_revision, now_ms)
        .map_err(str::to_owned)?;
    identity.check_interconnect_scope(&scope).map_err(public_error)
}

pub(crate) struct VerifiedRepairConfirmation {
    receipt: IssuedPrivilegedReauth,
    scope: AuthenticatedInterconnectScope,
    purpose: NativeLoginReauthPurpose,
}

struct IssuedPrivilegedReauth {
    receipt_id: String,
    actor_person_id: String,
    proposal_id: String,
    candidate_sha256: String,
    purpose: ReauthPurpose,
    credential_revision: u64,
    issued_at_unix_ms: u64,
    expires_at_unix_ms: u64,
    authentication_source: PrivilegedReauthAuthenticationSource,
}

impl IssuedPrivilegedReauth {
    fn receipt_id(&self) -> &str { &self.receipt_id }
    fn proposal_id(&self) -> &str { &self.proposal_id }
    fn proposal_hash(&self) -> &str { &self.candidate_sha256 }
    fn purpose(&self) -> ReauthPurpose { self.purpose }
    fn decision(&self) -> GovernanceVoteDecision { GovernanceVoteDecision::Yes }
    fn credential_revision(&self) -> u64 { self.credential_revision }
    fn issued_at_unix_ms(&self) -> u64 { self.issued_at_unix_ms }
    fn expires_at_unix_ms(&self) -> u64 { self.expires_at_unix_ms }
}

fn authentication_source(scope: &AuthenticatedInterconnectScope) -> PrivilegedReauthAuthenticationSource {
    PrivilegedReauthAuthenticationSource::NativeIdentityLoginV1 {
        formal_identity_person_id: scope.native.owner_person_id.clone(),
        native_principal_id: scope.native.native_principal_id.clone(),
        device_id: scope.native.device_id.clone(),
        identity_public_key: scope.identity_public_key.clone(),
        native_epoch: scope.epoch.clone(),
        database_workspace_id: scope.profile.workspace_database_key().to_owned(),
    }
}

fn is_exact_native_installation_root(
    scope: &AuthenticatedInterconnectScope,
    record: &ExternalCoreAdminRecord,
    root: &InstallationRootBinding,
) -> bool {
    root.yichen_identity_id == scope.native.native_principal_id
        && root.workspace_id == scope.profile.workspace_database_key()
        && root.person_id == record.person_id
        && record.identity_person_id == scope.native.native_principal_id
}

/// Recheck the live native binding and governance eligibility immediately
/// before an owner effect. Source metadata is not itself an authorization API.
pub(crate) fn validate_privileged_reauth_authority(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    actor_person_id: &str,
    source: &PrivilegedReauthAuthenticationSource,
    credential_revision: u64,
    issued_at: u64,
    expires_at: u64,
    maintenance: bool,
) -> Result<(), String> {
    let scope = identity.authenticated_interconnect_scope().map_err(public_error)?
        .ok_or_else(|| "authentication_required".to_owned())?;
    let now = unix_time_ms()?;
    if issued_at == 0 || issued_at > now || now >= expires_at || expires_at <= issued_at {
        return Err("governance_credential.receipt_expired".to_owned());
    }
    source.validate_for(scope.profile.workspace_database_key(), issued_at, expires_at, now)
        .map_err(|_| "governance_credential.receipt_invalid".to_owned())?;
    let store = postgres.governance().map_err(public_error)?;
    let record = require_bound_self(identity, postgres, &store, actor_person_id)?;
    if !may_issue_core_reauth_receipt(&record) || record.credential_revision != credential_revision {
        return Err("governance_credential.state_changed".to_owned());
    }
    if !matches!(source, PrivilegedReauthAuthenticationSource::GovernancePasswordV1 {}) {
        let root = store.installation_root_binding().map_err(store_error)?
            .ok_or_else(|| "governance_credential.forbidden".to_owned())?;
        if *source != authentication_source(&scope) || !is_exact_native_installation_root(&scope, &record, &root) {
            return Err("governance_credential.forbidden".to_owned());
        }
    }
    if maintenance && !store.authorize_beichen_effect(HardPermission::SystemMaintenance)
        .map_err(store_error)?.allowed {
        return Err("governance_credential.forbidden".to_owned());
    }
    identity.check_native_reauth_scope(&scope).map_err(public_error)
}

fn issue_privileged_receipt(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    store: &Arc<PostgresGovernanceStore>,
    record: &ExternalCoreAdminRecord,
    password: &SecretInput,
    purpose: ReauthPurpose,
    native_purpose: NativeLoginReauthPurpose,
    proposal_id: String,
    candidate_sha256: String,
    issued_at_unix_ms: u64,
) -> Result<IssuedPrivilegedReauth, String> {
    let scope = identity.authenticated_interconnect_scope().map_err(public_error)?
        .ok_or_else(|| "authentication_required".to_owned())?;
    let request = ReauthReceiptRequest::new(record.person_id.clone(), proposal_id.clone(),
        candidate_sha256.clone(), purpose, GovernanceVoteDecision::Yes, issued_at_unix_ms)
        .map_err(credential_error)?;
    let root = store.installation_root_binding().map_err(store_error)?
        .ok_or_else(|| "governance_credential.forbidden".to_owned())?;
    let receipt = if is_exact_native_installation_root(&scope, record, &root) {
        let proof = identity.reauthenticate_native_login(&scope, native_purpose, &proposal_id,
            &candidate_sha256, password, issued_at_unix_ms).map_err(|_| "governance_credential.authentication_failed".to_owned())?;
        proof.validate_for(identity, native_purpose, &proposal_id, &candidate_sha256, unix_time_ms()?)
            .map_err(|_| "governance_credential.state_changed".to_owned())?;
        IssuedPrivilegedReauth {
            receipt_id: proof.receipt_id().to_owned(), actor_person_id: record.person_id.clone(),
            proposal_id, candidate_sha256, purpose, credential_revision: record.credential_revision,
            issued_at_unix_ms: proof.issued_at_unix_ms(), expires_at_unix_ms: proof.expires_at_unix_ms(),
            authentication_source: authentication_source(proof.scope()),
        }
    } else {
        // Imported cores and independently enrolled devices keep their original
        // governance credential contract. Login never changes their verifier.
        let host = load_host(store, identity)?;
        let receipt = host.verify_and_issue(password, &request).map_err(credential_error)?;
        receipt.verify(&host.public_signing_key(), unix_time_ms()?).map_err(credential_error)?;
        IssuedPrivilegedReauth {
            receipt_id: receipt.receipt_id().to_owned(), actor_person_id: record.person_id.clone(),
            proposal_id: receipt.proposal_id().to_owned(), candidate_sha256: receipt.proposal_hash().to_owned(),
            purpose, credential_revision: receipt.credential_revision(),
            issued_at_unix_ms: receipt.issued_at_unix_ms(), expires_at_unix_ms: receipt.expires_at_unix_ms(),
            authentication_source: PrivilegedReauthAuthenticationSource::GovernancePasswordV1 {},
        }
    };
    validate_privileged_reauth_authority(identity, postgres, &record.person_id, &receipt.authentication_source,
        receipt.credential_revision, receipt.issued_at_unix_ms, receipt.expires_at_unix_ms,
        matches!(native_purpose, NativeLoginReauthPurpose::MemoryMaintenance | NativeLoginReauthPurpose::RepairMaintenance
            | NativeLoginReauthPurpose::RepairRestore | NativeLoginReauthPurpose::RepairMemoryRestore
            | NativeLoginReauthPurpose::RepairStructure))?;
    let current = require_bound_self(identity, postgres, store, &record.person_id)?;
    if current != *record { return Err("governance_credential.state_changed".to_owned()); }
    identity.check_native_reauth_scope(&scope).map_err(public_error)?;
    Ok(receipt)
}

fn repair_confirmation_purpose(kind: &str) -> Result<NativeLoginReauthPurpose, String> {
    match kind {
        "maintenance" => Ok(NativeLoginReauthPurpose::RepairMaintenance),
        "restore" => Ok(NativeLoginReauthPurpose::RepairRestore),
        "memory_restore" => Ok(NativeLoginReauthPurpose::RepairMemoryRestore),
        "structure" => Ok(NativeLoginReauthPurpose::RepairStructure),
        _ => Err("governance_credential.receipt_invalid".to_owned()),
    }
}

pub(crate) fn issue_repair_confirmation(
    identity: &DesktopIdentityState, postgres: &DesktopPostgresState,
    kind: &str, proposal_id: &str, candidate_sha256: &str, password: String,
) -> Result<VerifiedRepairConfirmation, String> {
    let password = SecretInput::from_utf8(password).map_err(|_| "governance_credential.authentication_failed".to_owned())?;
    let scope = identity.authenticated_interconnect_scope().map_err(public_error)?
        .ok_or_else(|| "authentication_required".to_owned())?;
    let store = postgres.governance().map_err(public_error)?;
    let actor = resolve_authenticated_core_admin(identity, postgres, &store)?.person_id;
    let record = require_bound_self(identity, postgres, &store, &actor)?;
    if !may_issue_core_reauth_receipt(&record) { return Err("governance_credential.forbidden".to_owned()); }
    let purpose = repair_confirmation_purpose(kind)?;
    let receipt = issue_privileged_receipt(identity, postgres, &store, &record, &password,
        ReauthPurpose::MemoryPrivilegedMaintain, purpose, proposal_id.to_owned(), candidate_sha256.to_owned(), unix_time_ms()?)?;
    identity.check_native_reauth_scope(&scope).map_err(public_error)?;
    Ok(VerifiedRepairConfirmation { receipt, scope, purpose })
}

impl VerifiedRepairConfirmation {
    pub(crate) fn validate_for(&self, identity: &DesktopIdentityState, postgres: &DesktopPostgresState,
        kind: &str, proposal_id: &str, candidate_sha256: &str) -> Result<(), String> {
        if self.purpose != repair_confirmation_purpose(kind)? || self.receipt.proposal_id != proposal_id
            || self.receipt.candidate_sha256 != candidate_sha256 {
            return Err("governance_credential.receipt_invalid".to_owned());
        }
        identity.check_native_reauth_scope(&self.scope).map_err(public_error)?;
        validate_privileged_reauth_authority(identity, postgres, &self.receipt.actor_person_id, &self.receipt.authentication_source,
            self.receipt.credential_revision, self.receipt.issued_at_unix_ms, self.receipt.expires_at_unix_ms, true)?;
        let actor = authenticated_core_admin_person_id(identity, postgres)?;
        if actor != self.receipt.actor_person_id { return Err("governance_credential.state_changed".to_owned()); }
        Ok(())
    }
    pub(crate) fn memory_maintenance_receipt(&self, actor: &str) -> Result<VerifiedFormalMemoryMaintenanceReauth, String> {
        self.owner_memory_receipt(NativeLoginReauthPurpose::RepairMaintenance, actor, "memmaint")
    }
    pub(crate) fn memory_repair_receipt(&self, actor: &str) -> Result<VerifiedFormalMemoryMaintenanceReauth, String> {
        self.owner_memory_receipt(NativeLoginReauthPurpose::RepairMemoryRestore, actor, "memrepair")
    }
    fn owner_memory_receipt(&self, expected_purpose: NativeLoginReauthPurpose, actor: &str,
        proposal_prefix: &str) -> Result<VerifiedFormalMemoryMaintenanceReauth, String> {
        if self.purpose != expected_purpose || actor != self.receipt.actor_person_id {
            return Err("governance_credential.forbidden".to_owned());
        }
        Ok(VerifiedFormalMemoryMaintenanceReauth {
            receipt_id: self.receipt.receipt_id.clone(), actor_person_id: actor.to_owned(),
            proposal_id: format!("{proposal_prefix}:{}", &self.receipt.candidate_sha256[..32]),
            candidate_sha256: self.receipt.candidate_sha256.clone(),
            purpose: yichen_xingshi_runtime::FORMAL_MEMORY_MAINTENANCE_REAUTH_PURPOSE.to_owned(),
            decision: "yes".to_owned(), credential_revision: self.receipt.credential_revision,
            issued_at_unix_ms: self.receipt.issued_at_unix_ms, expires_at_unix_ms: self.receipt.expires_at_unix_ms,
            authentication_source: self.receipt.authentication_source.clone(),
        })
    }
    pub(crate) fn metadata(&self) -> serde_json::Value {
        serde_json::json!({"reauth_receipt_id":self.receipt.receipt_id,
            "authentication_source":self.receipt.authentication_source})
    }
}

pub(crate) fn issue_formal_memory_maintenance_reauth(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    actor_person_id: &str,
    password: String,
    proposal_id: String,
    candidate_sha256: String,
    issued_at_unix_ms: u64,
) -> Result<VerifiedFormalMemoryMaintenanceReauth, String> {
    let password = SecretInput::from_utf8(password).map_err(|_| "invalid_request".to_owned())?;
    let store = postgres.governance().map_err(public_error)?;
    let record = require_bound_self(identity, postgres, &store, actor_person_id)?;
    if !may_issue_core_reauth_receipt(&record) {
        return Err("governance_credential.forbidden".to_owned());
    }
    let receipt = issue_privileged_receipt(identity, postgres, &store, &record, &password,
        ReauthPurpose::MemoryPrivilegedMaintain, NativeLoginReauthPurpose::MemoryMaintenance,
        proposal_id, candidate_sha256, issued_at_unix_ms)?;
    if receipt.purpose() != ReauthPurpose::MemoryPrivilegedMaintain
        || receipt.decision() != GovernanceVoteDecision::Yes
    {
        return Err("governance_credential.receipt_invalid".to_owned());
    }
    Ok(VerifiedFormalMemoryMaintenanceReauth {
        receipt_id: receipt.receipt_id().to_owned(),
        actor_person_id: record.person_id,
        proposal_id: receipt.proposal_id().to_owned(),
        candidate_sha256: receipt.proposal_hash().to_owned(),
        purpose: yichen_xingshi_runtime::FORMAL_MEMORY_MAINTENANCE_REAUTH_PURPOSE.to_owned(),
        decision: "yes".to_owned(),
        credential_revision: receipt.credential_revision(),
        issued_at_unix_ms: receipt.issued_at_unix_ms(),
        expires_at_unix_ms: receipt.expires_at_unix_ms(),
        authentication_source: receipt.authentication_source,
    })
}

/// Issue one short-lived receipt for a host-bound Xingshi business candidate.
/// The caller derives `actor_person_id` from the authenticated Desktop identity;
/// `require_bound_self` keeps a browser payload from impersonating a second
/// person or selecting another workspace's credential.
pub(crate) fn issue_formal_business_save_reauth(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    actor_person_id: &str,
    password: String,
    proposal_id: String,
    candidate_sha256: String,
    issued_at_unix_ms: u64,
) -> Result<VerifiedFormalBusinessSaveReauth, String> {
    let password = SecretInput::from_utf8(password).map_err(|_| "invalid_request".to_owned())?;
    let store = postgres.governance().map_err(public_error)?;
    let record = require_bound_self(identity, postgres, &store, actor_person_id)?;
    if !may_issue_core_reauth_receipt(&record) {
        return Err("governance_credential.forbidden".to_owned());
    }
    let receipt = issue_privileged_receipt(identity, postgres, &store, &record, &password,
        ReauthPurpose::BusinessPrivilegedSave, NativeLoginReauthPurpose::BusinessSave,
        proposal_id, candidate_sha256, issued_at_unix_ms)?;
    if receipt.purpose() != ReauthPurpose::BusinessPrivilegedSave
        || receipt.decision() != GovernanceVoteDecision::Yes
    {
        return Err("governance_credential.receipt_invalid".to_owned());
    }
    Ok(VerifiedFormalBusinessSaveReauth {
        receipt_id: receipt.receipt_id().to_owned(),
        actor_person_id: record.person_id,
        proposal_id: receipt.proposal_id().to_owned(),
        candidate_sha256: receipt.proposal_hash().to_owned(),
        purpose: yichen_xingshi_runtime::FORMAL_BUSINESS_SAVE_REAUTH_PURPOSE.to_owned(),
        decision: "yes".to_owned(),
        credential_revision: receipt.credential_revision(),
        issued_at_unix_ms: receipt.issued_at_unix_ms(),
        expires_at_unix_ms: receipt.expires_at_unix_ms(),
        authentication_source: receipt.authentication_source,
    })
}

pub(crate) fn issue_formal_notebook_save_reauth(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    actor_person_id: &str,
    password: String,
    proposal_id: String,
    candidate_sha256: String,
    issued_at_unix_ms: u64,
) -> Result<VerifiedNotebookSaveReauth, String> {
    let password = SecretInput::from_utf8(password).map_err(|_| "invalid_request".to_owned())?;
    let store = postgres.governance().map_err(public_error)?;
    let record = require_bound_self(identity, postgres, &store, actor_person_id)?;
    if !may_issue_core_reauth_receipt(&record) {
        return Err("governance_credential.forbidden".to_owned());
    }
    let receipt = issue_privileged_receipt(identity, postgres, &store, &record, &password,
        ReauthPurpose::NotebookPrivilegedSave, NativeLoginReauthPurpose::NotebookSave,
        proposal_id, candidate_sha256, issued_at_unix_ms)?;
    if receipt.purpose() != ReauthPurpose::NotebookPrivilegedSave
        || receipt.decision() != GovernanceVoteDecision::Yes
    {
        return Err("governance_credential.receipt_invalid".to_owned());
    }
    Ok(VerifiedNotebookSaveReauth {
        receipt_id: receipt.receipt_id().to_owned(),
        actor_person_id: record.person_id,
        proposal_id: receipt.proposal_id().to_owned(),
        candidate_sha256: receipt.proposal_hash().to_owned(),
        credential_revision: receipt.credential_revision(),
        issued_at_unix_ms: receipt.issued_at_unix_ms(),
        expires_at_unix_ms: receipt.expires_at_unix_ms(),
        authentication_source: receipt.authentication_source,
    })
}

pub(crate) fn issue_work_mode_switch_reauth(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    actor_person_id: &str,
    password: String,
    proposal_id: String,
    candidate_sha256: String,
    issued_at_unix_ms: u64,
) -> Result<VerifiedWorkModeSwitchReauth, String> {
    let password = SecretInput::from_utf8(password).map_err(|_| "invalid_request".to_owned())?;
    let store = postgres.governance().map_err(public_error)?;
    let scope = identity.authenticated_interconnect_scope().map_err(public_error)?
        .ok_or_else(|| "authentication_required".to_owned())?;
    if scope.native.owner_person_id != actor_person_id {
        return Err("governance_credential.forbidden".to_owned());
    }
    let governed_actor = resolve_authenticated_core_admin(identity, postgres, &store)?.person_id;
    let record = require_bound_self(identity, postgres, &store, &governed_actor)?;
    if !may_issue_core_reauth_receipt(&record) {
        return Err("governance_credential.forbidden".to_owned());
    }
    let receipt = issue_privileged_receipt(identity, postgres, &store, &record, &password,
        ReauthPurpose::WorkModePrivilegedSwitch, NativeLoginReauthPurpose::WorkModeSwitch,
        proposal_id, candidate_sha256, issued_at_unix_ms)?;
    if receipt.purpose() != ReauthPurpose::WorkModePrivilegedSwitch
        || receipt.decision() != GovernanceVoteDecision::Yes
    {
        return Err("governance_credential.receipt_invalid".to_owned());
    }
    Ok(VerifiedWorkModeSwitchReauth {
        receipt_id: receipt.receipt_id().to_owned(),
        actor_person_id: actor_person_id.to_owned(),
        governance_actor_person_id: record.person_id,
        proposal_id: receipt.proposal_id().to_owned(),
        candidate_sha256: receipt.proposal_hash().to_owned(),
        credential_revision: receipt.credential_revision(),
        issued_at_unix_ms: receipt.issued_at_unix_ms(),
        expires_at_unix_ms: receipt.expires_at_unix_ms(),
        authentication_source: receipt.authentication_source,
    })
}

fn mutate_with_password<F>(
    request: GovernanceCredentialPasswordRequest,
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    mutation: F,
) -> Result<GovernanceCredentialStatusResponse, String>
where
    F: FnOnce(
        &GovernanceCredentialHost,
        &str,
        &SecretInput,
        &ExternalCoreAdminRecord,
        &PostgresGovernanceStore,
    ) -> Result<ExternalCoreAdminCredentialState, GovernanceCredentialError>,
{
    let password =
        SecretInput::from_utf8(request.password).map_err(|_| "invalid_request".to_owned())?;
    let store = postgres.governance().map_err(public_error)?;
    let record = require_bound_self(identity, postgres, &store, &request.voter_person_id)?;
    require_current_record(&record)?;
    let host = load_host(&store, &identity)?;
    let state =
        mutation(&host, &record.person_id, &password, &record, &store).map_err(credential_error)?;
    status_response(&host, state)
}

fn mutate_status<F>(
    request: GovernanceCredentialPersonRequest,
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    mutation: F,
) -> Result<GovernanceCredentialStatusResponse, String>
where
    F: FnOnce(
        &GovernanceCredentialHost,
        &str,
        &ExternalCoreAdminRecord,
        &PostgresGovernanceStore,
    ) -> Result<ExternalCoreAdminCredentialState, GovernanceCredentialError>,
{
    let store = postgres.governance().map_err(public_error)?;
    let record = require_bound_self(identity, postgres, &store, &request.voter_person_id)?;
    require_current_record(&record)?;
    let host = load_host(&store, &identity)?;
    let state = mutation(&host, &record.person_id, &record, &store).map_err(credential_error)?;
    status_response(&host, state)
}

fn authenticated_context(identity: &DesktopIdentityState) -> Result<(String, String), String> {
    let native = identity
        .authenticated_native_identity_context()
        .map_err(public_error)?
        .ok_or_else(|| "authentication_required".to_owned())?;
    let (owner_person_id, database_workspace_id) = identity
        .authenticated_workspace_database_context()
        .map_err(public_error)?
        .ok_or_else(|| "authentication_required".to_owned())?;
    if native.owner_person_id != owner_person_id {
        return Err("governance_credential.forbidden".to_owned());
    }
    Ok((native.native_principal_id, database_workspace_id))
}

fn require_bound_self(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    store: &PostgresGovernanceStore,
    requested_person_id: &str,
) -> Result<ExternalCoreAdminRecord, String> {
    let record = resolve_authenticated_core_admin(identity, postgres, store)?;
    if record.person_id != requested_person_id {
        return Err("governance_credential.forbidden".to_owned());
    }
    Ok(record)
}

/// Resolve the signed-in native principal to the formal person used by receipts.
/// This is identity resolution only; issuing a receipt still verifies the password.
pub(crate) fn authenticated_core_admin_person_id(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
) -> Result<String, String> {
    let store = postgres.governance().map_err(public_error)?;
    Ok(resolve_authenticated_core_admin(identity, postgres, &store)?.person_id)
}

fn resolve_authenticated_core_admin(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    store: &PostgresGovernanceStore,
) -> Result<ExternalCoreAdminRecord, String> {
    let (native_principal_id, _) = authenticated_context(identity)?;
    let root = store
        .installation_root_binding()
        .map_err(store_error)?
        .ok_or_else(|| "governance_credential.forbidden".to_owned())?;
    let resolution = postgres
        .xingshi_formal()
        .map_err(public_error)?
        .resolve_runtime_identity(&RuntimeIdentityResolveRequest {
            workspace_id: root.workspace_id,
            ingress_domain: YICHEN_NATIVE_INGRESS_DOMAIN.to_owned(),
            stable_endpoint: BEICHEN_NATIVE_STABLE_ENDPOINT.to_owned(),
            channel_account_id: native_principal_id,
        })
        .map_err(store_error)?
        .ok_or_else(|| "governance_credential.forbidden".to_owned())?;
    let record = store
        .get_external_core_admin(&resolution.person_id)
        .map_err(store_error)?
        .ok_or_else(|| "governance_credential.forbidden".to_owned())?;
    Ok(record)
}

fn require_current_record(record: &ExternalCoreAdminRecord) -> Result<(), String> {
    if record.status == ExternalCoreAdminStatus::Removed {
        Err("governance_credential.forbidden".to_owned())
    } else {
        Ok(())
    }
}

#[cfg(test)]
const fn enrollment_status() -> ExternalCoreAdminStatus {
    ExternalCoreAdminStatus::Pending
}

fn may_issue_core_reauth_receipt(record: &ExternalCoreAdminRecord) -> bool {
    record.status == ExternalCoreAdminStatus::Active
        && record.credential_state == GovernanceCredentialState::Ready
}

const fn credential_override_kind_allowed(
    kind: yichen_xingshi_runtime::GovernanceProposalKind,
) -> bool {
    matches!(
        kind,
        yichen_xingshi_runtime::GovernanceProposalKind::PersonaUpdate
            | yichen_xingshi_runtime::GovernanceProposalKind::WorkModeUpdate
    )
}

fn load_host(store: &Arc<PostgresGovernanceStore>, identity: &DesktopIdentityState) -> Result<GovernanceCredentialHost, String> {
    let (scope, root) = identity.authenticated_governance_retirement_scope().map_err(public_error)?
        .ok_or_else(|| "authentication_required".to_owned())?;
    let key = yichen_postgres_runtime::WorkspaceDatabaseKey::new(scope.profile.workspace_database_key())
        .map_err(|_| "governance_credential.unavailable".to_owned())?;
    let database_name = yichen_postgres_runtime::DatabaseTarget::workspace(&key).database_name().to_owned();
    #[cfg(test)]
    let secret_store = fixture_store::select_for_identity(identity)?
        .unwrap_or_else(|| Arc::new(WindowsProtectedSecretStore::new()));
    #[cfg(not(test))]
    let secret_store = Arc::new(WindowsProtectedSecretStore::new());
    let source = store.clone();
    let (secret_store, records) = retirement::TrackedGovernanceSecrets::open(
        root,
        retirement::RetirementScope { owner_person_id: scope.native.owner_person_id,
            device_id: scope.native.device_id, workspace_database_key: key.as_str().to_owned() },
        secret_store,
        Arc::new(move || source.credential_retirement_snapshot(&database_name).map_err(|_| {
            yichen_identity::ProtectedSecretStoreError::new(yichen_identity::ProtectedSecretStoreErrorKind::Unavailable)
        })),
    ).map_err(|_| "governance_credential.unavailable".to_owned())?;
    let states = records
        .into_iter()
        .map(|record| {
            ExternalCoreAdminCredentialState::new(
                record.credential_record_id,
                record.person_id,
                record.credential_revision,
                identity_status(record.credential_state),
            )
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(credential_error)?;
    GovernanceCredentialHost::load_or_create(secret_store, states)
        .map_err(credential_error)
}

fn persist_state(
    store: &PostgresGovernanceStore,
    previous: Option<&ExternalCoreAdminRecord>,
    external_status: ExternalCoreAdminStatus,
    next: &ExternalCoreAdminCredentialState,
    expected_governance_revision: u64,
) -> Result<(), GovernanceCredentialError> {
    if let Some(previous) = previous {
        let next_revision = previous.credential_revision.checked_add(1);
        if previous.credential_record_id != next.credential_id()
            || previous.person_id != next.voter_person_id()
            || !(next.credential_revision() == previous.credential_revision
                || Some(next.credential_revision()) == next_revision)
        {
            return Err(GovernanceCredentialError::new(
                GovernanceCredentialErrorKind::StateChanged,
            ));
        }
    }
    store
        .upsert_external_core_admin(&UpsertExternalCoreAdminRequest {
            identity_person_id: previous
                .map(|record| record.identity_person_id.clone())
                .ok_or_else(|| {
                    GovernanceCredentialError::new(GovernanceCredentialErrorKind::StateUnavailable)
                })?,
            person_id: next.voter_person_id().to_owned(),
            status: external_status,
            credential_state: database_status(next.status()),
            credential_record_id: next.credential_id().to_owned(),
            credential_revision: next.credential_revision(),
            expected_governance_revision,
        })
        .map(|_| ())
        .map_err(|error| {
            GovernanceCredentialError::new(if error.kind() == XingshiFormalErrorKind::Conflict {
                GovernanceCredentialErrorKind::StateChanged
            } else {
                GovernanceCredentialErrorKind::StateUnavailable
            })
        })
}

fn persistence_error(
    error: yichen_xingshi_runtime::XingshiFormalError,
) -> GovernanceCredentialError {
    GovernanceCredentialError::new(if error.kind() == XingshiFormalErrorKind::Conflict {
        GovernanceCredentialErrorKind::StateChanged
    } else {
        GovernanceCredentialErrorKind::StateUnavailable
    })
}

fn identity_status(status: GovernanceCredentialState) -> GovernanceCredentialStatus {
    match status {
        GovernanceCredentialState::Ready => GovernanceCredentialStatus::Ready,
        GovernanceCredentialState::Locked => GovernanceCredentialStatus::Locked,
        GovernanceCredentialState::Revoked => GovernanceCredentialStatus::Revoked,
    }
}

fn database_status(status: GovernanceCredentialStatus) -> GovernanceCredentialState {
    match status {
        GovernanceCredentialStatus::Ready => GovernanceCredentialState::Ready,
        GovernanceCredentialStatus::Locked => GovernanceCredentialState::Locked,
        GovernanceCredentialStatus::Revoked => GovernanceCredentialState::Revoked,
    }
}

fn status_response(
    host: &GovernanceCredentialHost,
    state: ExternalCoreAdminCredentialState,
) -> Result<GovernanceCredentialStatusResponse, String> {
    Ok(GovernanceCredentialStatusResponse {
        voter_person_id: state.voter_person_id().to_owned(),
        registered: true,
        status: Some(state.status()),
        credential_revision: Some(state.credential_revision()),
        key_id: host.key_id().to_owned(),
    })
}

fn credential_error(error: GovernanceCredentialError) -> String {
    let code = match error.kind() {
        GovernanceCredentialErrorKind::InvalidRequest => "invalid_request",
        GovernanceCredentialErrorKind::AlreadyRegistered => "already_registered",
        GovernanceCredentialErrorKind::NotRegistered => "not_registered",
        GovernanceCredentialErrorKind::CredentialLocked => "credential_locked",
        GovernanceCredentialErrorKind::CredentialRevoked => "credential_revoked",
        GovernanceCredentialErrorKind::AuthenticationFailed => "authentication_failed",
        GovernanceCredentialErrorKind::StateChanged => "state_changed",
        GovernanceCredentialErrorKind::StateUnavailable => "state_unavailable",
        GovernanceCredentialErrorKind::RollbackFailed => "rollback_failed",
        GovernanceCredentialErrorKind::SecretUnavailable => "secret_unavailable",
        GovernanceCredentialErrorKind::SecretConflict => "secret_conflict",
        GovernanceCredentialErrorKind::SecretInvalid => "secret_invalid",
        GovernanceCredentialErrorKind::CryptoUnavailable => "crypto_unavailable",
        GovernanceCredentialErrorKind::ReceiptInvalid => "receipt_invalid",
        GovernanceCredentialErrorKind::ReceiptExpired => "receipt_expired",
    };
    format!("governance_credential.{code}")
}

fn store_error(error: yichen_xingshi_runtime::XingshiFormalError) -> String {
    match error.kind() {
        XingshiFormalErrorKind::Conflict => "governance_credential.state_changed".to_owned(),
        _ => "governance_credential.unavailable".to_owned(),
    }
}

fn public_error(_: &'static str) -> String {
    "governance_credential.unavailable".to_owned()
}

fn unix_time_ms() -> Result<u64, String> {
    let milliseconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "governance_credential.unavailable".to_owned())?
        .as_millis();
    u64::try_from(milliseconds).map_err(|_| "governance_credential.unavailable".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(
        status: ExternalCoreAdminStatus,
        credential_state: GovernanceCredentialState,
    ) -> ExternalCoreAdminRecord {
        ExternalCoreAdminRecord {
            identity_person_id: "a".repeat(64),
            person_id: "PID_TEST01".to_owned(),
            status,
            credential_state,
            credential_record_id: "gcred0123456789abcdef0123456789abcdef".to_owned(),
            credential_revision: 1,
            record_revision: 1,
            governance_revision: 1,
        }
    }

    #[test]
    fn public_enrollment_is_pending_and_not_voting_eligible() {
        assert_eq!(enrollment_status(), ExternalCoreAdminStatus::Pending);
        assert!(!may_issue_core_reauth_receipt(&record(
            enrollment_status(),
            GovernanceCredentialState::Ready,
        )));
    }

    #[test]
    fn voting_receipt_requires_both_active_eligibility_and_ready_credential() {
        assert!(may_issue_core_reauth_receipt(&record(
            ExternalCoreAdminStatus::Active,
            GovernanceCredentialState::Ready,
        )));
        assert!(!may_issue_core_reauth_receipt(&record(
            ExternalCoreAdminStatus::Active,
            GovernanceCredentialState::Locked,
        )));
        assert!(!may_issue_core_reauth_receipt(&record(
            ExternalCoreAdminStatus::Removed,
            GovernanceCredentialState::Ready,
        )));
    }

    #[test]
    fn core_maintenance_eligibility_is_equal_for_different_person_ids() {
        let first = record(
            ExternalCoreAdminStatus::Active,
            GovernanceCredentialState::Ready,
        );
        let mut second = first.clone();
        second.person_id = "PID_OTHER".to_owned();
        assert!(may_issue_core_reauth_receipt(&first));
        assert!(may_issue_core_reauth_receipt(&second));
    }

    #[test]
    fn password_override_cannot_adopt_core_switch_or_canvas() {
        use yichen_xingshi_runtime::GovernanceProposalKind;

        assert!(credential_override_kind_allowed(
            GovernanceProposalKind::PersonaUpdate
        ));
        assert!(credential_override_kind_allowed(
            GovernanceProposalKind::WorkModeUpdate
        ));
        assert!(!credential_override_kind_allowed(
            GovernanceProposalKind::AddExternalCoreAdmin
        ));
        assert!(!credential_override_kind_allowed(
            GovernanceProposalKind::RemoveExternalCoreAdmin
        ));
        assert!(!credential_override_kind_allowed(
            GovernanceProposalKind::CanvasReplace
        ));
        assert!(!credential_override_kind_allowed(
            GovernanceProposalKind::BeichenCoreSwitch
        ));
    }
}
