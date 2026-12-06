use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum IdentityAuthPhase {
    Locked,
    BackupConfirmationRequired,
    Authenticated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum IdentitySetupState {
    FirstRegistrationRequired,
    Ready,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum IdentityAuthSessionKind {
    FormalDevice,
}

#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct IdentityAuthStatusRequest {}

#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct IdentityLogoutRequest {}

#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct IdentityBackupConfirmRequest {}

#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct IdentityCreateRequest {
    pub account_name: String,
    pub display_name: String,
    pub device_name: String,
    pub passphrase: String,
}

#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct IdentityImportRequest {
    pub source_package_path: String,
    pub account_name: String,
    pub device_name: String,
    pub passphrase: String,
}

#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct IdentityLoginRequest {
    pub account_name: String,
    pub passphrase: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct IdentityDefaultReference {
    pub person_id: String,
    pub account_name: String,
    pub display_name: String,
    pub package_path: String,
    pub device_name: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct IdentityAuthStatus {
    pub phase: IdentityAuthPhase,
    pub setup_state: IdentitySetupState,
    pub identity_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_identity: Option<IdentityDefaultReference>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub identities: Vec<IdentityDefaultReference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_kind: Option<IdentityAuthSessionKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personal_workspace_id: Option<String>,
}

impl IdentityAuthStatus {
    #[must_use]
    pub fn locked(
        setup_state: IdentitySetupState,
        identity_count: u32,
        default_identity: Option<IdentityDefaultReference>,
    ) -> Self {
        Self {
            phase: IdentityAuthPhase::Locked,
            setup_state,
            identity_count,
            default_identity,
            identities: Vec::new(),
            session_kind: None,
            person_id: None,
            display_name: None,
            device_id: None,
            personal_workspace_id: None,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct IdentityAuthResult {
    pub status: IdentityAuthStatus,
    pub device_created: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_location: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_status_contains_no_identity_fields() {
        let status =
            IdentityAuthStatus::locked(IdentitySetupState::FirstRegistrationRequired, 0, None);
        assert_eq!(status.phase, IdentityAuthPhase::Locked);
        assert_eq!(
            status.setup_state,
            IdentitySetupState::FirstRegistrationRequired
        );
        assert_eq!(status.identity_count, 0);
        assert!(status.default_identity.is_none());
        assert!(status.identities.is_empty());
        assert!(status.session_kind.is_none());
        assert!(status.person_id.is_none());
        assert!(status.display_name.is_none());
        assert!(status.device_id.is_none());
        assert!(status.personal_workspace_id.is_none());
    }
}
