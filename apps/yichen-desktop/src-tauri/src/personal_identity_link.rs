use serde::Serialize;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    PersonalDeviceLinkEndpoint, PersonalDeviceLinkInvitationPublic, PersonalDeviceLinkRole,
};
use yichen_interconnect::{
    VerifiedPersonalDeviceLinkCredentialPair, verify_personal_device_link_credential_pair,
    verify_personal_device_link_receipt, verify_personal_workspace_descriptor,
};
use yichen_xingshi_runtime::{
    BEICHEN_NATIVE_STABLE_ENDPOINT, BindNativePrincipalRequest, BindVerifiedChannelAccountRequest,
    RuntimeIdentityResolveRequest, XingshiFormalErrorKind, YICHEN_NATIVE_INGRESS_DOMAIN,
};

use crate::auth::{DesktopIdentityState, native_device_principal_id};
use crate::personal_identity_link_store::{
    MAX_INVITATIONS, PersonalIdentityLinkRecord, PersonalIdentityLinkState,
    PersonalIdentityLinkStore, PersonalLinkInvitationRecord, PersonalLinkInvitationStatus,
};
use crate::postgres::DesktopPostgresState;

const BIND_RETRY_LIMIT: usize = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PersonalLinkLocalBindingReceipt {
    pub(crate) relationship_revision: u64,
    pub(crate) governance_revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PersonalLinkDiagnosticStage {
    PeerProved,
    LocalAssociated,
    PeerAssociated,
    Ready,
    Revoked,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct PersonalLinkDiagnosticSnapshot {
    pub(crate) link_id: String,
    pub(crate) stage: PersonalLinkDiagnosticStage,
    /// `None` means the live governance mapping could not be observed. A historical receipt is
    /// never promoted to a current-ready answer on its own.
    pub(crate) local_binding_ready: Option<bool>,
    pub(crate) peer_binding_acknowledged: bool,
    pub(crate) credential_pair_ready: bool,
    pub(crate) revoked: bool,
    pub(crate) generation: u64,
    pub(crate) observed_at_unix_ms: u64,
    pub(crate) error_code: Option<String>,
}

pub(crate) fn persist_personal_link_invitation(
    profile: &yichen_identity::IdentityLocalProfile,
    invitation: PersonalDeviceLinkInvitationPublic,
    now_unix_ms: u64,
) -> Result<(), &'static str> {
    if invitation.claims.host_person_id != profile.person_id().as_str()
        || now_unix_ms == 0
        || invitation.claims.issued_at_unix_ms > now_unix_ms
        || invitation.claims.expires_at_unix_ms <= now_unix_ms
    {
        return Err("personal.link_invitation_invalid");
    }
    PersonalIdentityLinkStore::update(profile, |state| {
        if state.links.iter().any(|record| {
            record.link_id == invitation.claims.link_id
                || record.invitation_id == invitation.claims.invitation_id
        }) {
            return Err("personal.link_invitation_retired");
        }
        if let Some(existing) = state.invitations.iter().find(|record| {
            record.invitation.claims.invitation_id == invitation.claims.invitation_id
        }) {
            return if existing.invitation == invitation {
                Ok(())
            } else {
                Err("personal.link_invitation_conflict")
            };
        }
        for record in &mut state.invitations {
            if matches!(record.status, PersonalLinkInvitationStatus::Active) {
                record.status = PersonalLinkInvitationStatus::Revoked {
                    revoked_at_unix_ms: now_unix_ms,
                };
                record.updated_at_unix_ms = now_unix_ms;
            }
        }
        // The stopped listener cannot accept a superseded invitation, so its revoked tombstone
        // can be removed. A consumed invitation is retained while an enrollment is recoverable;
        // once its link is complete/revoked (or the invitation expires), the link record itself is
        // the authoritative history and unknown invitation requests still fail closed.
        let links = &state.links;
        state.invitations.retain(|record| {
            let has_terminal_link = links.iter().any(|link| {
                link.invitation_id == record.invitation.claims.invitation_id
                    && (link.ready() || link.revoked_at_unix_ms.is_some())
            });
            retain_invitation_record(
                &record.status,
                record.invitation.claims.expires_at_unix_ms,
                has_terminal_link,
                now_unix_ms,
            )
        });
        if state.invitations.len() >= MAX_INVITATIONS {
            return Err("personal.link_invitation_capacity_reached");
        }
        state.invitations.push(PersonalLinkInvitationRecord {
            invitation,
            status: PersonalLinkInvitationStatus::Active,
            updated_at_unix_ms: now_unix_ms,
        });
        Ok(())
    })
}

fn retain_invitation_record(
    status: &PersonalLinkInvitationStatus,
    expires_at_unix_ms: u64,
    has_terminal_link: bool,
    now_unix_ms: u64,
) -> bool {
    match status {
        PersonalLinkInvitationStatus::Active => expires_at_unix_ms > now_unix_ms,
        PersonalLinkInvitationStatus::Revoked { .. } => false,
        PersonalLinkInvitationStatus::Consumed { .. } => {
            expires_at_unix_ms > now_unix_ms && !has_terminal_link
        }
    }
}

pub(crate) fn consume_personal_link_invitation(
    profile: &yichen_identity::IdentityLocalProfile,
    invitation: &PersonalDeviceLinkInvitationPublic,
    peer: &PersonalDeviceLinkEndpoint,
    now_unix_ms: u64,
) -> Result<Option<PersonalIdentityLinkRecord>, &'static str> {
    PersonalIdentityLinkStore::update(profile, |state| {
        let existing_link = state.link(&invitation.claims.link_id).cloned();
        let record = state
            .invitations
            .iter_mut()
            .find(|record| {
                record.invitation.claims.invitation_id == invitation.claims.invitation_id
            })
            .ok_or("personal.link_invitation_unknown")?;
        if record.invitation != *invitation
            || record.invitation.claims.host_person_id != profile.person_id().as_str()
        {
            return Err("personal.link_invitation_binding_invalid");
        }
        if now_unix_ms < record.invitation.claims.issued_at_unix_ms
            || now_unix_ms >= record.invitation.claims.expires_at_unix_ms
        {
            return Err("personal.link_invitation_expired");
        }
        match &record.status {
            PersonalLinkInvitationStatus::Active => {
                record.status = PersonalLinkInvitationStatus::Consumed {
                    peer: peer.clone(),
                    consumed_at_unix_ms: now_unix_ms,
                };
                record.updated_at_unix_ms = now_unix_ms;
                Ok(None)
            }
            PersonalLinkInvitationStatus::Consumed {
                peer: established, ..
            } if established == peer => Ok(existing_link),
            PersonalLinkInvitationStatus::Consumed { .. } => {
                Err("personal.link_invitation_already_consumed")
            }
            PersonalLinkInvitationStatus::Revoked { .. } => Err("personal.link_invitation_revoked"),
        }
    })
}

pub(crate) fn personal_link_invitation_record(
    profile: &yichen_identity::IdentityLocalProfile,
    invitation_id: &str,
) -> Result<Option<PersonalLinkInvitationRecord>, &'static str> {
    Ok(PersonalIdentityLinkStore::load(profile)?
        .invitation(invitation_id)
        .cloned())
}

pub(crate) fn persist_personal_identity_link(
    profile: &yichen_identity::IdentityLocalProfile,
    incoming: PersonalIdentityLinkRecord,
) -> Result<PersonalIdentityLinkRecord, &'static str> {
    PersonalIdentityLinkStore::update(profile, |state| {
        if incoming.local.person_id != profile.person_id().as_str() {
            return Err("personal.link_local_identity_mismatch");
        }
        match state.link_mut(&incoming.link_id) {
            Some(current) => merge_link_progress(current, &incoming)?,
            None => state.links.push(incoming.clone()),
        }
        state
            .link(&incoming.link_id)
            .cloned()
            .ok_or("personal.link_store_unavailable")
    })
}

/// Replace only the pre-commit host transcript for the already authenticated peer. No completed
/// credential pair or binding receipt may be discarded. This is the recovery path when the host
/// persisted an enrollment response but the joining device never received it.
pub(crate) fn replace_unconfirmed_personal_identity_link(
    profile: &yichen_identity::IdentityLocalProfile,
    incoming: PersonalIdentityLinkRecord,
) -> Result<PersonalIdentityLinkRecord, &'static str> {
    PersonalIdentityLinkStore::update(profile, |state| {
        if incoming.local.person_id != profile.person_id().as_str() {
            return Err("personal.link_local_identity_mismatch");
        }
        if let Some(current) = state.link_mut(&incoming.link_id) {
            if current.joining_credential.is_some()
                || current.local_receipt.is_some()
                || current.peer_receipt.is_some()
                || current.revoked_at_unix_ms.is_some()
            {
                return Err("personal.link_enrollment_already_committed");
            }
            if current.link_id != incoming.link_id
                || current.invitation_id != incoming.invitation_id
                || current.local_role != incoming.local_role
                || current.local != incoming.local
                || current.peer != incoming.peer
                || current.invitation != incoming.invitation
                || current.host_device_license_base64 != incoming.host_device_license_base64
                || current.joining_device_license_base64 != incoming.joining_device_license_base64
                || !same_descriptor_endpoint(
                    &current.host_workspace_descriptor,
                    &incoming.host_workspace_descriptor,
                )
                || !same_descriptor_endpoint(
                    &current.joining_workspace_descriptor,
                    &incoming.joining_workspace_descriptor,
                )
            {
                return Err("personal.link_record_conflict");
            }
            *current = incoming.clone();
        } else {
            state.links.push(incoming.clone());
        }
        state
            .link(&incoming.link_id)
            .cloned()
            .ok_or("personal.link_store_unavailable")
    })
}

fn same_descriptor_endpoint(
    left: &yichen_contracts::PersonalWorkspaceDescriptor,
    right: &yichen_contracts::PersonalWorkspaceDescriptor,
) -> bool {
    left.claims.person_id == right.claims.person_id
        && left.claims.owner_device_id == right.claims.owner_device_id
        && left.claims.owner_device_public_key == right.claims.owner_device_public_key
        && left.claims.workspace_id == right.claims.workspace_id
}

pub(crate) fn persist_personal_link_descriptor(
    profile: &yichen_identity::IdentityLocalProfile,
    link_id: &str,
    descriptor: &yichen_contracts::PersonalWorkspaceDescriptor,
    now_unix_ms: u64,
) -> Result<PersonalIdentityLinkRecord, &'static str> {
    PersonalIdentityLinkStore::update(profile, |state| {
        let record = state.link_mut(link_id).ok_or("personal.link_not_found")?;
        let target = if descriptor.claims.person_id == record.local.person_id
            && descriptor.claims.owner_device_id == record.local.device_id
            && descriptor.claims.owner_device_public_key == record.local.device_public_key
            && descriptor.claims.workspace_id == record.local.workspace_id
        {
            match record.local_role {
                PersonalDeviceLinkRole::InvitationHost => &mut record.host_workspace_descriptor,
                PersonalDeviceLinkRole::JoiningDevice => &mut record.joining_workspace_descriptor,
            }
        } else if descriptor.claims.person_id == record.peer.person_id
            && descriptor.claims.owner_device_id == record.peer.device_id
            && descriptor.claims.owner_device_public_key == record.peer.device_public_key
            && descriptor.claims.workspace_id == record.peer.workspace_id
        {
            match record.local_role {
                PersonalDeviceLinkRole::InvitationHost => &mut record.joining_workspace_descriptor,
                PersonalDeviceLinkRole::JoiningDevice => &mut record.host_workspace_descriptor,
            }
        } else {
            return Err("personal.link_descriptor_binding_invalid");
        };
        if descriptor.claims.revision < target.claims.revision {
            return Ok(record.clone());
        }
        if descriptor.claims.revision == target.claims.revision && descriptor != target {
            return Err("personal.link_descriptor_conflict");
        }
        if descriptor.claims.revision > target.claims.revision {
            *target = descriptor.clone();
            record.updated_at_unix_ms = record.updated_at_unix_ms.max(now_unix_ms);
        }
        Ok(record.clone())
    })
}

/// Revoke every local link that names the selected peer device. Historical identity bindings are
/// intentionally retained; callers use the returned workspaces only to evict live sessions.
pub(crate) fn revoke_personal_links_for_peer(
    profile: &yichen_identity::IdentityLocalProfile,
    peer_device_id: &str,
    now_unix_ms: u64,
) -> Result<Vec<String>, &'static str> {
    if now_unix_ms == 0 {
        return Err("personal.link_revocation_invalid");
    }
    if !PersonalIdentityLinkStore::load(profile)?
        .links
        .iter()
        .any(|record| record.peer.device_id == peer_device_id)
    {
        return Ok(Vec::new());
    }
    PersonalIdentityLinkStore::update(profile, |state| {
        let mut link_ids = Vec::new();
        let mut workspace_ids = Vec::new();
        for record in &mut state.links {
            if record.peer.device_id != peer_device_id {
                continue;
            }
            link_ids.push(record.link_id.clone());
            if !workspace_ids.contains(&record.peer.workspace_id) {
                workspace_ids.push(record.peer.workspace_id.clone());
            }
            if record.revoked_at_unix_ms.is_none() {
                record.revoked_at_unix_ms = Some(now_unix_ms);
                record.updated_at_unix_ms = record.updated_at_unix_ms.max(now_unix_ms);
            }
        }
        if link_ids.is_empty() {
            return Ok(workspace_ids);
        }
        for invitation in &mut state.invitations {
            if !link_ids.contains(&invitation.invitation.claims.link_id) {
                continue;
            }
            if !matches!(
                &invitation.status,
                PersonalLinkInvitationStatus::Revoked { .. }
            ) {
                invitation.status = PersonalLinkInvitationStatus::Revoked {
                    revoked_at_unix_ms: now_unix_ms,
                };
                invitation.updated_at_unix_ms = invitation.updated_at_unix_ms.max(now_unix_ms);
            }
        }
        Ok(workspace_ids)
    })
}

fn merge_link_progress(
    current: &mut PersonalIdentityLinkRecord,
    incoming: &PersonalIdentityLinkRecord,
) -> Result<(), &'static str> {
    if current.link_id != incoming.link_id
        || current.invitation_id != incoming.invitation_id
        || current.enrollment_proof_sha256 != incoming.enrollment_proof_sha256
        || current.local_role != incoming.local_role
        || current.local != incoming.local
        || current.peer != incoming.peer
        || current.invitation != incoming.invitation
        || current.host_device_license_base64 != incoming.host_device_license_base64
        || current.joining_device_license_base64 != incoming.joining_device_license_base64
        || current.host_workspace_descriptor != incoming.host_workspace_descriptor
        || current.joining_workspace_descriptor != incoming.joining_workspace_descriptor
        || current.host_credential != incoming.host_credential
        || current.created_at_unix_ms != incoming.created_at_unix_ms
    {
        return Err("personal.link_record_conflict");
    }
    merge_once(
        &mut current.joining_credential,
        incoming.joining_credential.as_ref(),
    )?;
    merge_once(&mut current.local_receipt, incoming.local_receipt.as_ref())?;
    merge_once(&mut current.peer_receipt, incoming.peer_receipt.as_ref())?;
    match (current.revoked_at_unix_ms, incoming.revoked_at_unix_ms) {
        (None, Some(value)) => current.revoked_at_unix_ms = Some(value),
        (Some(left), Some(right)) if left != right => {
            return Err("personal.link_record_conflict");
        }
        _ => {}
    }
    current.updated_at_unix_ms = current.updated_at_unix_ms.max(incoming.updated_at_unix_ms);
    Ok(())
}

fn merge_once<T: Clone + Eq>(
    slot: &mut Option<T>,
    incoming: Option<&T>,
) -> Result<(), &'static str> {
    if let Some(value) = incoming {
        match slot.as_ref() {
            None => *slot = Some(value.clone()),
            Some(current) if current != value => {
                return Err("personal.link_record_conflict");
            }
            Some(_) => {}
        }
    }
    Ok(())
}

pub(crate) fn personal_link_record(
    profile: &yichen_identity::IdentityLocalProfile,
    link_id: &str,
) -> Result<Option<PersonalIdentityLinkRecord>, &'static str> {
    Ok(PersonalIdentityLinkStore::load(profile)?
        .link(link_id)
        .cloned())
}

pub(crate) fn ready_personal_link_record_for_peer(
    profile: &yichen_identity::IdentityLocalProfile,
    peer_person_id: &str,
    peer_device_id: &str,
) -> Result<Option<PersonalIdentityLinkRecord>, &'static str> {
    Ok(PersonalIdentityLinkStore::load(profile)?
        .links
        .into_iter()
        .find(|record| {
            record.peer.person_id == peer_person_id
                && record.peer.device_id == peer_device_id
                && record.ready()
                && record.revoked_at_unix_ms.is_none()
        }))
}

fn link_record_for_ref<'a>(
    state: &'a PersonalIdentityLinkState,
    link_or_workspace_ref: &str,
) -> Option<&'a PersonalIdentityLinkRecord> {
    state
        .links
        .iter()
        .find(|record| record.link_id == link_or_workspace_ref)
        .or_else(|| {
            state
                .links
                .iter()
                .filter(|record| record.peer.workspace_id == link_or_workspace_ref)
                .max_by_key(|record| {
                    (
                        record.ready() && record.revoked_at_unix_ms.is_none(),
                        record.revoked_at_unix_ms.is_none(),
                        record.updated_at_unix_ms,
                        record.link_id.clone(),
                    )
                })
        })
}

pub(crate) fn verified_personal_link_connection_record(
    profile: &yichen_identity::IdentityLocalProfile,
    link_id: &str,
    peer_descriptor: &yichen_contracts::PersonalWorkspaceDescriptor,
    now_unix_ms: u64,
) -> Result<PersonalIdentityLinkRecord, &'static str> {
    let record = personal_link_record(profile, link_id)?
        .filter(|record| record.ready() && record.revoked_at_unix_ms.is_none())
        .ok_or("personal.link_not_ready")?;
    verify_personal_link_record(&record, peer_descriptor, now_unix_ms)?;
    Ok(record)
}

pub(crate) fn verify_personal_link_record(
    record: &PersonalIdentityLinkRecord,
    peer_descriptor: &yichen_contracts::PersonalWorkspaceDescriptor,
    now_unix_ms: u64,
) -> Result<VerifiedPersonalDeviceLinkCredentialPair, &'static str> {
    if !record.ready() || record.revoked_at_unix_ms.is_some() {
        return Err("personal.link_not_ready");
    }
    if record.peer_workspace_descriptor() != peer_descriptor {
        return Err("personal.link_connection_binding_invalid");
    }
    let pair = record.credential_pair().ok_or("personal.link_not_ready")?;
    let verified = verify_personal_device_link_credential_pair(&pair, now_unix_ms)
        .map_err(|_| "personal.link_credential_pair_rejected")?;
    if verified.link_id() != record.link_id
        || verified.peer_for_local_person(&record.local.person_id) != Some(&record.peer)
    {
        return Err("personal.link_connection_binding_invalid");
    }
    let (local_license, peer_license) = match record.local_role {
        PersonalDeviceLinkRole::InvitationHost => (
            verified.host_device_license(),
            verified.joining_device_license(),
        ),
        PersonalDeviceLinkRole::JoiningDevice => (
            verified.joining_device_license(),
            verified.host_device_license(),
        ),
    };
    verify_personal_workspace_descriptor(peer_descriptor, peer_license)
        .map_err(|_| "personal.link_peer_descriptor_invalid")?;
    verify_personal_device_link_receipt(
        record
            .local_receipt
            .as_ref()
            .ok_or("personal.link_not_ready")?,
        &pair,
        &verified,
        local_license,
    )
    .map_err(|_| "personal.link_local_receipt_invalid")?;
    verify_personal_device_link_receipt(
        record
            .peer_receipt
            .as_ref()
            .ok_or("personal.link_not_ready")?,
        &pair,
        &verified,
        peer_license,
    )
    .map_err(|_| "personal.link_peer_receipt_rejected")?;
    Ok(verified)
}

pub(crate) fn personal_link_diagnostic_material(
    profile: &yichen_identity::IdentityLocalProfile,
    link_or_workspace_ref: &str,
    observed_at_unix_ms: u64,
) -> Result<(PersonalLinkDiagnosticSnapshot, PersonalIdentityLinkRecord), &'static str> {
    let state = PersonalIdentityLinkStore::load(profile)?;
    let record =
        link_record_for_ref(&state, link_or_workspace_ref).ok_or("personal.link_not_found")?;
    Ok((
        personal_link_diagnostic_snapshot(&state, record, observed_at_unix_ms),
        record.clone(),
    ))
}

fn personal_link_diagnostic_snapshot(
    state: &PersonalIdentityLinkState,
    record: &PersonalIdentityLinkRecord,
    observed_at_unix_ms: u64,
) -> PersonalLinkDiagnosticSnapshot {
    let credential_pair_ready = record.credential_pair().is_some();
    let local_receipt_present = record.local_receipt.is_some();
    let peer_binding_acknowledged = record.peer_receipt.is_some();
    let revoked = record.revoked_at_unix_ms.is_some();
    let stage = if revoked {
        PersonalLinkDiagnosticStage::Revoked
    } else if record.ready() {
        PersonalLinkDiagnosticStage::Ready
    } else if peer_binding_acknowledged {
        PersonalLinkDiagnosticStage::PeerAssociated
    } else if local_receipt_present {
        PersonalLinkDiagnosticStage::LocalAssociated
    } else {
        PersonalLinkDiagnosticStage::PeerProved
    };
    PersonalLinkDiagnosticSnapshot {
        link_id: record.link_id.clone(),
        stage,
        local_binding_ready: None,
        peer_binding_acknowledged,
        credential_pair_ready,
        revoked,
        generation: state.generation,
        observed_at_unix_ms,
        error_code: None,
    }
}

pub(crate) fn personal_link_binding_scope_sha256(
    link_id: &str,
    local: &PersonalDeviceLinkEndpoint,
    peer: &PersonalDeviceLinkEndpoint,
) -> Result<String, &'static str> {
    let bytes = serde_json::to_vec(&(link_id, local, peer))
        .map_err(|_| "personal.link_binding_scope_invalid")?;
    let mut digest = Sha256::new();
    digest.update(b"yichen.personal-device-link.binding-scope.v2\0");
    digest.update(bytes);
    Ok(format!("{:x}", digest.finalize()))
}

/// Bind a peer only after the interconnect protocol has verified both the
/// peer's identity root and the private key for its licensed device.
pub(crate) fn bind_verified_personal_link_peer(
    app: &AppHandle,
    expected_local: &PersonalDeviceLinkEndpoint,
    peer_person_id: &str,
    peer_device_id: &str,
) -> Result<PersonalLinkLocalBindingReceipt, &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    let postgres = app.state::<DesktopPostgresState>();
    bind_verified_personal_peer_channel(
        &identity,
        &postgres,
        expected_local,
        peer_person_id,
        peer_device_id,
    )
}

/// Call only after licensed-device challenge and explicit personal-device trust
/// have been verified. Retrying an accepted link completes either partial binding.
pub(crate) fn bind_verified_personal_peer_channel(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    expected_local: &PersonalDeviceLinkEndpoint,
    peer_person_id: &str,
    peer_device_id: &str,
) -> Result<PersonalLinkLocalBindingReceipt, &'static str> {
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    if expected_local.person_id != scope.native.owner_person_id
        || expected_local.identity_public_key != scope.identity_public_key
        || expected_local.device_id != scope.native.device_id
        || expected_local.device_public_key != scope.device_public_key
        || expected_local.workspace_id != scope.profile.personal_workspace_id()
    {
        return Err("personal.link_local_identity_mismatch");
    }
    let governance = postgres
        .governance()
        .map_err(|_| "personal.link_local_binding_not_ready")?;
    let formal = postgres
        .xingshi_formal_if_initialized()
        .map_err(|_| "personal.link_local_binding_not_ready")?;
    identity.check_interconnect_scope(&scope)?;
    let root = governance
        .try_installation_root_binding()
        .map_err(|_| "personal.link_local_binding_unavailable")?
        .ok_or("personal.link_local_binding_not_ready")?;
    if root.workspace_id != scope.profile.workspace_database_key() {
        return Err("personal.link_local_binding_integrity_violation");
    }
    let local_resolution = formal
        .try_resolve_runtime_identity(&RuntimeIdentityResolveRequest {
            workspace_id: root.workspace_id.clone(),
            ingress_domain: YICHEN_NATIVE_INGRESS_DOMAIN.to_owned(),
            stable_endpoint: BEICHEN_NATIVE_STABLE_ENDPOINT.to_owned(),
            channel_account_id: scope.native.native_principal_id.clone(),
        })
        .map_err(|_| "personal.link_local_binding_unavailable")?
        .ok_or("personal.link_local_binding_not_ready")?;
    if local_resolution.person_id != root.person_id {
        return Err("personal.link_local_binding_integrity_violation");
    }
    let peer_principal = native_device_principal_id(peer_person_id, peer_device_id)?;
    let peer_native = formal
        .try_resolve_runtime_identity(&RuntimeIdentityResolveRequest {
            workspace_id: root.workspace_id.clone(),
            ingress_domain: YICHEN_NATIVE_INGRESS_DOMAIN.to_owned(),
            stable_endpoint: BEICHEN_NATIVE_STABLE_ENDPOINT.to_owned(),
            channel_account_id: peer_principal.clone(),
        })
        .map_err(|_| "personal.link_local_binding_unavailable")?;
    if peer_native
        .as_ref()
        .is_some_and(|peer| peer.person_id != root.person_id)
    {
        return Err("personal.link_local_binding_integrity_violation");
    }
    for attempt in 0..BIND_RETRY_LIMIT {
        if peer_native.is_some() {
            break;
        }
        let target = governance
            .try_native_principal_binding_target(&root.workspace_id, &root.person_id)
            .map_err(|error| match error.kind() {
                XingshiFormalErrorKind::NotFound => "personal.link_local_binding_not_ready",
                _ => "personal.link_local_binding_unavailable",
            })?;
        let request = BindNativePrincipalRequest {
            actor_person_id: root.person_id.clone(),
            workspace_id: root.workspace_id.clone(),
            target_person_id: root.person_id.clone(),
            native_principal_id: peer_principal.clone(),
            expected_relationship_revision: target.relationship_revision,
            expected_governance_revision: target.governance_revision,
        };
        identity.check_interconnect_scope(&scope)?;
        match governance.try_bind_native_principal(&request) {
            Ok(_) => break,
            Err(error)
                if error.kind() == XingshiFormalErrorKind::Conflict
                    && attempt + 1 < BIND_RETRY_LIMIT => {}
            Err(error) if error.kind() == XingshiFormalErrorKind::Conflict => {
                return Err("personal.link_local_binding_conflict");
            }
            Err(_) => return Err("personal.link_local_binding_unavailable"),
        }
    }
    for attempt in 0..BIND_RETRY_LIMIT {
        let target = governance
            .try_native_principal_binding_target(&root.workspace_id, &root.person_id)
            .map_err(|error| match error.kind() {
                XingshiFormalErrorKind::NotFound => "personal.link_local_binding_not_ready",
                _ => "personal.link_local_binding_unavailable",
            })?;
        let request = BindVerifiedChannelAccountRequest {
            actor_person_id: root.person_id.clone(),
            workspace_id: root.workspace_id.clone(),
            target_person_id: root.person_id.clone(),
            ingress_domain: "external_channel".to_owned(),
            stable_endpoint: format!("yichen_framework:{}", scope.profile.personal_workspace_id()),
            account_id: peer_principal.clone(),
            nicknames: Vec::new(),
            attributes: std::collections::BTreeMap::new(),
            expected_relationship_revision: target.relationship_revision,
            expected_governance_revision: target.governance_revision,
        };
        identity.check_interconnect_scope(&scope)?;
        match governance.bind_verified_channel_account(&request) {
            Ok(receipt) => {
                identity.check_interconnect_scope(&scope)?;
                return Ok(PersonalLinkLocalBindingReceipt {
                    relationship_revision: receipt.relationship_revision,
                    governance_revision: receipt.governance_revision,
                });
            }
            Err(error)
                if error.kind() == XingshiFormalErrorKind::Conflict
                    && attempt + 1 < BIND_RETRY_LIMIT => {}
            Err(error) if error.kind() == XingshiFormalErrorKind::Conflict => {
                return Err("personal.link_local_binding_conflict");
            }
            Err(_) => return Err("personal.link_local_binding_unavailable"),
        }
    }
    Err("personal.link_local_binding_conflict")
}

pub(crate) fn personal_link_peer_binding_present(
    app: &AppHandle,
    peer_person_id: &str,
    peer_device_id: &str,
) -> Result<bool, &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let postgres = app.state::<DesktopPostgresState>();
    let governance = postgres
        .governance()
        .map_err(|_| "personal.link_local_binding_not_ready")?;
    let formal = postgres
        .xingshi_formal_if_initialized()
        .map_err(|_| "personal.link_local_binding_not_ready")?;
    identity.check_interconnect_scope(&scope)?;
    let root = governance
        .try_installation_root_binding()
        .map_err(|_| "personal.link_local_binding_unavailable")?
        .ok_or("personal.link_local_binding_not_ready")?;
    if root.workspace_id != scope.profile.workspace_database_key() {
        return Err("personal.link_local_binding_integrity_violation");
    }
    let peer_native_principal = native_device_principal_id(peer_person_id, peer_device_id)?;
    let native = formal
        .try_resolve_runtime_identity(&RuntimeIdentityResolveRequest {
            workspace_id: root.workspace_id.clone(),
            ingress_domain: YICHEN_NATIVE_INGRESS_DOMAIN.to_owned(),
            stable_endpoint: BEICHEN_NATIVE_STABLE_ENDPOINT.to_owned(),
            channel_account_id: peer_native_principal.clone(),
        })
        .map_err(|_| "personal.link_local_binding_unavailable")?;
    let channel = formal
        .try_resolve_runtime_identity(&RuntimeIdentityResolveRequest {
            workspace_id: root.workspace_id,
            ingress_domain: "external_channel".to_owned(),
            stable_endpoint: format!("yichen_framework:{}", scope.profile.personal_workspace_id()),
            channel_account_id: peer_native_principal,
        })
        .map_err(|_| "personal.link_local_binding_unavailable")?;
    identity.check_interconnect_scope(&scope)?;
    Ok(
        native.is_some_and(|resolved| resolved.person_id == root.person_id)
            && channel.is_some_and(|resolved| resolved.person_id == root.person_id),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer() -> PersonalDeviceLinkEndpoint {
        PersonalDeviceLinkEndpoint {
            person_id: "1".repeat(64),
            identity_public_key: "2".repeat(64),
            device_id: "3".repeat(32),
            device_public_key: "4".repeat(64),
            workspace_id: "workspace-peer".to_owned(),
        }
    }

    #[test]
    fn personal_link_invitation_reclamation_keeps_only_recoverable_consumption() {
        let now = 100;
        let consumed = PersonalLinkInvitationStatus::Consumed {
            peer: peer(),
            consumed_at_unix_ms: 50,
        };
        let revoked = PersonalLinkInvitationStatus::Revoked {
            revoked_at_unix_ms: 50,
        };

        assert!(retain_invitation_record(&consumed, 200, false, now));
        assert!(!retain_invitation_record(&consumed, 100, false, now));
        assert!(!retain_invitation_record(&consumed, 200, true, now));
        assert!(!retain_invitation_record(&revoked, 200, false, now));
        assert!(retain_invitation_record(
            &PersonalLinkInvitationStatus::Active,
            200,
            false,
            now,
        ));
    }
}
