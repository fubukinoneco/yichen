use serde::{Deserialize, Serialize};

use crate::ContractValidationError;

pub const SERVER_INITIALIZATION_SCHEMA_VERSION: u16 = 1;
pub const SERVER_INITIALIZATION_MAX_DISPLAY_NAME_CHARS: usize = 128;
pub const SERVER_INITIALIZATION_MAX_CANDIDATE_ADDRESSES: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerInitializationReadinessRequest {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerInitializationReadinessReason {
    AuthenticationRequired,
    CircleServiceUnavailable,
    ServerRootUnavailable,
    /// A primary server directory exists, but one or more committed runtime files are missing.
    /// Initialization must not overwrite or delete it implicitly.
    ServerRootIncomplete,
    /// A primary server directory exists, but its committed public metadata is malformed.
    /// An explicit operator repair is required before initialization can continue.
    ServerRootInvalid,
    AlreadyInitialized,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerInitializationStartStatus {
    NotStarted,
    Initialized,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerInitializationReadiness {
    pub schema_version: u16,
    pub authenticated: bool,
    pub circle_service_available: bool,
    pub server_root_available: bool,
    pub server_workspace_initialized: bool,
    pub can_initialize: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<ServerInitializationReadinessReason>,
}

impl ServerInitializationReadiness {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != SERVER_INITIALIZATION_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        if self.can_initialize
            && (!self.authenticated
                || !self.circle_service_available
                || !self.server_root_available
                || self.server_workspace_initialized
                || self.reason.is_some())
        {
            return Err(ContractValidationError::new(
                "can_initialize",
                "must match authenticated circle-service readiness",
            ));
        }
        if !self.can_initialize && self.reason.is_none() {
            return Err(ContractValidationError::new(
                "reason",
                "is required when initialization is unavailable",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerInitializationStartRequest {
    pub display_name: String,
    pub candidate_addresses: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub requested_at_unix_ms: u64,
    /// Optional only for importing a legacy finite-license policy. New server
    /// initialization should leave this unset so the license remains valid
    /// until the owner explicitly reissues or revokes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub license_expires_at_unix_ms: Option<u64>,
}

impl ServerInitializationStartRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_display_name(&self.display_name)?;
        validate_candidate_addresses(&self.candidate_addresses)?;
        if self.requested_at_unix_ms == 0
            || self
                .license_expires_at_unix_ms
                .is_some_and(|expires_at| expires_at <= self.requested_at_unix_ms)
        {
            return Err(ContractValidationError::new(
                "license_expires_at_unix_ms",
                "must be later than a non-zero request time",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerInitializationStartResult {
    pub schema_version: u16,
    pub status: ServerInitializationStartStatus,
    pub readiness: ServerInitializationReadiness,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license_file_name: Option<String>,
}

impl ServerInitializationStartResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != SERVER_INITIALIZATION_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        self.readiness.validate()?;
        match self.status {
            ServerInitializationStartStatus::NotStarted => {
                if self.server_id.is_some()
                    || self.workspace_id.is_some()
                    || self.license_file_name.is_some()
                {
                    return Err(ContractValidationError::new(
                        "status",
                        "not-started result cannot carry initialized identifiers",
                    ));
                }
            }
            ServerInitializationStartStatus::Initialized => {
                validate_lower_hex_option("server_id", self.server_id.as_deref(), 32)?;
                validate_lower_hex_option("workspace_id", self.workspace_id.as_deref(), 32)?;
                let Some(file_name) = self.license_file_name.as_deref() else {
                    return Err(ContractValidationError::new(
                        "license_file_name",
                        "is required after initialization",
                    ));
                };
                validate_file_name(file_name)?;
            }
        }
        Ok(())
    }
}

fn validate_display_name(value: &str) -> Result<(), ContractValidationError> {
    let chars = value.chars().count();
    if chars == 0
        || chars > SERVER_INITIALIZATION_MAX_DISPLAY_NAME_CHARS
        || value.chars().any(char::is_control)
    {
        return Err(ContractValidationError::new(
            "display_name",
            "must contain bounded visible text",
        ));
    }
    Ok(())
}

fn validate_candidate_addresses(addresses: &[String]) -> Result<(), ContractValidationError> {
    if addresses.is_empty() || addresses.len() > SERVER_INITIALIZATION_MAX_CANDIDATE_ADDRESSES {
        return Err(ContractValidationError::new(
            "candidate_addresses",
            "must contain a bounded non-empty address list",
        ));
    }
    let mut previous = None;
    for address in addresses {
        if address.len() > 512
            || !address.is_ascii()
            || !address.starts_with("https://")
            || address.contains('@')
            || address.contains('#')
            || address.bytes().any(|byte| byte.is_ascii_whitespace())
        {
            return Err(ContractValidationError::new(
                "candidate_addresses",
                "must contain safe HTTPS origins",
            ));
        }
        if previous.is_some_and(|value: &String| value >= address) {
            return Err(ContractValidationError::new(
                "candidate_addresses",
                "must be sorted and unique",
            ));
        }
        previous = Some(address);
    }
    Ok(())
}

fn validate_lower_hex_option(
    field: &'static str,
    value: Option<&str>,
    expected_length: usize,
) -> Result<(), ContractValidationError> {
    let Some(value) = value else {
        return Err(ContractValidationError::new(field, "is required"));
    };
    if value.len() != expected_length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || value.bytes().all(|byte| byte == b'0')
    {
        return Err(ContractValidationError::new(
            field,
            "must contain non-zero lowercase hexadecimal characters",
        ));
    }
    Ok(())
}

fn validate_file_name(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || value.contains('/')
        || value.contains('\\')
        || value.bytes().any(|byte| byte.is_ascii_whitespace())
    {
        return Err(ContractValidationError::new(
            "license_file_name",
            "must be a bounded safe file name",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_is_a_gate_not_a_background_initializer() {
        let locked = ServerInitializationReadiness {
            schema_version: SERVER_INITIALIZATION_SCHEMA_VERSION,
            authenticated: false,
            circle_service_available: false,
            server_root_available: false,
            server_workspace_initialized: false,
            can_initialize: false,
            reason: Some(ServerInitializationReadinessReason::AuthenticationRequired),
        };
        locked.validate().expect("locked readiness");

        let ready = ServerInitializationReadiness {
            schema_version: SERVER_INITIALIZATION_SCHEMA_VERSION,
            authenticated: true,
            circle_service_available: true,
            server_root_available: true,
            server_workspace_initialized: false,
            can_initialize: true,
            reason: None,
        };
        ready.validate().expect("ready readiness");
    }

    #[test]
    fn start_request_keeps_public_addresses_bounded_and_pinned() {
        let request = ServerInitializationStartRequest {
            display_name: "Family workspace".to_owned(),
            candidate_addresses: vec!["https://127.0.0.1:28451".to_owned()],
            requested_at_unix_ms: 1_000,
            license_expires_at_unix_ms: None,
        };
        request.validate().expect("valid request");

        let mut invalid = request.clone();
        invalid.candidate_addresses = vec!["http://127.0.0.1:28451".to_owned()];
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn start_result_is_readiness_plus_public_file_reference_only() {
        let result = ServerInitializationStartResult {
            schema_version: SERVER_INITIALIZATION_SCHEMA_VERSION,
            status: ServerInitializationStartStatus::Initialized,
            readiness: ServerInitializationReadiness {
                schema_version: SERVER_INITIALIZATION_SCHEMA_VERSION,
                authenticated: true,
                circle_service_available: true,
                server_root_available: true,
                server_workspace_initialized: true,
                can_initialize: false,
                reason: Some(ServerInitializationReadinessReason::AlreadyInitialized),
            },
            server_id: Some("1".repeat(32)),
            workspace_id: Some("2".repeat(32)),
            license_file_name: Some("server-license.ysl".to_owned()),
        };
        result.validate().expect("valid result");
        let encoded = serde_json::to_string(&result).expect("json");
        assert!(!encoded.contains("database_key"));
        assert!(!encoded.contains("private"));
        assert!(!encoded.contains("absolute"));
    }
}
