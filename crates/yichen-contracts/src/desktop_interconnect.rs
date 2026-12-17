use serde::{Deserialize, Deserializer, Serialize};

#[path = "desktop_interconnect/target_locator.rs"]
mod target_locator;
pub use target_locator::*;

use crate::remote_wire::REMOTE_REGISTRATION_SECRET_MAX_CHARS;
use crate::validation::validate_identifier;

use crate::{
    ContractValidationError, PersonalDeviceLicenseRecord, PersonalWorkspaceDescriptor,
    ServerHealthSnapshot, ServerMemberRole, ServerMemberStatus, ServerRegistrationAnswer,
    ServerRegistrationApplicationStatus, ServerRegistrationFieldDefinition,
    ServerRegistrationPolicy, ServerRoleDefinition, WorkspaceEntry, WorkspaceEntryKind,
    WorkspaceFixedModuleKind, WorkspaceInvitation, WorkspaceListResult, WorkspacePageAvailability,
};

pub const DESKTOP_INTERCONNECT_SCHEMA_VERSION: u16 = 1;
pub const INTERCONNECT_MIN_CONFIGURABLE_PORT: u16 = 1_024;
pub const INTERCONNECT_DEFAULT_PERSONAL_PORT: u16 = 28_450;
pub const INTERCONNECT_DEFAULT_SERVER_PORT: u16 = 28_451;
pub const SERVER_LISTENER_DEFAULT_CAPACITY: u16 = 32;
pub const SERVER_LISTENER_MIN_CAPACITY: u16 = 1;
pub const SERVER_LISTENER_MAX_CAPACITY: u16 = 128;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum InterconnectListenScope {
    #[default]
    AllInterfaces,
    LoopbackOnly,
}

impl InterconnectListenScope {
    pub const fn is_all_interfaces(&self) -> bool {
        matches!(self, Self::AllInterfaces)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct InterconnectNetworkSettingsRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct InterconnectNetworkSettingsUpdateRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub personal_device_port: u16,
    pub circle_server_port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub listen_scope: Option<InterconnectListenScope>,
}

impl InterconnectNetworkSettingsUpdateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_interconnect_ports(self.personal_device_port, self.circle_server_port)?;
        if self.expected_revision == 0 {
            return Err(ContractValidationError::new(
                "expected_revision",
                "must be non-zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct InterconnectNetworkSettings {
    pub schema_version: u16,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub personal_device_port: u16,
    pub circle_server_port: u16,
    #[serde(default)]
    pub listen_scope: InterconnectListenScope,
    pub personal_device_port_locked: bool,
    pub circle_server_port_locked: bool,
}

impl InterconnectNetworkSettings {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != DESKTOP_INTERCONNECT_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        if self.revision == 0 {
            return Err(ContractValidationError::new("revision", "must be non-zero"));
        }
        validate_interconnect_ports(self.personal_device_port, self.circle_server_port)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum InterconnectListenerState {
    Stopped,
    Stopping,
    Starting,
    Listening,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerListenerRecoveryState {
    NotRequested,
    Pending,
    Restoring,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalHostingStatus {
    pub supported: bool,
    pub enabled: bool,
    #[serde(default)]
    pub beichen_enabled: bool,
    pub join_password_configured: bool,
    pub listener_state: InterconnectListenerState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invitation_code: Option<String>,
    pub listen_addresses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PersonalDeviceApplicationStatus {
    Pending,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceApplication {
    pub application_id: String,
    pub device_license: PersonalDeviceLicenseRecord,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_descriptor: Option<PersonalWorkspaceDescriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_only_source: Option<crate::PdiClientOnlySource>,
    pub status: PersonalDeviceApplicationStatus,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub requested_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl PersonalDeviceApplication {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("application_id", &self.application_id)?;
        self.device_license.validate()?;
        let source_matches = match self.source()? {
            PersonalDeviceSource::ListenerDescriptor(descriptor) => {
                descriptor.validate()?;
                descriptor.claims.person_id == self.device_license.person_id
                    && descriptor.claims.owner_device_id == self.device_license.device_id
                    && descriptor.claims.owner_device_public_key == self.device_license.device_public_key
            }
            PersonalDeviceSource::ClientOnlySource(source) => {
                source.validate()?;
                let claims = &source.client_credential.claims;
                claims.person_id == self.device_license.person_id
                    && claims.device_id == self.device_license.device_id
                    && claims.device_public_key == self.device_license.device_public_key
            }
        };
        if !source_matches || self.requested_at_unix_ms == 0
            || self.updated_at_unix_ms < self.requested_at_unix_ms
        {
            return Err(ContractValidationError::new(
                "workspace_descriptor",
                "must describe the applying formal device",
            ));
        }
        Ok(())
    }

    pub fn source(&self) -> Result<PersonalDeviceSource<'_>, ContractValidationError> {
        match (&self.workspace_descriptor, &self.client_only_source) {
            (Some(descriptor), None) => Ok(PersonalDeviceSource::ListenerDescriptor(descriptor)),
            (None, Some(source)) => Ok(PersonalDeviceSource::ClientOnlySource(source)),
            _ => Err(ContractValidationError::new("source", "must contain exactly one real device source")),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum PersonalDeviceSource<'a> {
    ListenerDescriptor(&'a PersonalWorkspaceDescriptor),
    ClientOnlySource(&'a crate::PdiClientOnlySource),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceApplicationSummary {
    pub application_id: String,
    pub device_id: String,
    pub device_name: String,
    pub workspace_id: String,
    pub workspace_display_name: String,
    #[serde(default)]
    pub source_kind: crate::PersonalDeviceSourceKind,
    pub status: PersonalDeviceApplicationStatus,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub requested_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalTrustedDeviceSummary {
    pub device_id: String,
    pub device_name: String,
    pub workspace_id: String,
    pub workspace_display_name: String,
    #[serde(default)]
    pub source_kind: crate::PersonalDeviceSourceKind,
    pub is_current_device: bool,
    pub is_trust_root: bool,
    pub can_revoke: bool,
    pub reachable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceTrustSnapshotRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceTrustSnapshot {
    pub schema_version: u16,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub applications: Vec<PersonalDeviceApplicationSummary>,
    pub trusted_devices: Vec<PersonalTrustedDeviceSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceApplicationDecisionRequest {
    pub application_id: String,
}

impl PersonalDeviceApplicationDecisionRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("application_id", &self.application_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalTrustedDeviceRevokeRequest {
    pub device_id: String,
}

impl PersonalTrustedDeviceRevokeRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("device_id", &self.device_id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum InterconnectHostingMode {
    None,
    PersonalDevice,
    Server,
    Both,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceInterconnectSnapshotRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceInterconnectSnapshot {
    pub schema_version: u16,
    pub workspaces: WorkspaceListResult,
    pub personal_hosting: PersonalHostingStatus,
    pub hosting_mode: InterconnectHostingMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct WorkspaceJoinRequest {
    pub target: WorkspaceJoinTarget,
    pub invitation_code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_locator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_nickname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join_password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub registration_policy_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub registration_answers: Vec<ServerRegistrationAnswer>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceJoinRequestWire {
    #[serde(default)]
    target: Option<WorkspaceJoinTarget>,
    invitation_code: String,
    #[serde(default)]
    target_locator: Option<String>,
    #[serde(default)]
    server_nickname: Option<String>,
    #[serde(default)]
    join_password: Option<String>,
    #[serde(default)]
    first_join_secret: Option<String>,
    #[serde(default)]
    registration_policy_revision: Option<u64>,
    #[serde(default)]
    registration_answers: Vec<ServerRegistrationAnswer>,
}

impl<'de> Deserialize<'de> for WorkspaceJoinRequest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = WorkspaceJoinRequestWire::deserialize(deserializer)?;
        if wire.join_password.is_some() && wire.first_join_secret.is_some() {
            return Err(serde::de::Error::custom(
                "join_password and first_join_secret cannot both be provided",
            ));
        }
        let target = wire.target.unwrap_or_else(|| {
            if wire.server_nickname.is_some() {
                WorkspaceJoinTarget::Server
            } else {
                WorkspaceJoinTarget::PersonalDevice
            }
        });
        Ok(Self {
            target,
            invitation_code: wire.invitation_code,
            target_locator: wire.target_locator,
            server_nickname: wire.server_nickname,
            join_password: wire.join_password.or(wire.first_join_secret),
            registration_policy_revision: wire.registration_policy_revision,
            registration_answers: wire.registration_answers,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceJoinTarget {
    PersonalDevice,
    Server,
}

impl WorkspaceJoinTarget {
    #[must_use]
    pub const fn matches(self, kind: WorkspaceEntryKind) -> bool {
        matches!(
            (self, kind),
            (Self::PersonalDevice, WorkspaceEntryKind::TrustedDevice)
                | (Self::Server, WorkspaceEntryKind::Server)
        )
    }

    #[must_use]
    pub const fn matches_invitation(self, invitation: &WorkspaceInvitation) -> bool {
        matches!(
            (self, invitation),
            (
                Self::PersonalDevice,
                WorkspaceInvitation::TrustedDevice { .. }
                    | WorkspaceInvitation::PersonalDeviceLink { .. }
            ) | (Self::Server, WorkspaceInvitation::Server { .. })
        )
    }
}

impl WorkspaceJoinRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_secret_text("invitation_code", &self.invitation_code, 256 * 1024)?;
        if let Some(locator) = &self.target_locator {
            parse_workspace_target_locator(locator)?;
        }
        if let Some(nickname) = &self.server_nickname {
            validate_visible("server_nickname", nickname, 128)?;
        }
        if let Some(password) = &self.join_password {
            validate_secret_text(
                "join_password",
                password,
                REMOTE_REGISTRATION_SECRET_MAX_CHARS,
            )?;
        }
        match self.target {
            WorkspaceJoinTarget::PersonalDevice => {
                if self.registration_policy_revision.is_some()
                    || !self.registration_answers.is_empty()
                {
                    return Err(ContractValidationError::new(
                        "registration_answers",
                        "are only valid for a server join",
                    ));
                }
            }
            WorkspaceJoinTarget::Server => {
                if self.registration_policy_revision == Some(0) {
                    return Err(ContractValidationError::new(
                        "registration_policy_revision",
                        "must be non-zero when present",
                    ));
                }
                let mut previous = None;
                for answer in &self.registration_answers {
                    answer.validate()?;
                    if previous.is_some_and(|value: &String| value >= &answer.field_id) {
                        return Err(ContractValidationError::new(
                            "registration_answers",
                            "must be sorted and unique",
                        ));
                    }
                    previous = Some(&answer.field_id);
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceServerJoinPrepareRequest {
    pub invitation_code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_locator: Option<String>,
}

impl WorkspaceServerJoinPrepareRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_secret_text("invitation_code", &self.invitation_code, 256 * 1024)?;
        if let Some(locator) = &self.target_locator {
            parse_workspace_target_locator(locator)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceServerJoinPrepareResult {
    pub server_id: String,
    pub workspace_id: String,
    pub display_name: String,
    pub registration_policy: ServerRegistrationPolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceJoinStatus {
    Connected,
    PendingApproval,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceJoinResult {
    pub schema_version: u16,
    pub status: WorkspaceJoinStatus,
    pub workspace: WorkspaceEntry,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceReconnectRequest {
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_locator: Option<String>,
}

impl WorkspaceReconnectRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        if let Some(locator) = &self.target_locator {
            parse_workspace_target_locator(locator)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTargetLocatorGetRequest {
    pub workspace_id: String,
}

impl WorkspaceTargetLocatorGetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTargetLocatorSetRequest {
    pub workspace_id: String,
    pub expected_locator_binding_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_locator_revision: u64,
    /// None is an explicit clear, unlike the optional address in a reconnect.
    pub target_locator: Option<String>,
}

impl WorkspaceTargetLocatorSetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        if self.expected_locator_binding_id.len() != 64 || !self.expected_locator_binding_id.bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
            return Err(ContractValidationError::new("expected_locator_binding_id", "must be a native locator binding identifier"));
        }
        if let Some(locator) = &self.target_locator {
            parse_workspace_target_locator(locator)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTargetLocatorResult {
    pub workspace_id: String,
    pub locator_binding_id: String,
    pub target_locator: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub locator_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceForgetRequest {
    pub workspace_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceLocalAliasSetRequest {
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_alias: Option<String>,
}

impl WorkspaceLocalAliasSetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        if let Some(alias) = &self.local_alias {
            validate_visible("local_alias", alias, 128)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalHostingSetRequest {
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalJoinPasswordSetRequest {
    pub join_password: String,
}

impl PersonalJoinPasswordSetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_secret_text(
            "join_password",
            &self.join_password,
            REMOTE_REGISTRATION_SECRET_MAX_CHARS,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalJoinPasswordDisableRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerControlSnapshotRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalWorkspaceNameSetRequest {
    pub display_name: String,
}

impl PersonalWorkspaceNameSetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_visible("display_name", &self.display_name, 128)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerProfileSetRequest {
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_description: Option<String>,
}

impl ServerProfileSetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_visible("display_name", &self.display_name, 128)?;
        if let Some(description) = &self.public_description {
            validate_visible("public_description", description, 512)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerListenerStatus {
    pub desired_enabled: bool,
    pub enabled: bool,
    pub state: InterconnectListenerState,
    pub recovery_state: ServerListenerRecoveryState,
    pub connection_capacity: u16,
    pub active_connections: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub rejected_connections: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub worker_spawn_failures: u64,
    pub listen_addresses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPendingApplicationSummary {
    pub application_id: String,
    pub display_name: String,
    pub device_name: String,
    pub answers: Vec<ServerPendingApplicationAnswerSummary>,
    pub status: ServerRegistrationApplicationStatus,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub submitted_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPendingApplicationAnswerSummary {
    pub field_id: String,
    pub title: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerMemberDeviceSummary {
    pub device_id: String,
    pub device_name: String,
    pub status: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_interaction_at_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerMemberSummary {
    pub member_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub business_account_id: Option<String>,
    pub display_name: String,
    #[serde(default)]
    pub admin_note: String,
    #[serde(default)]
    pub profile_answers: Vec<ServerRegistrationAnswer>,
    pub role: ServerMemberRole,
    pub primary_role_id: String,
    pub status: ServerMemberStatus,
    pub devices: Vec<ServerMemberDeviceSummary>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_interaction_at_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerMemberProfileSetRequest {
    pub member_id: String,
    pub display_name: String,
    pub admin_note: String,
    pub answers: Vec<ServerRegistrationAnswer>,
}

impl ServerMemberProfileSetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("member_id", &self.member_id)?;
        validate_visible("display_name", self.display_name.trim(), 128)?;
        if self.admin_note.chars().count() > 2_000
            || self
                .admin_note
                .chars()
                .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
        {
            return Err(ContractValidationError::new(
                "admin_note",
                "must be bounded text",
            ));
        }
        if self.answers.len() > crate::SERVER_REGISTRATION_MAX_FIELDS {
            return Err(ContractValidationError::new("answers", "too many fields"));
        }
        let mut seen = std::collections::BTreeSet::new();
        for answer in &self.answers {
            answer.validate()?;
            if !seen.insert(&answer.field_id) {
                return Err(ContractValidationError::new("answers", "duplicate field"));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerControlSnapshot {
    pub schema_version: u16,
    pub server_supported: bool,
    pub initialized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invitation_code: Option<String>,
    pub join_password_configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_policy: Option<ServerRegistrationPolicy>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub policy_generation: u64,
    pub roles: Vec<ServerRoleDefinition>,
    pub listener: ServerListenerStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdi_server_exposed: Option<bool>,
    pub pending_applications: Vec<ServerPendingApplicationSummary>,
    pub members: Vec<ServerMemberSummary>,
    pub content: Vec<ServerContentAvailability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<ServerHealthSnapshot>,
    #[serde(default)]
    pub stale: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_reason_code: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub refreshed_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerContentAvailability {
    pub content_id: String,
    pub display_name: String,
    pub kind: ServerContentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module_kind: Option<WorkspaceFixedModuleKind>,
    pub source_availability: WorkspacePageAvailability,
    pub enabled: bool,
    pub allowed_role_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerContentKind {
    Module,
    Component,
    Channel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerContentAvailabilitySetRequest {
    pub content_id: String,
    pub enabled: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_policy_generation: u64,
    pub allowed_role_ids: Vec<String>,
}

impl ServerContentAvailabilitySetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("content_id", &self.content_id)?;
        if self.expected_policy_generation == 0 {
            return Err(ContractValidationError::new(
                "expected_policy_generation",
                "must be non-zero for server content",
            ));
        }
        validate_sorted_role_ids(&self.allowed_role_ids)?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerApplicationReviewRequest {
    pub application_id: String,
    pub approve: bool,
    #[serde(default = "default_member_role_id")]
    pub primary_role_id: String,
}

impl ServerApplicationReviewRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lowercase_hex_id("application_id", &self.application_id, 32)?;
        validate_role_id("primary_role_id", &self.primary_role_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerMemberRoleSetRequest {
    pub member_id: String,
    pub primary_role_id: String,
}

impl ServerMemberRoleSetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lowercase_hex_id("member_id", &self.member_id, 32)?;
        validate_role_id("primary_role_id", &self.primary_role_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerRegistrationPolicySetRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub password_required: bool,
    pub fields: Vec<ServerRegistrationFieldDefinition>,
}

impl ServerRegistrationPolicySetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.expected_revision == 0 {
            return Err(ContractValidationError::new(
                "expected_revision",
                "must be non-zero",
            ));
        }
        crate::server_registration::validate_registration_fields(&self.fields)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerRolesSetRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_policy_generation: u64,
    pub roles: Vec<ServerRoleDefinition>,
}

impl ServerRolesSetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.expected_policy_generation == 0 {
            return Err(ContractValidationError::new(
                "expected_policy_generation",
                "must be non-zero",
            ));
        }
        crate::server_policy::validate_roles(&self.roles)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerMemberStatusSetRequest {
    pub member_id: String,
    pub status: ServerMemberStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerMemberDeviceRevokeRequest {
    pub member_id: String,
    pub device_id: String,
}

impl ServerMemberDeviceRevokeRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lowercase_hex_id("member_id", &self.member_id, 32)?;
        validate_lowercase_hex_id("device_id", &self.device_id, 32)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerListenerEnabledSetRequest {
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPdiExposureSetRequest {
    pub workspace_id: String,
    pub exposed: bool,
}

impl ServerPdiExposureSetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lowercase_hex_id("workspace_id", &self.workspace_id, 32)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPdiExposureStatus {
    pub workspace_id: String,
    pub exposed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerListenerCapacitySetRequest {
    pub capacity: u16,
}

impl ServerListenerCapacitySetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if !(SERVER_LISTENER_MIN_CAPACITY..=SERVER_LISTENER_MAX_CAPACITY).contains(&self.capacity) {
            return Err(ContractValidationError::new("capacity", "must be between 1 and 128"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ServerJoinPasswordSetRequest {
    pub join_password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerJoinPasswordSetRequestWire {
    #[serde(default)]
    join_password: Option<String>,
    #[serde(default)]
    entry_secret: Option<String>,
}

impl<'de> Deserialize<'de> for ServerJoinPasswordSetRequest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = ServerJoinPasswordSetRequestWire::deserialize(deserializer)?;
        if wire.join_password.is_some() && wire.entry_secret.is_some() {
            return Err(serde::de::Error::custom(
                "join_password and entry_secret cannot both be provided",
            ));
        }
        let join_password = wire
            .join_password
            .or(wire.entry_secret)
            .ok_or_else(|| serde::de::Error::missing_field("join_password"))?;
        Ok(Self { join_password })
    }
}

impl ServerJoinPasswordSetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_secret_text(
            "join_password",
            &self.join_password,
            REMOTE_REGISTRATION_SECRET_MAX_CHARS,
        )
    }
}

pub type ServerEntrySecretSetRequest = ServerJoinPasswordSetRequest;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerJoinPasswordDisableRequest {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum WindowsFirewallServiceScope {
    PersonalDevice,
    Server,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WindowsFirewallStatusRequest {
    pub service_scope: WindowsFirewallServiceScope,
    #[serde(default)]
    pub refresh: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WindowsFirewallRuleState {
    pub enabled: bool,
    pub managed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WindowsFirewallStatus {
    pub schema_version: u16,
    pub supported: bool,
    pub can_manage: bool,
    pub requires_elevation: bool,
    pub service_scope: WindowsFirewallServiceScope,
    pub inbound: WindowsFirewallRuleState,
    pub outbound: WindowsFirewallRuleState,
    /// Outbound policy is process-wide and therefore shared by both service
    /// scopes. Inbound rules are always scoped to exactly one listener port.
    pub outbound_shared: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WindowsFirewallServiceEnabledSetRequest {
    pub service_scope: WindowsFirewallServiceScope,
    pub enabled: bool,
}

fn default_member_role_id() -> String {
    crate::SERVER_ROLE_MEMBER_ID.to_owned()
}

fn validate_role_id(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 64
        || !value.is_ascii()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return Err(ContractValidationError::new(
            field,
            "must contain a stable lowercase role identifier",
        ));
    }
    Ok(())
}

fn validate_sorted_role_ids(values: &[String]) -> Result<(), ContractValidationError> {
    if values.is_empty() || values.len() > 32 {
        return Err(ContractValidationError::new(
            "allowed_role_ids",
            "must contain a bounded non-empty role list",
        ));
    }
    let mut previous = None;
    for value in values {
        validate_role_id("allowed_role_ids", value)?;
        if previous.is_some_and(|item: &String| item >= value) {
            return Err(ContractValidationError::new(
                "allowed_role_ids",
                "must be sorted and unique",
            ));
        }
        previous = Some(value);
    }
    Ok(())
}

fn validate_visible(
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), ContractValidationError> {
    let count = value.chars().count();
    if count == 0 || count > max_chars || value.chars().any(char::is_control) {
        return Err(ContractValidationError::new(
            field,
            "must contain bounded visible text",
        ));
    }
    Ok(())
}

fn validate_secret_text(
    field: &'static str,
    value: &str,
    max_bytes: usize,
) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > max_bytes
        || value.chars().any(|character| character == '\0')
    {
        return Err(ContractValidationError::new(
            field,
            "must contain bounded secret text",
        ));
    }
    Ok(())
}

fn validate_lowercase_hex_id(
    field: &'static str,
    value: &str,
    expected_length: usize,
) -> Result<(), ContractValidationError> {
    if value.len() != expected_length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(ContractValidationError::new(
            field,
            "must be fixed-length lowercase hexadecimal",
        ));
    }
    Ok(())
}

fn validate_interconnect_ports(
    personal_device_port: u16,
    circle_server_port: u16,
) -> Result<(), ContractValidationError> {
    if personal_device_port < INTERCONNECT_MIN_CONFIGURABLE_PORT {
        return Err(ContractValidationError::new(
            "personal_device_port",
            "must be within the configurable port range",
        ));
    }
    if circle_server_port < INTERCONNECT_MIN_CONFIGURABLE_PORT {
        return Err(ContractValidationError::new(
            "circle_server_port",
            "must be within the configurable port range",
        ));
    }
    if personal_device_port == circle_server_port {
        return Err(ContractValidationError::new(
            "circle_server_port",
            "must not conflict with the personal-device port",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_pdi_exposure_request_is_bound_to_one_canonical_server_workspace() {
        for exposed in [false, true] {
            let request = ServerPdiExposureSetRequest { workspace_id: "a".repeat(32), exposed };
            request.validate().expect("canonical server workspace");
            assert_eq!(serde_json::from_value::<ServerPdiExposureSetRequest>(serde_json::to_value(&request).unwrap()).unwrap(), request);
        }
        for workspace_id in ["", "local-personal", &"A".repeat(32), &"a".repeat(31)] {
            assert!(ServerPdiExposureSetRequest { workspace_id: workspace_id.to_owned(), exposed: true }.validate().is_err());
        }
        assert!(serde_json::from_value::<ServerPdiExposureSetRequest>(serde_json::json!({
            "workspace_id": "a".repeat(32), "exposed": true, "owner": true
        })).is_err());
    }

    #[test]
    fn server_pdi_exposure_unknown_is_distinct_from_explicit_off() {
        let legacy = serde_json::json!({
            "schema_version": 1, "server_supported": true, "initialized": true,
            "join_password_configured": false, "policy_generation": 1, "roles": [],
            "listener": {"desired_enabled": false, "enabled": false, "state": "stopped",
                "recovery_state": "not_requested", "listen_addresses": [],
                "connection_capacity": 32, "active_connections": 0,
                "rejected_connections": 0, "worker_spawn_failures": 0},
            "pending_applications": [], "members": [], "content": [], "refreshed_at_unix_ms": 1
        });
        let snapshot: ServerControlSnapshot = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(snapshot.pdi_server_exposed, None);
        for value in [serde_json::Value::Null, serde_json::json!(false), serde_json::json!(true)] {
            let mut current = legacy.clone();
            current["pdi_server_exposed"] = value.clone();
            let snapshot: ServerControlSnapshot = serde_json::from_value(current).unwrap();
            assert_eq!(snapshot.pdi_server_exposed, value.as_bool());
        }
    }

    #[test]
    fn member_public_business_id_is_additive_and_never_replaces_internal_member_ref() {
        let old = serde_json::json!({"member_id":"4".repeat(32),"display_name":"Legacy member",
            "role":"member","primary_role_id":"member","status":"active","devices":[]});
        let mut summary: ServerMemberSummary = serde_json::from_value(old).expect("old snapshot");
        assert_eq!(summary.business_account_id, None);
        assert!(serde_json::to_value(&summary).unwrap().get("business_account_id").is_none());
        summary.business_account_id = Some("6".repeat(64));
        let new = serde_json::to_value(&summary).unwrap();
        assert_eq!(new["member_id"], "4".repeat(32));
        assert_eq!(new["business_account_id"], "6".repeat(64));
        assert_eq!(serde_json::from_value::<ServerMemberSummary>(new).unwrap(), summary);
    }

    #[test]
    fn member_profile_accepts_generic_answers_and_bounds_private_notes() {
        let mut request = ServerMemberProfileSetRequest {
            member_id: "member-01".to_owned(),
            display_name: "Owner".to_owned(),
            admin_note: "Private\nmanagement note".to_owned(),
            answers: vec![ServerRegistrationAnswer {
                field_id: "department".to_owned(),
                value: "Research".to_owned(),
            }],
        };
        request.validate().expect("valid member profile");
        request.answers.push(request.answers[0].clone());
        assert!(request.validate().is_err());
        request.answers.pop();
        request.admin_note = "x".repeat(2001);
        assert!(request.validate().is_err());
        request.admin_note.clear();
        request.display_name = "   ".to_owned();
        assert!(request.validate().is_err());
    }

    #[test]
    fn join_password_and_nickname_are_bounded_separately() {
        let request = WorkspaceJoinRequest {
            target: WorkspaceJoinTarget::Server,
            invitation_code: "yichen-invite-v1.example".into(),
            target_locator: None,
            server_nickname: Some("Home laptop".into()),
            join_password: Some("shared password".into()),
            registration_policy_revision: None,
            registration_answers: Vec::new(),
        };
        request.validate().expect("valid join request");
        let mut invalid = request;
        invalid.server_nickname = Some("\0".into());
        assert!(invalid.validate().is_err());

        let mut oversized_password = WorkspaceJoinRequest {
            target: WorkspaceJoinTarget::Server,
            invitation_code: "yichen-invite-v1.example".into(),
            target_locator: None,
            server_nickname: Some("Home laptop".into()),
            join_password: Some("x".repeat(REMOTE_REGISTRATION_SECRET_MAX_CHARS)),
            registration_policy_revision: None,
            registration_answers: Vec::new(),
        };
        oversized_password
            .validate()
            .expect("256-character join password");
        oversized_password.join_password =
            Some("x".repeat(REMOTE_REGISTRATION_SECRET_MAX_CHARS + 1));
        assert!(oversized_password.validate().is_err());

        assert!(
            PersonalJoinPasswordSetRequest {
                join_password: "x".repeat(REMOTE_REGISTRATION_SECRET_MAX_CHARS + 1),
            }
            .validate()
            .is_err()
        );
        assert!(
            ServerJoinPasswordSetRequest {
                join_password: "x".repeat(REMOTE_REGISTRATION_SECRET_MAX_CHARS + 1),
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn legacy_join_and_server_password_fields_deserialize_without_ambiguous_duplicates() {
        let legacy = serde_json::from_value::<WorkspaceJoinRequest>(serde_json::json!({
            "invitation_code": "yichen-invite-v1.example",
            "server_nickname": "Home laptop",
            "first_join_secret": "legacy password"
        }))
        .expect("legacy join request");
        assert_eq!(legacy.target, WorkspaceJoinTarget::Server);
        assert_eq!(legacy.join_password.as_deref(), Some("legacy password"));
        assert_eq!(legacy.target_locator, None);

        let legacy = serde_json::from_value::<ServerJoinPasswordSetRequest>(
            serde_json::json!({"entry_secret": "legacy password"}),
        )
        .expect("legacy server password request");
        assert_eq!(legacy.join_password, "legacy password");

        assert!(
            serde_json::from_value::<ServerJoinPasswordSetRequest>(serde_json::json!({
                "join_password": "new",
                "entry_secret": "legacy"
            }))
            .is_err()
        );
    }

    #[test]
    fn target_locator_survives_custom_join_wire_and_old_requests_have_no_override() {
        let request: WorkspaceJoinRequest = serde_json::from_value(serde_json::json!({
            "target": "personal_device", "invitation_code": "signed-invitation",
            "target_locator": "https://ddns.example:443"
        })).unwrap();
        request.validate().unwrap();
        assert_eq!(request.target_locator.as_deref(), Some("https://ddns.example:443"));
        let roundtrip: WorkspaceJoinRequest = serde_json::from_value(serde_json::to_value(&request).unwrap()).unwrap();
        assert_eq!(roundtrip, request);
        let prepare: WorkspaceServerJoinPrepareRequest = serde_json::from_value(serde_json::json!({
            "invitation_code": "signed-invitation"
        })).unwrap();
        assert_eq!(prepare.target_locator, None);
        let reconnect: WorkspaceReconnectRequest = serde_json::from_value(serde_json::json!({
            "workspace_id": "known-workspace"
        })).unwrap();
        assert_eq!(reconnect.target_locator, None);
        let mut forbidden = request;
        forbidden.target_locator = Some("https://127.0.0.1:443".into());
        assert!(forbidden.validate().is_err());
        assert!(serde_json::from_value::<WorkspaceJoinRequest>(serde_json::json!({
            "target": "personal_device", "invitation_code": "x", "target_locator": "https://ddns.example:443", "unexpected": true
        })).is_err());
    }

    #[test]
    fn firewall_switch_controls_a_complete_service_scope() {
        let request = WindowsFirewallServiceEnabledSetRequest {
            service_scope: WindowsFirewallServiceScope::PersonalDevice,
            enabled: true,
        };
        assert_eq!(
            request.service_scope,
            WindowsFirewallServiceScope::PersonalDevice
        );
        assert!(request.enabled);
    }

    #[test]
    fn firewall_status_refresh_is_explicit_and_defaults_to_cached() {
        let cached = serde_json::from_value::<WindowsFirewallStatusRequest>(serde_json::json!({
            "service_scope": "server"
        }))
        .expect("legacy cached status request");
        assert!(!cached.refresh);

        let refreshed = serde_json::from_value::<WindowsFirewallStatusRequest>(serde_json::json!({
            "service_scope": "server",
            "refresh": true
        }))
        .expect("manual refresh request");
        assert!(refreshed.refresh);
    }

    #[test]
    fn device_revocation_binds_two_canonical_ids() {
        let request = ServerMemberDeviceRevokeRequest {
            member_id: "11".repeat(16),
            device_id: "aa".repeat(16),
        };
        request.validate().expect("valid revocation request");

        let mut invalid = request;
        invalid.device_id = "AA".repeat(16);
        assert_eq!(
            invalid.validate().expect_err("uppercase id").field(),
            "device_id"
        );
    }

    #[test]
    fn network_ports_are_distinct_and_outside_the_system_range() {
        let request = InterconnectNetworkSettingsUpdateRequest {
            expected_revision: 1,
            personal_device_port: INTERCONNECT_DEFAULT_PERSONAL_PORT,
            circle_server_port: INTERCONNECT_DEFAULT_SERVER_PORT,
            listen_scope: None,
        };
        request.validate().expect("valid network ports");
        let legacy = serde_json::to_value(&request).expect("legacy request encoding");
        assert!(legacy.get("listen_scope").is_none());
        assert_eq!(serde_json::from_value::<InterconnectNetworkSettingsUpdateRequest>(legacy).unwrap(), request);
        let loopback = InterconnectNetworkSettingsUpdateRequest {
            listen_scope: Some(InterconnectListenScope::LoopbackOnly),
            ..request.clone()
        };
        assert_eq!(serde_json::to_value(&loopback).unwrap()["listen_scope"], "loopback_only");

        let mut conflicting = request.clone();
        conflicting.circle_server_port = conflicting.personal_device_port;
        assert_eq!(
            conflicting.validate().expect_err("port conflict").field(),
            "circle_server_port"
        );

        let mut reserved = request;
        reserved.personal_device_port = INTERCONNECT_MIN_CONFIGURABLE_PORT - 1;
        assert_eq!(
            reserved.validate().expect_err("reserved port").field(),
            "personal_device_port"
        );
    }

    #[test]
    fn server_listener_capacity_contract_has_an_explicit_thread_safety_bound() {
        for capacity in [SERVER_LISTENER_MIN_CAPACITY, SERVER_LISTENER_DEFAULT_CAPACITY, SERVER_LISTENER_MAX_CAPACITY] {
            ServerListenerCapacitySetRequest { capacity }.validate().expect("within implementation bound");
        }
        for capacity in [0, SERVER_LISTENER_MAX_CAPACITY + 1, u16::MAX] {
            assert_eq!(ServerListenerCapacitySetRequest { capacity }.validate().expect_err("outside implementation bound").field(), "capacity");
        }
        assert!(serde_json::from_value::<ServerListenerCapacitySetRequest>(serde_json::json!({"capacity": 32.5})).is_err());
        assert!(serde_json::from_value::<ServerListenerCapacitySetRequest>(serde_json::json!({"capacity": 32, "personal_capacity": 128})).is_err());
    }

    #[test]
    fn server_content_controls_are_role_scoped_and_have_no_personal_target() {
        let request = ServerContentAvailabilitySetRequest {
            content_id: "module.journal".to_owned(),
            enabled: true,
            expected_policy_generation: 2,
            allowed_role_ids: vec![
                crate::SERVER_ROLE_ADMINISTRATOR_ID.to_owned(),
                crate::SERVER_ROLE_MEMBER_ID.to_owned(),
            ],
        };
        request.validate().expect("role-scoped server content");
        let value = serde_json::to_value(&request).expect("serialize request");
        assert!(value.get("target").is_none());

        let mut legacy = value;
        legacy["target"] = serde_json::Value::String("personal_device".to_owned());
        assert!(serde_json::from_value::<ServerContentAvailabilitySetRequest>(legacy).is_err());
    }
}
