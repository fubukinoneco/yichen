use base64ct::{Base64UrlUnpadded, Encoding};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    ServerLicense, TrustedDeviceInvitation, WorkspaceTargetLocatorResult,
    parse_workspace_target_locator,
};
use yichen_identity::{DeviceLicense, PublicSigningKey};
use yichen_interconnect::{
    verify_known_trusted_device_invitation, verify_personal_workspace_descriptor,
    verify_server_license_signature,
};

use crate::auth::{AuthenticatedInterconnectScope, native_device_principal_id};

use super::*;

const MAX_TARGET_LOCATORS: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LocatorMode {
    PersonalDevice,
    Server,
}

/// Native-only selector. A browser never chooses the member/application owner.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "id",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(crate) enum LocatorAccountSelector {
    PersonalDevice,
    ServerApplication(String),
    ServerMember(String),
}

impl LocatorAccountSelector {
    pub(crate) fn for_connection(
        connection: &KnownWorkspaceConnection,
    ) -> Result<Self, &'static str> {
        match connection.kind {
            WorkspaceEntryKind::TrustedDevice if connection.personal_link_id.is_none() => {
                Ok(Self::PersonalDevice)
            }
            WorkspaceEntryKind::Server => {
                if let Some(card) = &connection.member_card {
                    return Ok(Self::ServerMember(card.claims.member_id.clone()));
                }
                connection
                    .application_id
                    .as_ref()
                    .map(|id| Self::ServerApplication(id.clone()))
                    .ok_or("workspace.target_locator_account_unavailable")
            }
            _ => Err("workspace.target_locator_target_invalid"),
        }
    }

    fn valid_for_mode(&self, mode: LocatorMode) -> bool {
        match (self, mode) {
            (Self::PersonalDevice, LocatorMode::PersonalDevice) => true,
            (Self::ServerApplication(id) | Self::ServerMember(id), LocatorMode::Server) => {
                is_lower_hex(id, 32)
            }
            _ => false,
        }
    }
}

/// An already cryptographically verified peer identity, never a deserialized DTO.
/// Construction/selection does not grant trust, account rights or a TLS pin.
#[derive(Clone, Debug)]
pub(crate) struct VerifiedLocatorTarget {
    mode: LocatorMode,
    target_id: String,
    target_public_key: String,
    workspace_id: String,
    personal_person_id: Option<String>,
    signed_candidates: Vec<String>,
}

impl VerifiedLocatorTarget {
    pub(crate) fn from_server_license(license: &ServerLicense) -> Result<Self, &'static str> {
        verify_server_license_signature(license).map_err(|_| "server.invitation_invalid")?;
        Ok(Self {
            mode: LocatorMode::Server,
            target_id: license.claims.server_id.clone(),
            target_public_key: license.claims.server_public_key.clone(),
            workspace_id: license.claims.workspace_id.clone(),
            personal_person_id: None,
            signed_candidates: license.claims.candidate_addresses.clone(),
        })
    }

    pub(crate) fn from_personal_descriptor(
        descriptor: &PersonalWorkspaceDescriptor,
        owner: &DeviceLicense,
    ) -> Result<Self, &'static str> {
        verify_personal_workspace_descriptor(descriptor, owner)
            .map_err(|_| "personal.workspace_descriptor_invalid")?;
        Ok(Self {
            mode: LocatorMode::PersonalDevice,
            target_id: descriptor.claims.owner_device_id.clone(),
            target_public_key: descriptor.claims.owner_device_public_key.clone(),
            workspace_id: descriptor.claims.workspace_id.clone(),
            personal_person_id: Some(descriptor.claims.person_id.clone()),
            signed_candidates: descriptor.claims.candidate_addresses.clone(),
        })
    }

    pub(crate) fn from_trusted_invitation(
        invitation: &TrustedDeviceInvitation,
        local_device: &DeviceLicense,
        identity_public_key: &PublicSigningKey,
    ) -> Result<Self, &'static str> {
        let verified =
            verify_known_trusted_device_invitation(invitation, local_device, identity_public_key)
                .map_err(|_| "personal.invitation_invalid")?;
        Ok(Self {
            mode: LocatorMode::PersonalDevice,
            target_id: invitation.claims.host_device_id.clone(),
            target_public_key: hex(verified
                .host_device_license()
                .device_public_key()
                .as_bytes()),
            workspace_id: invitation.claims.workspace_id.clone(),
            personal_person_id: Some(invitation.claims.host_person_id.clone()),
            signed_candidates: invitation.claims.candidate_addresses.clone(),
        })
    }

    pub(crate) fn workspace_id(&self) -> &str {
        &self.workspace_id
    }

    pub(crate) fn account_binding_id(&self, scope: &AuthenticatedInterconnectScope,
        selector: &LocatorAccountSelector) -> Result<String, &'static str> {
        TargetLocatorKey::new(scope, self, selector)?.binding_id()
    }

    fn validate_scope(&self, scope: &AuthenticatedInterconnectScope) -> Result<(), &'static str> {
        if scope.profile.person_id().as_str() != scope.native.owner_person_id
            || scope.profile.personal_workspace_id() != scope.native.personal_workspace_id
            || native_device_principal_id(&scope.native.owner_person_id, &scope.native.device_id)?
                != scope.native.native_principal_id
            || self
                .personal_person_id
                .as_ref()
                .is_some_and(|person| person != &scope.native.owner_person_id)
            || !is_lower_hex(&self.target_id, 32)
            || !is_lower_hex(&self.target_public_key, 64)
            || !is_lower_hex(&self.workspace_id, 32)
        {
            return Err("workspace.target_locator_target_invalid");
        }
        Ok(())
    }

    fn matches_connection(&self, known: &KnownWorkspaceConnection) -> bool {
        if known.workspace_id != self.workspace_id || known.personal_link_id.is_some() {
            return false;
        }
        match self.mode {
            LocatorMode::Server => matches!(decode_invitation_code(&known.invitation_code),
                Ok(WorkspaceInvitation::Server { server_license })
                    if known.kind == WorkspaceEntryKind::Server
                        && known.server_id.as_deref() == Some(self.target_id.as_str())
                        && server_license.claims.server_id == self.target_id
                        && server_license.claims.workspace_id == self.workspace_id
                        && server_license.claims.server_public_key == self.target_public_key),
            LocatorMode::PersonalDevice => {
                if known.kind != WorkspaceEntryKind::TrustedDevice
                    || known.device_id.as_deref() != Some(self.target_id.as_str())
                {
                    return false;
                }
                if let Some(descriptor) = &known.personal_workspace_descriptor {
                    return descriptor.claims.owner_device_id == self.target_id
                        && descriptor.claims.owner_device_public_key == self.target_public_key
                        && descriptor.claims.workspace_id == self.workspace_id
                        && Some(&descriptor.claims.person_id) == self.personal_person_id.as_ref();
                }
                let Ok(WorkspaceInvitation::TrustedDevice { invitation }) =
                    decode_invitation_code(&known.invitation_code)
                else {
                    return false;
                };
                let Ok(bytes) =
                    Base64UrlUnpadded::decode_vec(&invitation.claims.host_device_license_base64)
                else {
                    return false;
                };
                let Ok(owner) = DeviceLicense::from_bytes(&bytes) else {
                    return false;
                };
                invitation.claims.workspace_id == self.workspace_id
                    && invitation.claims.host_device_id == self.target_id
                    && Some(&invitation.claims.host_person_id) == self.personal_person_id.as_ref()
                    && hex(owner.device_public_key().as_bytes()) == self.target_public_key
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TargetLocatorSelectionKind {
    SignedCandidates,
    PersistedOverride,
    TemporaryOverride,
}

#[derive(Clone, Debug)]
pub(crate) struct ResolvedTargetLocator {
    pub candidate_addresses: Vec<String>,
    pub locator_binding_id: String,
    pub locator_revision: u64,
    pub selection_kind: TargetLocatorSelectionKind,
    native_target_binding: String,
    captured_target_records: Vec<TargetLocatorRecord>,
}

impl PartialEq for ResolvedTargetLocator {
    fn eq(&self, other: &Self) -> bool {
        self.candidate_addresses == other.candidate_addresses
            && self.locator_binding_id == other.locator_binding_id
            && self.locator_revision == other.locator_revision
            && self.selection_kind == other.selection_kind
    }
}

impl Eq for ResolvedTargetLocator {}

impl ResolvedTargetLocator {
    /// An initial unknown Server account may use this address for this attempt,
    /// but it cannot persist until authentication yields its native selector.
    pub(crate) fn with_temporary_locator(
        mut self,
        locator: Option<&str>,
    ) -> Result<Self, &'static str> {
        if let Some(locator) = locator {
            self.candidate_addresses = vec![
                parse_workspace_target_locator(locator)
                    .map_err(|_| "workspace.target_locator_invalid")?
                    .canonical_url()
                    .to_owned(),
            ];
            self.selection_kind = TargetLocatorSelectionKind::TemporaryOverride;
        }
        Ok(self)
    }

    pub(crate) fn target_locator(&self) -> Option<&str> {
        if self.selection_kind == TargetLocatorSelectionKind::SignedCandidates {
            None
        } else {
            self.candidate_addresses.first().map(String::as_str)
        }
    }

    pub(crate) fn projection(&self, workspace_id: &str) -> WorkspaceTargetLocatorResult {
        WorkspaceTargetLocatorResult {
            workspace_id: workspace_id.to_owned(),
            locator_binding_id: self.locator_binding_id.clone(),
            target_locator: self.target_locator().map(str::to_owned),
            locator_revision: self.locator_revision,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TargetLocatorKey {
    native_person_id: String,
    native_device_id: String,
    native_principal_id: String,
    local_personal_workspace_id: String,
    mode: LocatorMode,
    target_id: String,
    target_public_key: String,
    workspace_id: String,
    account_selector: LocatorAccountSelector,
}

impl TargetLocatorKey {
    fn binding_id(&self) -> Result<String, &'static str> {
        let mut digest = Sha256::new();
        digest.update(b"yichen.workspace.target-locator.binding.v1\0");
        digest.update(serde_json::to_vec(self).map_err(|_| "workspace.connection_store_invalid")?);
        Ok(format!("{:x}", digest.finalize()))
    }

    fn new(
        scope: &AuthenticatedInterconnectScope,
        target: &VerifiedLocatorTarget,
        account_selector: &LocatorAccountSelector,
    ) -> Result<Self, &'static str> {
        target.validate_scope(scope)?;
        if !account_selector.valid_for_mode(target.mode) {
            return Err("workspace.target_locator_account_unavailable");
        }
        Ok(Self {
            native_person_id: scope.native.owner_person_id.clone(),
            native_device_id: scope.native.device_id.clone(),
            native_principal_id: scope.native.native_principal_id.clone(),
            local_personal_workspace_id: scope.native.personal_workspace_id.clone(),
            mode: target.mode,
            target_id: target.target_id.clone(),
            target_public_key: target.target_public_key.clone(),
            workspace_id: target.workspace_id.clone(),
            account_selector: account_selector.clone(),
        })
    }

    fn matches_target(
        &self,
        scope: &AuthenticatedInterconnectScope,
        target: &VerifiedLocatorTarget,
    ) -> bool {
        self.native_person_id == scope.native.owner_person_id
            && self.native_device_id == scope.native.device_id
            && self.native_principal_id == scope.native.native_principal_id
            && self.local_personal_workspace_id == scope.native.personal_workspace_id
            && self.mode == target.mode
            && self.target_id == target.target_id
            && self.target_public_key == target.target_public_key
            && self.workspace_id == target.workspace_id
    }
}

fn native_target_binding(
    scope: &AuthenticatedInterconnectScope,
    target: &VerifiedLocatorTarget,
) -> Result<String, &'static str> {
    #[derive(Serialize)]
    struct TargetBinding<'a> {
        native_person_id: &'a str,
        native_device_id: &'a str,
        native_principal_id: &'a str,
        local_personal_workspace_id: &'a str,
        mode: LocatorMode,
        target_id: &'a str,
        target_public_key: &'a str,
        workspace_id: &'a str,
    }

    target.validate_scope(scope)?;
    let binding = TargetBinding {
        native_person_id: &scope.native.owner_person_id,
        native_device_id: &scope.native.device_id,
        native_principal_id: &scope.native.native_principal_id,
        local_personal_workspace_id: &scope.native.personal_workspace_id,
        mode: target.mode,
        target_id: &target.target_id,
        target_public_key: &target.target_public_key,
        workspace_id: &target.workspace_id,
    };
    let mut digest = Sha256::new();
    digest.update(b"yichen.workspace.target-locator.target-binding.v1\0");
    digest.update(serde_json::to_vec(&binding).map_err(|_| "workspace.connection_store_invalid")?);
    Ok(format!("{:x}", digest.finalize()))
}

fn capture_target_records(
    records: &[TargetLocatorRecord],
    scope: &AuthenticatedInterconnectScope,
    target: &VerifiedLocatorTarget,
) -> Vec<TargetLocatorRecord> {
    records
        .iter()
        .filter(|record| record.key.matches_target(scope, target))
        .cloned()
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TargetLocatorRecord {
    pub(super) key: TargetLocatorKey,
    target_locator: Option<String>,
    revision: u64,
}

pub(super) fn validate_records(
    records: &[TargetLocatorRecord],
    owner: &str,
    generation: u64,
) -> Result<(), &'static str> {
    if records.len() > MAX_TARGET_LOCATORS {
        return Err("workspace.connection_store_too_large");
    }
    let mut previous = None;
    for record in records {
        let key = &record.key;
        if key.native_person_id != owner
            || !is_lower_hex(&key.native_person_id, 64)
            || !is_lower_hex(&key.native_device_id, 32)
            || !is_lower_hex(&key.native_principal_id, 64)
            || native_device_principal_id(&key.native_person_id, &key.native_device_id)?
                != key.native_principal_id
            || !is_lower_hex(&key.local_personal_workspace_id, 32)
            || !is_lower_hex(&key.target_id, 32)
            || !is_lower_hex(&key.target_public_key, 64)
            || !is_lower_hex(&key.workspace_id, 32)
            || !key.account_selector.valid_for_mode(key.mode)
            || record.revision == 0
            || record.revision > generation
            || previous.is_some_and(|previous| previous >= key)
        {
            return Err("workspace.connection_store_invalid");
        }
        if let Some(locator) = &record.target_locator {
            let parsed = parse_workspace_target_locator(locator)
                .map_err(|_| "workspace.connection_store_invalid")?;
            if parsed.canonical_url() != locator {
                return Err("workspace.connection_store_invalid");
            }
        }
        previous = Some(key);
    }
    Ok(())
}

impl WorkspaceConnectionStore {
    pub(crate) fn resolve_target_locator(
        scope: &AuthenticatedInterconnectScope,
        target: &VerifiedLocatorTarget,
        account_selector: Option<&LocatorAccountSelector>,
    ) -> Result<ResolvedTargetLocator, &'static str> {
        target.validate_scope(scope)?;
        with_store_lock(&scope.profile, |directory, owner| {
            let a = read_slot(&directory.join(STORE_SLOT_A), owner);
            let b = read_slot(&directory.join(STORE_SLOT_B), owner);
            let current = select_current(&a, &b)?;
            let key = account_selector
                .map(|selector| TargetLocatorKey::new(scope, target, selector))
                .transpose()?;
            let binding_id = key
                .as_ref()
                .map(TargetLocatorKey::binding_id)
                .transpose()?
                .unwrap_or_default();
            let captured_target_records = capture_target_records(
                current.map_or(&[], |wire| wire.target_locators.as_slice()),
                scope,
                target,
            );
            let native_target_binding = native_target_binding(scope, target)?;
            let record = key.as_ref().and_then(|key| {
                current.and_then(|wire| {
                    wire.target_locators
                        .iter()
                        .find(|record| &record.key == key)
                })
            });
            Ok(match record {
                Some(record) if record.target_locator.is_some() => ResolvedTargetLocator {
                    candidate_addresses: vec![record.target_locator.clone().unwrap()],
                    locator_binding_id: binding_id,
                    locator_revision: record.revision,
                    selection_kind: TargetLocatorSelectionKind::PersistedOverride,
                    native_target_binding,
                    captured_target_records,
                },
                _ => ResolvedTargetLocator {
                    candidate_addresses: target.signed_candidates.clone(),
                    locator_binding_id: binding_id,
                    locator_revision: record.map_or(0, |record| record.revision),
                    selection_kind: TargetLocatorSelectionKind::SignedCandidates,
                    native_target_binding,
                    captured_target_records,
                },
            })
        })
    }

    pub(crate) fn set_target_locator(
        scope: &AuthenticatedInterconnectScope,
        target: &VerifiedLocatorTarget,
        account_selector: &LocatorAccountSelector,
        expected_connection: &KnownWorkspaceConnection,
        expected_locator_revision: Option<u64>,
        locator: Option<&str>,
    ) -> Result<ResolvedTargetLocator, &'static str> {
        let key = TargetLocatorKey::new(scope, target, account_selector)?;
        let locator_binding_id = key.binding_id()?;
        if !target.matches_connection(expected_connection)
            || LocatorAccountSelector::for_connection(expected_connection)? != *account_selector
        {
            return Err("remote.request_context_changed");
        }
        validate_connections(
            std::slice::from_ref(expected_connection),
            &scope.native.owner_person_id,
        )?;
        let locator = locator
            .map(|locator| {
                parse_workspace_target_locator(locator)
                    .map(|parsed| parsed.canonical_url().to_owned())
                    .map_err(|_| "workspace.target_locator_invalid")
            })
            .transpose()?;
        with_store_lock(&scope.profile, |directory, owner| {
            let a = read_slot(&directory.join(STORE_SLOT_A), owner);
            let b = read_slot(&directory.join(STORE_SLOT_B), owner);
            let wire = select_current(&a, &b)?.ok_or("remote.request_context_changed")?;
            let mut connections = wire.connections.clone();
            normalize_connections(&mut connections);
            if connections
                .iter()
                .find(|current| current.workspace_id == target.workspace_id)
                != Some(expected_connection)
            {
                return Err("remote.request_context_changed");
            }
            let existing = wire.target_locators.iter().find(|record| record.key == key);
            let mut records = wire.target_locators.clone();
            if expected_locator_revision
                .is_some_and(|expected| expected != existing.map_or(0, |record| record.revision))
            {
                return Err("remote.request_context_changed");
            }
            let revision = if existing.is_some_and(|record| record.target_locator == locator)
                || (existing.is_none() && locator.is_none())
            {
                existing.map_or(0, |record| record.revision)
            } else {
                let revision = wire
                    .generation
                    .checked_add(1)
                    .ok_or("workspace.connection_store_generation_exhausted")?;
                records.retain(|record| record.key != key);
                records.push(TargetLocatorRecord {
                    key,
                    target_locator: locator.clone(),
                    revision,
                });
                records.sort_by(|left, right| left.key.cmp(&right.key));
                save_store_unlocked(directory, owner, connections, None, Some(records.clone()))?;
                revision
            };
            Ok(ResolvedTargetLocator {
                candidate_addresses: locator
                    .clone()
                    .map(|locator| vec![locator])
                    .unwrap_or_else(|| target.signed_candidates.clone()),
                locator_binding_id,
                locator_revision: revision,
                selection_kind: if locator.is_some() {
                    TargetLocatorSelectionKind::PersistedOverride
                } else {
                    TargetLocatorSelectionKind::SignedCandidates
                },
                native_target_binding: native_target_binding(scope, target)?,
                captured_target_records: capture_target_records(&records, scope, target),
            })
        })
    }

    /// Commit authenticated metadata and its address ownership in one original
    /// dual-slot save. The selected endpoint is evidence, not new peer authority.
    pub(crate) fn upsert_authenticated_with_locator(
        scope: &AuthenticatedInterconnectScope,
        target: &VerifiedLocatorTarget,
        expected: Option<&KnownWorkspaceConnection>,
        mut connection: KnownWorkspaceConnection,
        used: &ResolvedTargetLocator,
    ) -> Result<(), &'static str> {
        target.validate_scope(scope)?;
        normalize_connections(std::slice::from_mut(&mut connection));
        if used.native_target_binding != native_target_binding(scope, target)?
            || !target.matches_connection(&connection)
            || expected.is_some_and(|old| {
                old.workspace_id != connection.workspace_id || old.kind != connection.kind
            })
        {
            return Err("remote.request_context_changed");
        }
        let selector = LocatorAccountSelector::for_connection(&connection)?;
        let key = TargetLocatorKey::new(scope, target, &selector)?;
        validate_linked_connection_proofs(&scope.profile, std::slice::from_ref(&connection))?;
        validate_connections(
            std::slice::from_ref(&connection),
            &scope.native.owner_person_id,
        )?;
        with_store_lock(&scope.profile, |directory, owner| {
            let a = read_slot(&directory.join(STORE_SLOT_A), owner);
            let b = read_slot(&directory.join(STORE_SLOT_B), owner);
            let wire = select_current(&a, &b)?;
            let mut connections = wire.map_or_else(Vec::new, |wire| wire.connections.clone());
            normalize_connections(&mut connections);
            let current_connection = connections
                .iter()
                .find(|current| current.workspace_id == connection.workspace_id);
            if current_connection != expected && current_connection != Some(&connection) {
                return Err("remote.request_context_changed");
            }
            let mut records = wire.map_or_else(Vec::new, |wire| wire.target_locators.clone());
            let existing = records.iter().find(|record| record.key == key);
            let captured = used
                .captured_target_records
                .iter()
                .find(|record| record.key == key);
            let explicit_temporary =
                used.selection_kind == TargetLocatorSelectionKind::TemporaryOverride;
            let inherits_used_override = existing.is_none() && used.target_locator().is_some();
            if explicit_temporary
                && current_connection == Some(&connection)
                && existing
                    .is_some_and(|record| record.target_locator.as_deref() == used.target_locator())
            {
                return Ok(());
            }
            if explicit_temporary || inherits_used_override {
                if existing != captured {
                    return Err("remote.request_context_changed");
                }
                if inherits_used_override && !used.locator_binding_id.is_empty() {
                    let source = used.captured_target_records.iter().find(|record| {
                        record.key.binding_id().as_deref() == Ok(used.locator_binding_id.as_str())
                    });
                    let current_source = records.iter().find(|record| {
                        record.key.binding_id().as_deref() == Ok(used.locator_binding_id.as_str())
                    });
                    if current_source != source {
                        return Err("remote.request_context_changed");
                    }
                }
                let locator = used
                    .target_locator()
                    .ok_or("workspace.target_locator_invalid")?;
                let canonical = parse_workspace_target_locator(locator)
                    .map_err(|_| "workspace.target_locator_invalid")?
                    .canonical_url()
                    .to_owned();
                if existing.is_none_or(|record| {
                    record.target_locator.as_deref() != Some(canonical.as_str())
                }) {
                    let revision = wire
                        .map_or(Some(1), |wire| wire.generation.checked_add(1))
                        .ok_or("workspace.connection_store_generation_exhausted")?;
                    records.retain(|record| record.key != key);
                    records.push(TargetLocatorRecord {
                        key,
                        target_locator: Some(canonical),
                        revision,
                    });
                    records.sort_by(|left, right| left.key.cmp(&right.key));
                }
            }
            if current_connection == Some(&connection)
                && wire.is_some_and(|wire| records == wire.target_locators)
            {
                return Ok(());
            }
            connections.retain(|current| current.workspace_id != connection.workspace_id);
            connections.push(connection);
            save_store_unlocked(directory, owner, connections, None, Some(records))
        })
    }

    /// Browser edits echo a native-produced binding as well as its revision.
    /// It is only an equality fence, never caller-supplied target authority.
    pub(crate) fn set_target_locator_if_binding(
        scope: &AuthenticatedInterconnectScope,
        target: &VerifiedLocatorTarget,
        account_selector: &LocatorAccountSelector,
        expected_connection: &KnownWorkspaceConnection,
        expected_locator_binding_id: &str,
        expected_locator_revision: u64,
        locator: Option<&str>,
    ) -> Result<ResolvedTargetLocator, &'static str> {
        if TargetLocatorKey::new(scope, target, account_selector)?.binding_id()?
            != expected_locator_binding_id
        {
            return Err("remote.request_context_changed");
        }
        Self::set_target_locator(
            scope,
            target,
            account_selector,
            expected_connection,
            Some(expected_locator_revision),
            locator,
        )
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
