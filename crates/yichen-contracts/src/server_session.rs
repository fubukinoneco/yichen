use serde::{Deserialize, Serialize};

use crate::{ContractValidationError, ServerMemberCard};

pub const SERVER_SESSION_SCHEMA_VERSION: u16 = 1;
pub const SERVER_SESSION_DEFAULT_IDLE_TIMEOUT_MS: u64 = 15 * 60 * 1000;
pub const SERVER_SESSION_MAX_ABSOLUTE_MS: u64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerSessionState {
    Active,
    Expired,
    Revoked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerSessionCreateRequest {
    pub schema_version: u16,
    pub server_id: String,
    pub workspace_id: String,
    pub member_card: ServerMemberCard,
    pub challenge_id: String,
}

impl ServerSessionCreateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != SERVER_SESSION_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        validate_lower_hex("server_id", &self.server_id, 32)?;
        validate_lower_hex("workspace_id", &self.workspace_id, 32)?;
        self.member_card.validate()?;
        if self.member_card.claims.server_id != self.server_id
            || self.member_card.claims.workspace_id != self.workspace_id
        {
            return Err(ContractValidationError::new(
                "member_card",
                "must target the requested server workspace",
            ));
        }
        validate_lower_hex("challenge_id", &self.challenge_id, 32)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerSessionEstablished {
    pub session_id: String,
    pub server_id: String,
    pub workspace_id: String,
    pub member_id: String,
    pub person_id: String,
    pub device_id: String,
    pub state: ServerSessionState,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub policy_generation: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub idle_expires_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

impl ServerSessionEstablished {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("session_id", &self.session_id, 32)?;
        validate_lower_hex("server_id", &self.server_id, 32)?;
        validate_lower_hex("workspace_id", &self.workspace_id, 32)?;
        validate_lower_hex("member_id", &self.member_id, 32)?;
        validate_lower_hex("person_id", &self.person_id, 64)?;
        validate_lower_hex("device_id", &self.device_id, 32)?;
        if self.state != ServerSessionState::Active
            || self.policy_generation == 0
            || self.created_at_unix_ms == 0
            || self.idle_expires_at_unix_ms <= self.created_at_unix_ms
            || self.expires_at_unix_ms < self.idle_expires_at_unix_ms
        {
            return Err(ContractValidationError::new(
                "expires_at_unix_ms",
                "must describe a live bounded session",
            ));
        }
        Ok(())
    }
}

fn validate_lower_hex(
    field: &'static str,
    value: &str,
    expected_length: usize,
) -> Result<(), ContractValidationError> {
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

#[cfg(test)]
mod tests {
    use crate::{
        SERVER_MEMBER_CARD_DEFAULT_GROUP, SERVER_MEMBER_CARD_SCHEMA_VERSION,
        ServerMemberCardClaims, ServerMemberDeviceClaim, ServerMemberRole, ServerMemberStatus,
    };

    use super::*;

    fn card() -> ServerMemberCard {
        ServerMemberCard {
            claims: ServerMemberCardClaims {
                schema_version: SERVER_MEMBER_CARD_SCHEMA_VERSION,
                server_id: "11111111111111111111111111111111".into(),
                workspace_id: "22222222222222222222222222222222".into(),
                member_id: "33333333333333333333333333333333".into(),
                person_id: "4444444444444444444444444444444444444444444444444444444444444444"
                    .into(),
                account_authorization: None,
                role: ServerMemberRole::Member,
                primary_role_id: crate::SERVER_ROLE_MEMBER_ID.into(),
                status: ServerMemberStatus::Active,
                group_ids: vec![
                    SERVER_MEMBER_CARD_DEFAULT_GROUP.into(),
                    crate::SERVER_ROLE_MEMBER_ID.into(),
                ],
                allowed_devices: vec![ServerMemberDeviceClaim {
                    device_id: "55555555555555555555555555555555".into(),
                    device_public_key:
                        "6666666666666666666666666666666666666666666666666666666666666666".into(),
                }],
                policy_generation: 1,
                issued_at_unix_ms: 1_000,
                expires_at_unix_ms: 10_000,
            },
            signature: "0123456789abcdef".repeat(8),
        }
    }

    #[test]
    fn session_request_reuses_member_card_but_adds_no_secret_fields() {
        let request = ServerSessionCreateRequest {
            schema_version: SERVER_SESSION_SCHEMA_VERSION,
            server_id: "11111111111111111111111111111111".into(),
            workspace_id: "22222222222222222222222222222222".into(),
            member_card: card(),
            challenge_id: "77777777777777777777777777777777".into(),
        };
        request.validate().expect("valid request");
        let json = serde_json::to_string(&request).expect("json");
        assert!(!json.contains("password"));
        assert!(!json.contains("entry_secret"));
        assert!(!json.contains("private"));
        assert!(!json.contains("database"));
    }
}
