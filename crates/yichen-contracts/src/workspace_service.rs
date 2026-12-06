use serde::{Deserialize, Serialize};

use crate::ContractValidationError;
use crate::validation::validate_identifier;

pub const WORKSPACE_SERVICE_SCHEMA_VERSION: u16 = 1;
pub const WORKSPACE_SERVICE_MAX_ROLES: usize = 16;
pub const WORKSPACE_SERVICE_MAX_DESCRIPTION_CHARS: usize = 512;
pub const WORKSPACE_SERVICE_LAUNCH_TICKET_TTL_MS: u64 = 300_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceServiceScheme {
    Http,
    Https,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceServiceHealthState {
    Unknown,
    Available,
    Unreachable,
    Disabled,
    Degraded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspacePublishedService {
    pub schema_version: u16,
    pub service_id: String,
    pub workspace_id: String,
    pub display_name: String,
    pub short_code: String,
    pub description: String,
    pub scheme: WorkspaceServiceScheme,
    pub upstream_host: String,
    pub upstream_port: u16,
    pub upstream_base_path: String,
    pub enabled: bool,
    pub allowed_role_ids: Vec<String>,
    pub health_state: WorkspaceServiceHealthState,
    pub updated_at_unix_ms: u64,
}

impl WorkspacePublishedService {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != WORKSPACE_SERVICE_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        validate_identifier("service_id", &self.service_id)?;
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_visible("display_name", &self.display_name, 128)?;
        validate_short_code(&self.short_code)?;
        validate_visible(
            "description",
            &self.description,
            WORKSPACE_SERVICE_MAX_DESCRIPTION_CHARS,
        )?;
        validate_upstream_host(&self.upstream_host)?;
        if self.upstream_port == 0 {
            return Err(ContractValidationError::new(
                "upstream_port",
                "must not be zero",
            ));
        }
        validate_base_path(&self.upstream_base_path)?;
        validate_role_ids(&self.allowed_role_ids)?;
        if self.updated_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "updated_at_unix_ms",
                "must not be zero",
            ));
        }
        Ok(())
    }

    #[must_use]
    pub fn directory_entry(&self) -> WorkspaceServiceDirectoryEntry {
        WorkspaceServiceDirectoryEntry {
            service_id: self.service_id.clone(),
            workspace_id: self.workspace_id.clone(),
            display_name: self.display_name.clone(),
            short_code: self.short_code.clone(),
            description: self.description.clone(),
            enabled: self.enabled,
            allowed_role_ids: self.allowed_role_ids.clone(),
            health_state: self.health_state,
            updated_at_unix_ms: self.updated_at_unix_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceServiceDirectoryEntry {
    pub service_id: String,
    pub workspace_id: String,
    pub display_name: String,
    pub short_code: String,
    pub description: String,
    pub enabled: bool,
    pub allowed_role_ids: Vec<String>,
    pub health_state: WorkspaceServiceHealthState,
    pub updated_at_unix_ms: u64,
}

impl WorkspaceServiceDirectoryEntry {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("service_id", &self.service_id)?;
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_visible("display_name", &self.display_name, 128)?;
        validate_short_code(&self.short_code)?;
        validate_visible(
            "description",
            &self.description,
            WORKSPACE_SERVICE_MAX_DESCRIPTION_CHARS,
        )?;
        validate_role_ids(&self.allowed_role_ids)?;
        if self.updated_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "updated_at_unix_ms",
                "must not be zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceServicePublishRequest {
    pub service_id: String,
    pub workspace_id: String,
    pub actor_person_id: String,
    pub actor_device_id: String,
    pub expected_policy_generation: u64,
    pub display_name: String,
    pub short_code: String,
    pub description: String,
    pub scheme: WorkspaceServiceScheme,
    pub upstream_host: String,
    pub upstream_port: u16,
    pub upstream_base_path: String,
    pub enabled: bool,
    pub allowed_role_ids: Vec<String>,
    pub updated_at_unix_ms: u64,
}

impl WorkspaceServicePublishRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("service_id", &self.service_id)?;
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_identifier("actor_person_id", &self.actor_person_id)?;
        validate_identifier("actor_device_id", &self.actor_device_id)?;
        if self.expected_policy_generation == 0 {
            return Err(ContractValidationError::new(
                "expected_policy_generation",
                "must not be zero",
            ));
        }
        let service = WorkspacePublishedService {
            schema_version: WORKSPACE_SERVICE_SCHEMA_VERSION,
            service_id: self.service_id.clone(),
            workspace_id: self.workspace_id.clone(),
            display_name: self.display_name.clone(),
            short_code: self.short_code.clone(),
            description: self.description.clone(),
            scheme: self.scheme,
            upstream_host: self.upstream_host.clone(),
            upstream_port: self.upstream_port,
            upstream_base_path: self.upstream_base_path.clone(),
            enabled: self.enabled,
            allowed_role_ids: self.allowed_role_ids.clone(),
            health_state: WorkspaceServiceHealthState::Unknown,
            updated_at_unix_ms: self.updated_at_unix_ms,
        };
        service.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceServiceDirectoryRequest {
    pub workspace_id: String,
    pub session_id: String,
    pub member_id: String,
}

impl WorkspaceServiceDirectoryRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_identifier("session_id", &self.session_id)?;
        validate_identifier("member_id", &self.member_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceServiceLaunchRequest {
    pub workspace_id: String,
    pub session_id: String,
    pub member_id: String,
    pub service_id: String,
    pub requested_at_unix_ms: u64,
}

impl WorkspaceServiceLaunchRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_identifier("session_id", &self.session_id)?;
        validate_identifier("member_id", &self.member_id)?;
        validate_identifier("service_id", &self.service_id)?;
        if self.requested_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "requested_at_unix_ms",
                "must not be zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceServiceLaunchTicket {
    pub schema_version: u16,
    pub workspace_id: String,
    pub service_id: String,
    pub display_name: String,
    pub short_code: String,
    pub relay_route_id: String,
    pub local_entry_path: String,
    pub expires_at_unix_ms: u64,
}

impl WorkspaceServiceLaunchTicket {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != WORKSPACE_SERVICE_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_identifier("service_id", &self.service_id)?;
        validate_visible("display_name", &self.display_name, 128)?;
        validate_short_code(&self.short_code)?;
        validate_identifier("relay_route_id", &self.relay_route_id)?;
        validate_local_entry_path(&self.local_entry_path)?;
        if self.expires_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "expires_at_unix_ms",
                "must not be zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceServiceDirectory {
    pub schema_version: u16,
    pub workspace_id: String,
    pub services: Vec<WorkspaceServiceDirectoryEntry>,
}

impl WorkspaceServiceDirectory {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != WORKSPACE_SERVICE_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        validate_identifier("workspace_id", &self.workspace_id)?;
        for service in &self.services {
            service.validate()?;
            if service.workspace_id != self.workspace_id {
                return Err(ContractValidationError::new(
                    "services",
                    "must belong to the requested workspace",
                ));
            }
        }
        Ok(())
    }
}

fn validate_short_code(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty() || value.len() > 32 {
        return Err(ContractValidationError::new(
            "short_code",
            "must contain 1 to 32 characters",
        ));
    }
    if !value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(ContractValidationError::new(
            "short_code",
            "must be ASCII letters numbers dash or underscore",
        ));
    }
    Ok(())
}

fn validate_upstream_host(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty() || value.len() > 255 {
        return Err(ContractValidationError::new(
            "upstream_host",
            "must contain 1 to 255 characters",
        ));
    }
    if !value.is_ascii()
        || value.chars().any(char::is_whitespace)
        || value.contains('/')
        || value.contains('@')
        || value.contains(':')
    {
        return Err(ContractValidationError::new(
            "upstream_host",
            "must be a host without scheme credentials path or port",
        ));
    }
    let lower = value.to_ascii_lowercase();
    if lower == "169.254.169.254" || lower == "0.0.0.0" {
        return Err(ContractValidationError::new(
            "upstream_host",
            "is not allowed",
        ));
    }
    Ok(())
}

fn validate_base_path(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty() || value.len() > 256 || !value.starts_with('/') {
        return Err(ContractValidationError::new(
            "upstream_base_path",
            "must be a bounded absolute path",
        ));
    }
    if !value.is_ascii()
        || value.chars().any(char::is_whitespace)
        || value.contains('?')
        || value.contains('#')
    {
        return Err(ContractValidationError::new(
            "upstream_base_path",
            "must not contain query fragment or whitespace",
        ));
    }
    Ok(())
}

fn validate_local_entry_path(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 256
        || !value.starts_with("/workspace/")
        || !value.contains("/service/")
    {
        return Err(ContractValidationError::new(
            "local_entry_path",
            "must be a bounded service gateway path",
        ));
    }
    if !value.is_ascii()
        || value.chars().any(char::is_whitespace)
        || value.contains('?')
        || value.contains('#')
        || value.contains("://")
    {
        return Err(ContractValidationError::new(
            "local_entry_path",
            "must not contain host query fragment or whitespace",
        ));
    }
    Ok(())
}

fn validate_role_ids(values: &[String]) -> Result<(), ContractValidationError> {
    if values.is_empty() || values.len() > WORKSPACE_SERVICE_MAX_ROLES {
        return Err(ContractValidationError::new(
            "allowed_role_ids",
            "must contain a bounded non-empty role list",
        ));
    }
    let mut previous: Option<&str> = None;
    for value in values {
        validate_role_id(value)?;
        if previous.is_some_and(|previous| previous >= value.as_str()) {
            return Err(ContractValidationError::new(
                "allowed_role_ids",
                "must be unique and sorted",
            ));
        }
        previous = Some(value);
    }
    Ok(())
}

fn validate_role_id(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return Err(ContractValidationError::new(
            "allowed_role_ids",
            "must contain lowercase role identifiers",
        ));
    }
    Ok(())
}

fn validate_visible(
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), ContractValidationError> {
    if value.is_empty() || value.chars().count() > max_chars {
        return Err(ContractValidationError::new(field, "has invalid length"));
    }
    if value.chars().any(char::is_control) {
        return Err(ContractValidationError::new(
            field,
            "must not contain control characters",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SERVER_ROLE_MEMBER_ID;

    fn valid_service(host: &str) -> WorkspacePublishedService {
        WorkspacePublishedService {
            schema_version: WORKSPACE_SERVICE_SCHEMA_VERSION,
            service_id: "service-01".to_owned(),
            workspace_id: "workspace-01".to_owned(),
            display_name: "SD WebUI".to_owned(),
            short_code: "sd".to_owned(),
            description: "local web service".to_owned(),
            scheme: WorkspaceServiceScheme::Http,
            upstream_host: host.to_owned(),
            upstream_port: 7860,
            upstream_base_path: "/".to_owned(),
            enabled: true,
            allowed_role_ids: vec![SERVER_ROLE_MEMBER_ID.to_owned()],
            health_state: WorkspaceServiceHealthState::Unknown,
            updated_at_unix_ms: 1,
        }
    }

    #[test]
    fn service_shortcuts_are_directory_entries_not_arbitrary_proxy_requests() {
        let service = valid_service("127.0.0.1");
        service.validate().expect("valid service");
        let encoded = serde_json::to_string(&service).expect("json");
        for forbidden in ["cookie", "authorization", "file_path", "download", "upload"] {
            assert!(!encoded.contains(forbidden));
        }
    }

    #[test]
    fn member_directory_entry_does_not_expose_upstream_target() {
        let entry = valid_service("127.0.0.1").directory_entry();
        entry.validate().expect("valid entry");
        let encoded = serde_json::to_string(&entry).expect("json");
        for forbidden in ["upstream_host", "upstream_port", "upstream_base_path"] {
            assert!(!encoded.contains(forbidden));
        }
        assert!(encoded.contains("short_code"));
    }

    #[test]
    fn launch_ticket_uses_local_path_not_upstream_url() {
        let ticket = WorkspaceServiceLaunchTicket {
            schema_version: WORKSPACE_SERVICE_SCHEMA_VERSION,
            workspace_id: "workspace-01".to_owned(),
            service_id: "service-01".to_owned(),
            display_name: "SD WebUI".to_owned(),
            short_code: "sd".to_owned(),
            relay_route_id: "route-01".to_owned(),
            local_entry_path: "/workspace/workspace-01/service/service-01/route/route-01/"
                .to_owned(),
            expires_at_unix_ms: WORKSPACE_SERVICE_LAUNCH_TICKET_TTL_MS,
        };
        ticket.validate().expect("valid ticket");
        let encoded = serde_json::to_string(&ticket).expect("json");
        for forbidden in ["127.0.0.1", "upstream", "://", "cookie", "authorization"] {
            assert!(!encoded.contains(forbidden));
        }
    }

    #[test]
    fn upstream_target_cannot_smuggle_scheme_credentials_or_metadata_host() {
        for host in [
            "http://127.0.0.1",
            "user@example.com",
            "127.0.0.1:7860",
            "169.254.169.254",
            "0.0.0.0",
        ] {
            assert!(valid_service(host).validate().is_err());
        }
    }
}
