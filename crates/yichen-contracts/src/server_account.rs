use serde::{Deserialize, Serialize};

use crate::{ContractValidationError, RemoteRegistrationSecret};

pub const SERVER_ACCOUNT_MANAGE_ACTION: &str = "server.account.manage";
pub const SERVER_ACCOUNT_MAX_NAME_BYTES: usize = 64;
pub const SERVER_ACCOUNT_MIN_PASSWORD_CHARS: usize = 8;
pub const SERVER_ACCOUNT_MAX_PASSWORD_CHARS: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerAccountRegistration {
    pub account_name: String,
    #[cfg_attr(feature = "typescript", ts(type = "string"))]
    pub password: RemoteRegistrationSecret,
}

impl ServerAccountRegistration {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_server_account_name(&self.account_name)?;
        validate_server_account_password(&self.password)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServerAccountAuthentication {
    Password {
        account_name: String,
        #[cfg_attr(feature = "typescript", ts(type = "string"))]
        password: RemoteRegistrationSecret,
    },
    Refresh {
        member_id: String,
        grant_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "string"))]
        secret: RemoteRegistrationSecret,
    },
}

impl ServerAccountAuthentication {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Password {
                account_name,
                password,
            } => {
                validate_server_account_name(account_name)?;
                validate_server_account_password(password)
            }
            Self::Refresh {
                member_id,
                grant_id,
                secret,
            } => {
                validate_account_hex("member_id", member_id, 32)?;
                validate_account_hex("grant_id", grant_id, 32)?;
                validate_account_hex("secret", secret.expose(), 64)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerAccountAuthorization {
    pub grant_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub credential_generation: u64,
}

impl ServerAccountAuthorization {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_account_hex("grant_id", &self.grant_id, 32)?;
        if self.credential_generation == 0 {
            return Err(ContractValidationError::new(
                "credential_generation",
                "must be non-zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerAccountGrant {
    pub account_name: String,
    pub member_id: String,
    pub grant_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "string"))]
    pub secret: RemoteRegistrationSecret,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub credential_generation: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

impl ServerAccountGrant {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_server_account_name(&self.account_name)?;
        validate_account_hex("member_id", &self.member_id, 32)?;
        validate_account_hex("grant_id", &self.grant_id, 32)?;
        validate_account_hex("secret", self.secret.expose(), 64)?;
        if self.credential_generation == 0 || self.expires_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "credential_generation",
                "and expiry must be non-zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServerAccountManagementRequest {
    ChangePassword {
        #[cfg_attr(feature = "typescript", ts(type = "string"))]
        current_password: RemoteRegistrationSecret,
        #[cfg_attr(feature = "typescript", ts(type = "string"))]
        new_password: RemoteRegistrationSecret,
    },
    Logout {
        all_devices: bool,
    },
}

impl ServerAccountManagementRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Self::ChangePassword {
            current_password,
            new_password,
        } = self
        {
            validate_server_account_password(current_password)?;
            validate_server_account_password(new_password)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerAccountManagementResult {
    pub member_id: String,
    pub login_required: bool,
}

pub fn validate_server_account_name(value: &str) -> Result<(), ContractValidationError> {
    if !(3..=SERVER_ACCOUNT_MAX_NAME_BYTES).contains(&value.len())
        || !value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-' | b'.')
        })
    {
        return Err(ContractValidationError::new(
            "account_name",
            "must contain 3-64 lowercase ASCII account characters",
        ));
    }
    Ok(())
}

pub fn validate_server_account_password(
    value: &RemoteRegistrationSecret,
) -> Result<(), ContractValidationError> {
    let text = value.expose();
    if !(SERVER_ACCOUNT_MIN_PASSWORD_CHARS..=SERVER_ACCOUNT_MAX_PASSWORD_CHARS)
        .contains(&text.chars().count())
        || text.trim().is_empty()
        || text.chars().any(char::is_control)
    {
        return Err(ContractValidationError::new(
            "password",
            "must contain 8-128 visible characters",
        ));
    }
    Ok(())
}

fn validate_account_hex(
    field: &'static str,
    value: &str,
    length: usize,
) -> Result<(), ContractValidationError> {
    if value.len() != length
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_credentials_have_bounded_separate_fields_and_redacted_debug() {
        let value = ServerAccountRegistration {
            account_name: "wuqifan".into(),
            password: RemoteRegistrationSecret::new("test-password-123").unwrap(),
        };
        value.validate().unwrap();
        assert!(!format!("{value:?}").contains("test-password-123"));
        assert!(validate_server_account_name("吴起凡").is_err());
        assert!(validate_server_account_name("Alice").is_err());
        assert!(
            validate_server_account_password(&RemoteRegistrationSecret::new("short").unwrap())
                .is_err()
        );
    }

    #[test]
    fn refresh_is_a_device_grant_not_a_member_identifier_password() {
        let auth = ServerAccountAuthentication::Refresh {
            member_id: "1".repeat(32),
            grant_id: "2".repeat(32),
            secret: RemoteRegistrationSecret::new("3".repeat(64)).unwrap(),
        };
        auth.validate().unwrap();
        assert!(!format!("{auth:?}").contains(&"3".repeat(64)));
        assert!(serde_json::from_str::<ServerAccountAuthentication>(r#"{"kind":"refresh","member_id":"1","grant_id":"2","secret":"3","device_override":"4"}"#).is_err());
    }
}
