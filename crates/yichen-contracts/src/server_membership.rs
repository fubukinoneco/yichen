use serde::{Deserialize, Serialize};

use crate::ContractValidationError;

pub const SERVER_MEMBER_CARD_SCHEMA_VERSION: u16 = 1;
pub const SERVER_MEMBER_CARD_MAX_GROUPS: usize = 16;
pub const SERVER_MEMBER_CARD_MAX_DEVICES: usize = 16;
pub const SERVER_MEMBER_CARD_DEFAULT_GROUP: &str = "all_members";
pub const SERVER_ROLE_CORE_ADMINISTRATOR_ID: &str = "core_administrator";
pub const SERVER_ROLE_ADMINISTRATOR_ID: &str = "administrator";
pub const SERVER_ROLE_MEMBER_ID: &str = "member";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerMemberRole {
    Owner,
    CoreAdministrator,
    Administrator,
    Member,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerMemberStatus {
    Active,
    Suspended,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerMemberDeviceClaim {
    pub device_id: String,
    pub device_public_key: String,
}

impl ServerMemberDeviceClaim {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("device_id", &self.device_id, 32)?;
        validate_lower_hex("device_public_key", &self.device_public_key, 64)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerMemberCardClaims {
    pub schema_version: u16,
    pub server_id: String,
    pub workspace_id: String,
    pub member_id: String,
    pub person_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_authorization: Option<crate::ServerAccountAuthorization>,
    pub role: ServerMemberRole,
    #[serde(
        default = "default_member_role_id",
        skip_serializing_if = "is_default_member_role_id"
    )]
    pub primary_role_id: String,
    pub status: ServerMemberStatus,
    pub group_ids: Vec<String>,
    pub allowed_devices: Vec<ServerMemberDeviceClaim>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub policy_generation: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub issued_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

impl ServerMemberCardClaims {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != SERVER_MEMBER_CARD_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        validate_lower_hex("server_id", &self.server_id, 32)?;
        validate_lower_hex("workspace_id", &self.workspace_id, 32)?;
        validate_lower_hex("member_id", &self.member_id, 32)?;
        validate_lower_hex("person_id", &self.person_id, 64)?;
        if let Some(authorization) = &self.account_authorization {
            authorization.validate()?;
            if self.role == ServerMemberRole::Owner || self.allowed_devices.len() != 1 {
                return Err(ContractValidationError::new("account_authorization", "must describe one non-owner actor device"));
            }
        }
        validate_role_id("primary_role_id", &self.primary_role_id)?;
        if !role_matches_primary_id(self.role, &self.primary_role_id) {
            return Err(ContractValidationError::new(
                "primary_role_id",
                "must match the member role kind",
            ));
        }
        validate_group_ids(&self.group_ids)?;
        if self.allowed_devices.is_empty()
            || self.allowed_devices.len() > SERVER_MEMBER_CARD_MAX_DEVICES
        {
            return Err(ContractValidationError::new(
                "allowed_devices",
                "must contain a bounded non-empty device list",
            ));
        }
        let mut previous_device = None;
        for device in &self.allowed_devices {
            device.validate()?;
            if previous_device.is_some_and(|value: &String| value >= &device.device_id) {
                return Err(ContractValidationError::new(
                    "allowed_devices",
                    "must be sorted and unique",
                ));
            }
            previous_device = Some(&device.device_id);
        }
        if self.policy_generation == 0
            || self.issued_at_unix_ms == 0
            || self.expires_at_unix_ms <= self.issued_at_unix_ms
        {
            return Err(ContractValidationError::new(
                "expires_at_unix_ms",
                "must follow a non-zero issue time and policy generation",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerMemberCard {
    pub claims: ServerMemberCardClaims,
    pub signature: String,
}

impl ServerMemberCard {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.claims.validate()?;
        validate_lower_hex("signature", &self.signature, 128)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerMemberReviewRequest {
    pub application_id: String,
    pub reviewer_person_id: String,
    pub reviewer_device_id: String,
    pub approve: bool,
    #[serde(default = "default_member_role_id")]
    pub primary_role_id: String,
    pub group_ids: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub decided_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub member_card_expires_at_unix_ms: u64,
}

impl ServerMemberReviewRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("application_id", &self.application_id, 32)?;
        validate_lower_hex("reviewer_person_id", &self.reviewer_person_id, 64)?;
        validate_lower_hex("reviewer_device_id", &self.reviewer_device_id, 32)?;
        if self.approve {
            validate_role_id("primary_role_id", &self.primary_role_id)?;
        }
        if self.approve || !self.group_ids.is_empty() {
            validate_group_ids(&self.group_ids)?;
        }
        if self.decided_at_unix_ms == 0
            || (self.approve && self.member_card_expires_at_unix_ms <= self.decided_at_unix_ms)
        {
            return Err(ContractValidationError::new(
                "member_card_expires_at_unix_ms",
                "must follow a non-zero decision time for approvals",
            ));
        }
        Ok(())
    }
}

fn default_member_role_id() -> String {
    SERVER_ROLE_MEMBER_ID.to_owned()
}

fn is_default_member_role_id(value: &String) -> bool {
    value == SERVER_ROLE_MEMBER_ID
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

fn role_matches_primary_id(role: ServerMemberRole, role_id: &str) -> bool {
    match role {
        ServerMemberRole::Owner => role_id == "owner",
        ServerMemberRole::CoreAdministrator => role_id == SERVER_ROLE_CORE_ADMINISTRATOR_ID,
        ServerMemberRole::Administrator => role_id == SERVER_ROLE_ADMINISTRATOR_ID,
        ServerMemberRole::Member => role_id == SERVER_ROLE_MEMBER_ID,
        ServerMemberRole::Custom => !matches!(
            role_id,
            "owner"
                | SERVER_ROLE_CORE_ADMINISTRATOR_ID
                | SERVER_ROLE_ADMINISTRATOR_ID
                | SERVER_ROLE_MEMBER_ID
        ),
    }
}

fn validate_group_ids(group_ids: &[String]) -> Result<(), ContractValidationError> {
    if group_ids.is_empty() || group_ids.len() > SERVER_MEMBER_CARD_MAX_GROUPS {
        return Err(ContractValidationError::new(
            "group_ids",
            "must contain a bounded non-empty group list",
        ));
    }
    let mut previous = None;
    for group_id in group_ids {
        if group_id.is_empty()
            || group_id.len() > 64
            || !group_id.is_ascii()
            || !group_id
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        {
            return Err(ContractValidationError::new(
                "group_ids",
                "must contain stable lowercase group identifiers",
            ));
        }
        if previous.is_some_and(|value: &String| value >= group_id) {
            return Err(ContractValidationError::new(
                "group_ids",
                "must be sorted and unique",
            ));
        }
        previous = Some(group_id);
    }
    Ok(())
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
    use super::*;

    fn claims() -> ServerMemberCardClaims {
        ServerMemberCardClaims {
            schema_version: SERVER_MEMBER_CARD_SCHEMA_VERSION,
            server_id: "11111111111111111111111111111111".into(),
            workspace_id: "22222222222222222222222222222222".into(),
            member_id: "33333333333333333333333333333333".into(),
            person_id: "4444444444444444444444444444444444444444444444444444444444444444".into(),
            account_authorization: None,
            role: ServerMemberRole::Member,
            primary_role_id: SERVER_ROLE_MEMBER_ID.into(),
            status: ServerMemberStatus::Active,
            group_ids: vec![SERVER_MEMBER_CARD_DEFAULT_GROUP.into()],
            allowed_devices: vec![ServerMemberDeviceClaim {
                device_id: "55555555555555555555555555555555".into(),
                device_public_key:
                    "6666666666666666666666666666666666666666666666666666666666666666".into(),
            }],
            policy_generation: 1,
            issued_at_unix_ms: 1_000,
            expires_at_unix_ms: 2_000,
        }
    }

    #[test]
    fn member_card_contains_membership_not_root_identity_material() {
        let card = ServerMemberCard {
            claims: claims(),
            signature: "0123456789abcdef".repeat(8),
        };
        card.validate().expect("valid card");
        let json = serde_json::to_string(&card).expect("json");
        assert!(!json.contains("root"));
        assert!(!json.contains("private"));
        assert!(!json.contains("password"));
        assert!(!json.contains("database"));
    }

    #[test]
    fn groups_and_devices_are_bounded_sorted_lists() {
        let mut value = claims();
        value.group_ids = vec!["z".into(), "a".into()];
        assert!(value.validate().is_err());
        value = claims();
        value.allowed_devices = vec![];
        assert!(value.validate().is_err());
    }
}
