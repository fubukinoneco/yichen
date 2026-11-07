use serde::{Deserialize, Serialize};

use crate::ContractValidationError;

pub const WORKSPACE_CATALOG_SCHEMA_VERSION: u16 = 1;
pub const WORKSPACE_CATALOG_MAX_ITEMS: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceEntryKind {
    LocalPersonal,
    TrustedDevice,
    Server,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceConnectionState {
    Local,
    Disconnected,
    Resolving,
    Connecting,
    Authenticating,
    Connected,
    SessionExpired,
    FingerprintChanged,
    MembershipRequired,
    Blocked,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceCachedRole {
    CoreAdministrator,
    Owner,
    Member,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceConnectionDiagnosticKind {
    InvalidInvitation,
    TargetMismatch,
    NoAddress,
    NameResolutionFailed,
    PortClosed,
    NetworkTimeout,
    NetworkUnavailable,
    TlsRejected,
    PasswordRequired,
    PasswordRejected,
    ApprovalRequired,
    MembershipInvalid,
    AuthenticationRejected,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceConnectionDiagnostic {
    pub kind: WorkspaceConnectionDiagnosticKind,
    pub code: String,
    pub retryable: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub occurred_at_unix_ms: u64,
}

impl WorkspaceConnectionDiagnostic {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.occurred_at_unix_ms == 0
            || self.code.is_empty()
            || self.code.len() > 128
            || !self.code.is_ascii()
            || self.code.bytes().any(|byte| {
                !(byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || byte == b'_'
                    || byte == b'.')
            })
        {
            return Err(ContractValidationError::new(
                "diagnostic",
                "must contain a stable code and non-zero occurrence time",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceListRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceSwitchRequest {
    pub workspace_id: String,
}

impl WorkspaceSwitchRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceEntry {
    pub workspace_id: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_description: Option<String>,
    pub kind: WorkspaceEntryKind,
    pub connection_state: WorkspaceConnectionState,
    pub is_current: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_role: Option<WorkspaceCachedRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_role_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_role_display_name: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_role_at_unix_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_diagnostic: Option<WorkspaceConnectionDiagnostic>,
}

impl WorkspaceEntry {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_visible("display_name", &self.display_name, 128)?;
        if let Some(description) = &self.public_description {
            validate_visible("public_description", description, 512)?;
        }
        if self.kind == WorkspaceEntryKind::LocalPersonal
            && self.connection_state != WorkspaceConnectionState::Local
        {
            return Err(ContractValidationError::new(
                "connection_state",
                "local personal workspace must use local state",
            ));
        }
        if self.kind == WorkspaceEntryKind::Server
            && self.connection_state == WorkspaceConnectionState::Local
        {
            return Err(ContractValidationError::new(
                "connection_state",
                "server workspace must use a remote connection state",
            ));
        }
        if let Some(server_id) = &self.server_id {
            validate_identifier("server_id", server_id)?;
        }
        if let Some(device_id) = &self.device_id {
            validate_identifier("device_id", device_id)?;
        }
        if let Some(alias) = &self.local_alias {
            validate_visible("local_alias", alias, 128)?;
        }
        if self.cached_role.is_some() && self.cached_role_at_unix_ms.is_none()
            || self.cached_role_at_unix_ms.is_some()
                && self.cached_role.is_none()
                && self.cached_role_id.is_none()
        {
            return Err(ContractValidationError::new(
                "cached_role",
                "role and cache timestamp must be present together",
            ));
        }
        if self.cached_role_id.is_some() != self.cached_role_display_name.is_some()
            || (self.cached_role_id.is_some() && self.cached_role_at_unix_ms.is_none())
        {
            return Err(ContractValidationError::new(
                "cached_role_id",
                "role ID, display name, and cache timestamp must be present together",
            ));
        }
        if let Some(role_id) = &self.cached_role_id {
            validate_identifier("cached_role_id", role_id)?;
        }
        if let Some(display_name) = &self.cached_role_display_name {
            validate_visible("cached_role_display_name", display_name, 128)?;
        }
        if self.cached_role_at_unix_ms == Some(0) {
            return Err(ContractValidationError::new(
                "cached_role_at_unix_ms",
                "must be non-zero",
            ));
        }
        if let Some(diagnostic) = &self.last_diagnostic {
            diagnostic.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceListResult {
    pub schema_version: u16,
    pub entries: Vec<WorkspaceEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_workspace_id: Option<String>,
}

impl WorkspaceListResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != WORKSPACE_CATALOG_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        if self.entries.is_empty() || self.entries.len() > WORKSPACE_CATALOG_MAX_ITEMS {
            return Err(ContractValidationError::new(
                "entries",
                "must contain a bounded non-empty workspace list",
            ));
        }
        let mut previous = None;
        let mut current_count = 0;
        for entry in &self.entries {
            entry.validate()?;
            if previous.is_some_and(|value: &String| value >= &entry.workspace_id) {
                return Err(ContractValidationError::new(
                    "entries",
                    "must be sorted by unique workspace_id",
                ));
            }
            if entry.is_current {
                current_count += 1;
            }
            previous = Some(&entry.workspace_id);
        }
        if current_count != 1 {
            return Err(ContractValidationError::new(
                "entries",
                "must contain exactly one current workspace",
            ));
        }
        if let Some(active_workspace_id) = &self.active_workspace_id {
            validate_identifier("active_workspace_id", active_workspace_id)?;
            if !self
                .entries
                .iter()
                .any(|entry| entry.workspace_id == *active_workspace_id && entry.is_current)
            {
                return Err(ContractValidationError::new(
                    "active_workspace_id",
                    "must match the current entry",
                ));
            }
        }
        Ok(())
    }
}

fn validate_visible(
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), ContractValidationError> {
    let chars = value.chars().count();
    if chars == 0 || chars > max_chars || value.chars().any(char::is_control) {
        return Err(ContractValidationError::new(
            field,
            "must contain bounded visible text",
        ));
    }
    Ok(())
}

fn validate_identifier(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || value.bytes().any(|byte| {
            !(byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || byte == b'_'
                || byte == b'-'
                || byte == b'.')
        })
    {
        return Err(ContractValidationError::new(
            field,
            "must contain a stable ASCII identifier",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_list_keeps_local_device_and_server_entries_in_one_shape() {
        let result = WorkspaceListResult {
            schema_version: WORKSPACE_CATALOG_SCHEMA_VERSION,
            active_workspace_id: Some("personal.01".into()),
            entries: vec![
                WorkspaceEntry {
                    workspace_id: "personal.01".into(),
                    display_name: "本机个人工作区".into(),
                    kind: WorkspaceEntryKind::LocalPersonal,
                    connection_state: WorkspaceConnectionState::Local,
                    is_current: true,
                    server_id: None,
                    device_id: Some("device.01".into()),
                    local_alias: None,
                    cached_role: Some(WorkspaceCachedRole::CoreAdministrator),
                    cached_role_id: Some("core_administrator".into()),
                    cached_role_display_name: Some("核心管理员".into()),
                    public_description: None,
                    cached_role_at_unix_ms: Some(1),
                    last_diagnostic: None,
                },
                WorkspaceEntry {
                    workspace_id: "server.family".into(),
                    display_name: "家庭服务器".into(),
                    kind: WorkspaceEntryKind::Server,
                    connection_state: WorkspaceConnectionState::Disconnected,
                    is_current: false,
                    server_id: Some("server.01".into()),
                    device_id: None,
                    local_alias: Some("Family".into()),
                    cached_role: Some(WorkspaceCachedRole::Member),
                    cached_role_id: Some("member".into()),
                    cached_role_display_name: Some("普通用户".into()),
                    public_description: None,
                    cached_role_at_unix_ms: Some(1),
                    last_diagnostic: None,
                },
            ],
        };
        result.validate().expect("valid list");
    }

    #[test]
    fn server_workspace_rejects_local_connection_state() {
        let entry = WorkspaceEntry {
            workspace_id: "server.local".into(),
            display_name: "Local server projection".into(),
            kind: WorkspaceEntryKind::Server,
            connection_state: WorkspaceConnectionState::Local,
            is_current: false,
            server_id: Some("server.01".into()),
            device_id: None,
            local_alias: None,
            cached_role: Some(WorkspaceCachedRole::Owner),
            cached_role_id: Some("owner".into()),
            cached_role_display_name: Some("Owner".into()),
            public_description: None,
            cached_role_at_unix_ms: Some(1),
            last_diagnostic: None,
        };

        assert_eq!(
            entry.validate(),
            Err(ContractValidationError::new(
                "connection_state",
                "server workspace must use a remote connection state",
            ))
        );
    }
}
