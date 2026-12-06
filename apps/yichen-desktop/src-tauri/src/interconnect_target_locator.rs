use super::*;
use crate::workspace_connections::{LocatorAccountSelector, ResolvedTargetLocator, VerifiedLocatorTarget};

pub(crate) fn verified_known_target(
    identity: &DesktopIdentityState, runtime: &DesktopInterconnectState,
    scope: &AuthenticatedInterconnectScope, known: &KnownWorkspaceConnection,
) -> Result<(VerifiedLocatorTarget, LocatorAccountSelector), &'static str> {
    identity.check_interconnect_scope(scope)?;
    let selector = LocatorAccountSelector::for_connection(known)?;
    if known.kind == WorkspaceEntryKind::TrustedDevice && known.personal_link_id.is_none()
        && let Some(descriptor) = &known.personal_workspace_descriptor {
        let owner = runtime.personal_trust.verified_license_for_descriptor(&scope.profile, descriptor)?;
        let target = VerifiedLocatorTarget::from_personal_descriptor(descriptor, &owner)?;
        if target.workspace_id() != known.workspace_id { return Err("workspace.target_locator_target_invalid"); }
        identity.check_interconnect_scope(scope)?;
        return Ok((target, selector));
    }
    let target = match decode_invitation_code(&known.invitation_code).map_err(|_| "workspace.invitation_invalid")? {
        WorkspaceInvitation::Server { server_license } if known.kind == WorkspaceEntryKind::Server =>
            VerifiedLocatorTarget::from_server_license(&server_license)?,
        WorkspaceInvitation::TrustedDevice { invitation } if known.kind == WorkspaceEntryKind::TrustedDevice
            && known.personal_link_id.is_none() => {
            let invited_target = identity.with_current_interconnect_material(scope, |root, device, _|
                VerifiedLocatorTarget::from_trusted_invitation(&invitation, device.license(), root.identity().identity_public_key()))?;
            invited_target
        }
        _ => return Err("workspace.target_locator_target_invalid"),
    };
    if target.workspace_id() != known.workspace_id { return Err("workspace.target_locator_target_invalid"); }
    identity.check_interconnect_scope(scope)?;
    Ok((target, selector))
}

pub(super) fn resolve_known(
    identity: &DesktopIdentityState, runtime: &DesktopInterconnectState,
    scope: &AuthenticatedInterconnectScope, known: &KnownWorkspaceConnection,
) -> Result<ResolvedTargetLocator, &'static str> {
    let (target, selector) = verified_known_target(identity, runtime, scope, known)?;
    WorkspaceConnectionStore::resolve_target_locator(scope, &target, Some(&selector))
}

pub(super) fn resolve_server(
    scope: &AuthenticatedInterconnectScope, license: &ServerLicense, selector: Option<&LocatorAccountSelector>,
) -> Result<ResolvedTargetLocator, &'static str> {
    WorkspaceConnectionStore::resolve_target_locator(scope, &VerifiedLocatorTarget::from_server_license(license)?, selector)
}

pub(super) fn connect(
    client: &RemoteTlsClient, locator: &ResolvedTargetLocator,
) -> Result<RemoteTlsConnection, &'static str> {
    match locator.target_locator() {
        Some(address) => client.connect_locator(address),
        None => client.connect_candidates(&locator.candidate_addresses),
    }.map_err(|error| map_transport_error(error.kind()))
}

pub(super) fn connect_before(
    client: &RemoteTlsClient, locator: &ResolvedTargetLocator, deadline: Instant,
) -> Result<RemoteTlsConnection, &'static str> {
    match locator.target_locator() {
        Some(address) => client.connect_locator_before(address, deadline),
        None => client.connect_candidates_before(&locator.candidate_addresses, deadline),
    }.map_err(|error| map_transport_error(error.kind()))
}
