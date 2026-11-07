use serde::{Deserialize, Serialize};

use std::collections::BTreeSet;

use crate::ContractValidationError;

pub const SERVER_REGISTRATION_SCHEMA_VERSION: u16 = 1;
pub const SERVER_REGISTRATION_POLICY_SCHEMA_VERSION: u16 = 1;
pub const SERVER_REGISTRATION_MAX_DEVICE_LICENSE_BASE64_BYTES: usize = 96 * 1024;
pub const SERVER_REGISTRATION_MAX_CLIENT_NOTE_CHARS: usize = 512;
pub const SERVER_REGISTRATION_MAX_FIELDS: usize = 32;
pub const SERVER_REGISTRATION_MAX_SHORT_ANSWER_CHARS: usize = 256;
pub const SERVER_REGISTRATION_MAX_LONG_ANSWER_CHARS: usize = 2_000;
pub const SERVER_REGISTRATION_NICKNAME_FIELD_ID: &str = "user_nickname";
pub const SERVER_REGISTRATION_REASON_FIELD_ID: &str = "application_reason";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerRegistrationFieldInputKind {
    ShortText,
    LongText,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerRegistrationFieldDefinition {
    pub field_id: String,
    pub title: String,
    pub description: String,
    pub required: bool,
    pub input_kind: ServerRegistrationFieldInputKind,
    pub sort_order: u16,
}

impl ServerRegistrationFieldDefinition {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_field_id(&self.field_id)?;
        validate_display_name("title", &self.title, 80)?;
        validate_optional_visible("description", &self.description, 512)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerRegistrationAnswer {
    pub field_id: String,
    pub value: String,
}

impl ServerRegistrationAnswer {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_field_id(&self.field_id)?;
        validate_answer_text(&self.value, SERVER_REGISTRATION_MAX_LONG_ANSWER_CHARS)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerRegistrationPolicy {
    pub schema_version: u16,
    pub workspace_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub password_required: bool,
    pub fields: Vec<ServerRegistrationFieldDefinition>,
}

impl ServerRegistrationPolicy {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != SERVER_REGISTRATION_POLICY_SCHEMA_VERSION || self.revision == 0 {
            return Err(ContractValidationError::new(
                "schema_version",
                "or revision is invalid",
            ));
        }
        validate_lower_hex("workspace_id", &self.workspace_id, 32)?;
        validate_registration_fields(&self.fields)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerRegistrationPolicyUpdateRequest {
    pub workspace_id: String,
    pub actor_person_id: String,
    pub actor_device_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub password_required: bool,
    pub fields: Vec<ServerRegistrationFieldDefinition>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ServerRegistrationPolicyUpdateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("workspace_id", &self.workspace_id, 32)?;
        validate_lower_hex("actor_person_id", &self.actor_person_id, 64)?;
        validate_lower_hex("actor_device_id", &self.actor_device_id, 32)?;
        if self.expected_revision == 0 || self.updated_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "expected_revision",
                "and updated_at_unix_ms must be non-zero",
            ));
        }
        validate_registration_fields(&self.fields)
    }
}

#[must_use]
pub fn default_server_registration_fields() -> Vec<ServerRegistrationFieldDefinition> {
    vec![
        ServerRegistrationFieldDefinition {
            field_id: SERVER_REGISTRATION_NICKNAME_FIELD_ID.to_owned(),
            title: "用户昵称：".to_owned(),
            description: "用于服务器内显示的名称".to_owned(),
            required: true,
            input_kind: ServerRegistrationFieldInputKind::ShortText,
            sort_order: 10,
        },
        ServerRegistrationFieldDefinition {
            field_id: SERVER_REGISTRATION_REASON_FIELD_ID.to_owned(),
            title: "申请原因：".to_owned(),
            description: "说明申请加入此服务器的原因".to_owned(),
            required: true,
            input_kind: ServerRegistrationFieldInputKind::LongText,
            sort_order: 20,
        },
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerRegistrationDeviceType {
    Desktop,
    Laptop,
    Phone,
    Tablet,
    Server,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerRegistrationApplicationStatus {
    Submitted,
    PendingReview,
    Approved,
    Rejected,
    Expired,
    Withdrawn,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerRegistrationApplicationClaims {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_name: Option<String>,
    pub schema_version: u16,
    pub application_nonce: String,
    pub server_id: String,
    pub workspace_id: String,
    pub person_id: String,
    pub identity_public_key: String,
    pub display_name: String,
    pub device_id: String,
    pub device_public_key: String,
    pub device_name: String,
    pub device_type: ServerRegistrationDeviceType,
    pub device_license_base64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_note: Option<String>,
    /// Omitted only by legacy clients. New submissions bind the signed
    /// application to the exact form revision returned by the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub registration_policy_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<ServerRegistrationAnswer>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub submitted_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

impl ServerRegistrationApplicationClaims {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(name) = &self.account_name {
            crate::validate_server_account_name(name)?;
        }
        if self.schema_version != SERVER_REGISTRATION_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        validate_lower_hex("application_nonce", &self.application_nonce, 32)?;
        validate_lower_hex("server_id", &self.server_id, 32)?;
        validate_lower_hex("workspace_id", &self.workspace_id, 32)?;
        validate_lower_hex("person_id", &self.person_id, 64)?;
        validate_lower_hex("identity_public_key", &self.identity_public_key, 64)?;
        validate_display_name("display_name", &self.display_name, 128)?;
        validate_lower_hex("device_id", &self.device_id, 32)?;
        validate_lower_hex("device_public_key", &self.device_public_key, 64)?;
        validate_display_name("device_name", &self.device_name, 128)?;
        validate_bounded_base64("device_license_base64", &self.device_license_base64)?;
        if let Some(note) = &self.client_note {
            validate_note(note)?;
        }
        match self.registration_policy_revision {
            Some(0) => {
                return Err(ContractValidationError::new(
                    "registration_policy_revision",
                    "must be non-zero when present",
                ));
            }
            None if !self.answers.is_empty() => {
                return Err(ContractValidationError::new(
                    "answers",
                    "require a registration policy revision",
                ));
            }
            _ => validate_registration_answers(&self.answers)?,
        }
        if self.submitted_at_unix_ms == 0 || self.expires_at_unix_ms <= self.submitted_at_unix_ms {
            return Err(ContractValidationError::new(
                "expires_at_unix_ms",
                "must be later than a non-zero submission time",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerRegistrationApplication {
    pub claims: ServerRegistrationApplicationClaims,
    pub signature: String,
}

impl ServerRegistrationApplication {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.claims.validate()?;
        validate_lower_hex("signature", &self.signature, 128)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerRegistrationSubmissionResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_grant: Option<crate::ServerAccountGrant>,
    pub status: ServerRegistrationApplicationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub retry_after_unix_ms: Option<u64>,
}

impl ServerRegistrationSubmissionResult {
    pub fn accepted(application_id: String) -> Self {
        Self {
            account_grant: None,
            status: ServerRegistrationApplicationStatus::PendingReview,
            application_id: Some(application_id),
            retry_after_unix_ms: None,
        }
    }

    pub const fn limited(retry_after_unix_ms: u64) -> Self {
        Self {
            account_grant: None,
            status: ServerRegistrationApplicationStatus::Submitted,
            application_id: None,
            retry_after_unix_ms: Some(retry_after_unix_ms),
        }
    }
}

fn validate_bounded_base64(
    field: &'static str,
    value: &str,
) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > SERVER_REGISTRATION_MAX_DEVICE_LICENSE_BASE64_BYTES
        || !value.is_ascii()
        || value.bytes().any(|byte| byte.is_ascii_whitespace())
    {
        return Err(ContractValidationError::new(
            field,
            "must contain bounded base64url data",
        ));
    }
    Ok(())
}

fn validate_display_name(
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

fn validate_note(value: &str) -> Result<(), ContractValidationError> {
    if value.chars().count() > SERVER_REGISTRATION_MAX_CLIENT_NOTE_CHARS
        || value.chars().any(char::is_control)
    {
        return Err(ContractValidationError::new(
            "client_note",
            "must contain bounded visible text",
        ));
    }
    Ok(())
}

pub(crate) fn validate_registration_fields(
    fields: &[ServerRegistrationFieldDefinition],
) -> Result<(), ContractValidationError> {
    if fields.is_empty() || fields.len() > SERVER_REGISTRATION_MAX_FIELDS {
        return Err(ContractValidationError::new(
            "fields",
            "must contain a bounded non-empty field list",
        ));
    }
    let mut ids = BTreeSet::new();
    let mut previous = None;
    for field in fields {
        field.validate()?;
        let key = (field.sort_order, field.field_id.as_str());
        if previous.is_some_and(|value| value >= key) || !ids.insert(field.field_id.as_str()) {
            return Err(ContractValidationError::new(
                "fields",
                "must be sorted and contain unique field identifiers",
            ));
        }
        previous = Some(key);
    }
    if !ids.contains(SERVER_REGISTRATION_NICKNAME_FIELD_ID) {
        return Err(ContractValidationError::new(
            "fields",
            "must include the standard user nickname field",
        ));
    }
    Ok(())
}

fn validate_registration_answers(
    answers: &[ServerRegistrationAnswer],
) -> Result<(), ContractValidationError> {
    if answers.len() > SERVER_REGISTRATION_MAX_FIELDS {
        return Err(ContractValidationError::new(
            "answers",
            "must contain a bounded answer list",
        ));
    }
    let mut previous = None;
    for answer in answers {
        answer.validate()?;
        if previous.is_some_and(|value: &String| value >= &answer.field_id) {
            return Err(ContractValidationError::new(
                "answers",
                "must be sorted and unique by field_id",
            ));
        }
        previous = Some(&answer.field_id);
    }
    Ok(())
}

fn validate_field_id(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 64
        || !value.is_ascii()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return Err(ContractValidationError::new(
            "field_id",
            "must contain a stable lowercase identifier",
        ));
    }
    Ok(())
}

fn validate_optional_visible(
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), ContractValidationError> {
    if value.chars().count() > max_chars || value.chars().any(char::is_control) {
        return Err(ContractValidationError::new(
            field,
            "must contain bounded visible text",
        ));
    }
    Ok(())
}

fn validate_answer_text(value: &str, max_chars: usize) -> Result<(), ContractValidationError> {
    if value.chars().count() > max_chars
        || value
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err(ContractValidationError::new(
            "value",
            "must contain bounded text",
        ));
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

    fn claims() -> ServerRegistrationApplicationClaims {
        ServerRegistrationApplicationClaims {
            account_name: None,
            schema_version: SERVER_REGISTRATION_SCHEMA_VERSION,
            application_nonce: "0123456789abcdef0123456789abcdef".into(),
            server_id: "11111111111111111111111111111111".into(),
            workspace_id: "22222222222222222222222222222222".into(),
            person_id: "3333333333333333333333333333333333333333333333333333333333333333".into(),
            identity_public_key: "4444444444444444444444444444444444444444444444444444444444444444"
                .into(),
            display_name: "Alice".into(),
            device_id: "55555555555555555555555555555555".into(),
            device_public_key: "6666666666666666666666666666666666666666666666666666666666666666"
                .into(),
            device_name: "Alice laptop".into(),
            device_type: ServerRegistrationDeviceType::Laptop,
            device_license_base64: "YWJj".into(),
            client_note: Some("invited by owner".into()),
            registration_policy_revision: Some(1),
            answers: vec![ServerRegistrationAnswer {
                field_id: SERVER_REGISTRATION_NICKNAME_FIELD_ID.into(),
                value: "Alice".into(),
            }],
            submitted_at_unix_ms: 1_000,
            expires_at_unix_ms: 2_000,
        }
    }

    #[test]
    fn public_registration_payload_has_no_entry_secret_or_private_material() {
        let application = ServerRegistrationApplication {
            claims: claims(),
            signature: "0123456789abcdef".repeat(8),
        };
        application.validate().expect("valid public application");
        let json = serde_json::to_string(&application).expect("json");
        assert!(!json.contains("entry_secret"));
        assert!(!json.contains("password"));
        assert!(!json.contains("private"));
        assert!(!json.contains("database"));
    }

    #[test]
    fn registration_body_is_bounded_and_expiring() {
        let mut value = claims();
        value.device_license_base64 =
            "a".repeat(SERVER_REGISTRATION_MAX_DEVICE_LICENSE_BASE64_BYTES + 1);
        assert!(value.validate().is_err());
        value = claims();
        value.expires_at_unix_ms = value.submitted_at_unix_ms;
        assert!(value.validate().is_err());
    }

    #[test]
    fn registration_policy_is_versioned_and_has_safe_defaults() {
        let policy = ServerRegistrationPolicy {
            schema_version: SERVER_REGISTRATION_POLICY_SCHEMA_VERSION,
            workspace_id: "2".repeat(32),
            revision: 1,
            password_required: false,
            fields: default_server_registration_fields(),
        };
        policy.validate().expect("default policy");
        assert_eq!(
            policy.fields[0].field_id,
            SERVER_REGISTRATION_NICKNAME_FIELD_ID
        );
        assert_eq!(
            policy.fields[1].field_id,
            SERVER_REGISTRATION_REASON_FIELD_ID
        );
    }
}
