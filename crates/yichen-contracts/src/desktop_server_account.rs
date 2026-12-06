use serde::{Deserialize, Serialize};

use crate::{
    ContractValidationError, RemoteRegistrationSecret, ServerAccountAuthentication,
    ServerAccountManagementRequest, ServerAccountRegistration, WorkspaceInterconnectSnapshot,
    WorkspaceJoinRequest, WorkspaceJoinTarget,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceServerAccountRegisterRequest {
    pub join: WorkspaceJoinRequest,
    pub account: ServerAccountRegistration,
}

impl WorkspaceServerAccountRegisterRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.join.validate()?;
        if self.join.target != WorkspaceJoinTarget::Server {
            return Err(ContractValidationError::new(
                "join.target",
                "must be server",
            ));
        }
        self.account.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceServerAccountLoginRequest {
    pub invitation_code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_locator: Option<String>,
    pub account_name: String,
    #[cfg_attr(feature = "typescript", ts(type = "string"))]
    pub password: RemoteRegistrationSecret,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceServerAccountLoginResult {
    pub workspace_id: String,
    pub snapshot: WorkspaceInterconnectSnapshot,
}

impl WorkspaceServerAccountLoginRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.invitation_code.is_empty() || self.invitation_code.len() > 256 * 1024 {
            return Err(ContractValidationError::new(
                "invitation_code",
                "must be bounded and non-empty",
            ));
        }
        if let Some(locator) = &self.target_locator {
            crate::parse_workspace_target_locator(locator)?;
        }
        ServerAccountAuthentication::Password {
            account_name: self.account_name.clone(),
            password: self.password.clone(),
        }
        .validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceServerAccountManageRequest {
    pub workspace_id: String,
    pub action: ServerAccountManagementRequest,
}

impl WorkspaceServerAccountManageRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id("workspace_id", &self.workspace_id)?;
        self.action.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerAccountPasswordResetRequest {
    pub member_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "string"))]
    pub new_password: RemoteRegistrationSecret,
}

impl ServerAccountPasswordResetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id("member_id", &self.member_id)?;
        crate::validate_server_account_password(&self.new_password)
    }
}

fn validate_id(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.len() != 32
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(ContractValidationError::new(
            field,
            "must be a lowercase hexadecimal identifier",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_login_password_is_redacted_and_never_a_registration_answer() {
        let value = WorkspaceServerAccountLoginRequest {
            invitation_code: "test-invitation".into(),
            target_locator: None,
            account_name: "alice".into(),
            password: RemoteRegistrationSecret::new("test-password-123").unwrap(),
        };
        value.validate().unwrap();
        assert!(!format!("{value:?}").contains("test-password-123"));
        assert!(serde_json::from_str::<WorkspaceServerAccountLoginRequest>(
            r#"{"invitation_code":"x","account_name":"alice","password":"test-password-123","answers":[]}"#
        ).is_err());
    }
}
