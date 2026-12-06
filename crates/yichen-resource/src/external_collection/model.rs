use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const EXTERNAL_COLLECTION_MAX_OWNER_ID_CHARS: usize = 128;
pub const EXTERNAL_COLLECTION_MAX_REMOTE_ID_CHARS: usize = 2_048;
pub const EXTERNAL_COLLECTION_MAX_URL_CHARS: usize = 2_048;
pub const EXTERNAL_COLLECTION_MAX_DISPLAY_NAME_CHARS: usize = 256;
pub const EXTERNAL_COLLECTION_MAX_ACCOUNT_REF_CHARS: usize = 256;
pub const EXTERNAL_COLLECTION_MAX_SOURCE_FIELDS_BYTES: usize = 65_536;
pub const EXTERNAL_COLLECTION_MAX_MEMBERS_PER_SNAPSHOT: usize = 10_000;
const EXTERNAL_COLLECTION_MAX_JSON_DEPTH: usize = 8;

pub const EXTERNAL_VIDEO_PIPELINE_ID: &str = "external.video";
pub const EXTERNAL_AUDIO_PIPELINE_ID: &str = "external.audio";
pub const EXTERNAL_WEB_PIPELINE_ID: &str = "external.web";

pub const BILIBILI_MODULE_ID: &str = "bilibili";
pub const NETEASE_MUSIC_MODULE_ID: &str = "netease_music";
pub const GENERIC_WEB_MODULE_ID: &str = "generic_web";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalEntryRole {
    Collection,
    Item,
}

impl ExternalEntryRole {
    pub(crate) const fn as_db(self) -> &'static str {
        match self {
            Self::Collection => "collection",
            Self::Item => "item",
        }
    }

    pub(crate) fn from_db(value: &str) -> Result<Self, ExternalCollectionError> {
        match value {
            "collection" => Ok(Self::Collection),
            "item" => Ok(Self::Item),
            _ => Err(ExternalCollectionError::new(
                ExternalCollectionErrorKind::StorageIntegrity,
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalRemoteStatus {
    Active,
    Private,
    Removed,
    AuthRequired,
    Unavailable,
    Unknown,
}

impl ExternalRemoteStatus {
    pub(crate) const fn as_db(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Private => "private",
            Self::Removed => "removed",
            Self::AuthRequired => "auth_required",
            Self::Unavailable => "unavailable",
            Self::Unknown => "unknown",
        }
    }

    pub(crate) fn from_db(value: &str) -> Result<Self, ExternalCollectionError> {
        match value {
            "active" => Ok(Self::Active),
            "private" => Ok(Self::Private),
            "removed" => Ok(Self::Removed),
            "auth_required" => Ok(Self::AuthRequired),
            "unavailable" => Ok(Self::Unavailable),
            "unknown" => Ok(Self::Unknown),
            _ => Err(ExternalCollectionError::new(
                ExternalCollectionErrorKind::StorageIntegrity,
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalUsagePipeline {
    Video,
    Audio,
    Web,
}

impl ExternalUsagePipeline {
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Video => EXTERNAL_VIDEO_PIPELINE_ID,
            Self::Audio => EXTERNAL_AUDIO_PIPELINE_ID,
            Self::Web => EXTERNAL_WEB_PIPELINE_ID,
        }
    }

    pub(crate) fn from_db(value: &str) -> Result<Self, ExternalCollectionError> {
        match value {
            EXTERNAL_VIDEO_PIPELINE_ID => Ok(Self::Video),
            EXTERNAL_AUDIO_PIPELINE_ID => Ok(Self::Audio),
            EXTERNAL_WEB_PIPELINE_ID => Ok(Self::Web),
            _ => Err(ExternalCollectionError::new(
                ExternalCollectionErrorKind::StorageIntegrity,
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalSourceFieldKind {
    Text,
    Integer,
    Boolean,
    Url,
    TextList,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExternalSourceFieldDefinition {
    pub key: &'static str,
    pub display_name: &'static str,
    pub value_kind: ExternalSourceFieldKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExternalIndexRecipePlaceholder {
    pub recipe_id: &'static str,
    pub applies_to_resource_kind: &'static str,
    pub documentation_ref: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalConnectionMethod {
    Get,
    PostJson,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalConnectionAuth {
    None,
    AccountReference,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalConnectionResponseKind {
    Html,
    Json,
    Text,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalConnectionLimits {
    pub timeout_seconds: u32,
    pub max_response_bytes: u32,
    pub max_retries: u8,
}

/// Module-owned connection declaration consumed by the unified network
/// adapter. Modules do not implement HTTP clients or response parsers; they
/// only state how the unified adapter should connect to their platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalConnectionPlan {
    pub method: ExternalConnectionMethod,
    pub auth: ExternalConnectionAuth,
    pub response_kind: ExternalConnectionResponseKind,
    pub limits: ExternalConnectionLimits,
    pub parser_id: &'static str,
    pub documentation_ref: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExternalResourceKindDescriptor {
    pub resource_kind: &'static str,
    pub role: ExternalEntryRole,
    pub usage_pipeline: Option<ExternalUsagePipeline>,
    pub connection_plan: &'static ExternalConnectionPlan,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExternalModuleDescriptor {
    pub module_id: &'static str,
    pub module_version: u32,
    pub display_name: &'static str,
    pub resource_kinds: &'static [ExternalResourceKindDescriptor],
    pub source_fields_version: u32,
    pub source_fields: &'static [ExternalSourceFieldDefinition],
    pub settings_version: u32,
    pub setting_keys: &'static [&'static str],
    pub recipe_placeholders: &'static [ExternalIndexRecipePlaceholder],
    pub documentation_ref: &'static str,
}

#[derive(Clone, PartialEq)]
pub struct ExternalResourceEntry {
    pub external_resource_id: u64,
    pub owner_id: String,
    pub module_id: String,
    pub entry_role: ExternalEntryRole,
    pub module_resource_kind: String,
    pub remote_id: String,
    pub canonical_url: Option<String>,
    pub user_display_name: String,
    pub usage_pipeline: Option<ExternalUsagePipeline>,
    pub account_ref: Option<String>,
    pub remote_status: ExternalRemoteStatus,
    pub source_fields_version: u32,
    pub source_fields: Value,
    pub row_revision: u64,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
    pub last_successful_refresh_at_unix_ms: Option<u64>,
    pub last_confirmed_at_unix_ms: Option<u64>,
}

#[derive(Clone, PartialEq)]
pub struct ExternalCollectEntryRequest {
    pub owner_id: String,
    pub module_id: String,
    pub module_resource_kind: String,
    pub remote_id: String,
    pub canonical_url: Option<String>,
    pub initial_display_name: String,
    pub account_ref: Option<String>,
    pub remote_status: ExternalRemoteStatus,
    pub source_fields_version: u32,
    pub source_fields: Value,
    pub mark_refreshed: bool,
    pub now_unix_ms: u64,
}

#[derive(Clone, PartialEq)]
pub struct ExternalCollectEntryResult {
    pub entry: ExternalResourceEntry,
    pub created: bool,
}

#[derive(Clone, PartialEq)]
pub struct ExternalRefreshEntryRequest {
    pub owner_id: String,
    pub external_resource_id: u64,
    pub expected_revision: u64,
    pub canonical_url: Option<String>,
    pub account_ref: Option<String>,
    pub remote_status: ExternalRemoteStatus,
    pub source_fields_version: u32,
    pub source_fields: Value,
    pub now_unix_ms: u64,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ExternalCollectLinkRequest {
    pub owner_id: String,
    pub raw_url: String,
    pub display_name: String,
    pub account_ref: Option<String>,
    pub now_unix_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExternalEntryListFilter {
    pub module_id: Option<String>,
    pub entry_role: Option<ExternalEntryRole>,
    pub after_external_resource_id: Option<u64>,
    pub limit: usize,
}

#[derive(Clone, PartialEq)]
pub struct ExternalCollectionSnapshotMember {
    pub entry: ExternalCollectEntryRequest,
    pub position: u64,
    pub remote_added_at_unix_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalCollectionSnapshotKind {
    Complete,
    VisibilityLimited,
}

#[derive(Clone, PartialEq)]
pub struct ExternalCollectionSnapshotRequest {
    pub owner_id: String,
    pub collection_external_resource_id: u64,
    pub expected_collection_revision: u64,
    pub members: Vec<ExternalCollectionSnapshotMember>,
    pub snapshot_kind: ExternalCollectionSnapshotKind,
    pub now_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalCollectionSnapshotResult {
    pub collection_external_resource_id: u64,
    pub snapshot_kind: ExternalCollectionSnapshotKind,
    pub member_external_resource_ids: Vec<u64>,
    pub removed_memberships: usize,
}

#[derive(Clone, PartialEq)]
pub struct ExternalCollectionMember {
    pub collection_external_resource_id: u64,
    pub item: ExternalResourceEntry,
    pub position: u64,
    pub remote_added_at_unix_ms: Option<u64>,
    pub last_confirmed_at_unix_ms: u64,
}

#[derive(Clone, PartialEq)]
pub struct ExternalModuleSettingsRecord {
    pub owner_id: String,
    pub module_id: String,
    pub enabled: bool,
    pub settings_version: u32,
    pub settings: Value,
    pub account_ref: Option<String>,
    pub row_revision: u64,
    pub last_error_code: Option<String>,
    pub updated_at_unix_ms: u64,
}

#[derive(Clone, PartialEq)]
pub struct SaveExternalModuleSettingsRequest {
    pub owner_id: String,
    pub module_id: String,
    pub enabled: bool,
    pub settings_version: u32,
    pub settings: Value,
    pub account_ref: Option<String>,
    pub expected_revision: Option<u64>,
    pub now_unix_ms: u64,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ExternalLinkCandidate {
    pub module_id: String,
    pub module_resource_kind: String,
    pub entry_role: ExternalEntryRole,
    pub remote_id: String,
    pub canonical_url: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExternalLaunchIntent {
    Video {
        external_resource_id: u64,
        danmaku_uses_video_timeline: bool,
    },
    Audio {
        external_resource_id: u64,
    },
    Web {
        external_resource_id: u64,
        canonical_url: String,
        create_new_instance: bool,
    },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalPendingIntegration {
    pub pipeline_id: String,
    pub module_id: String,
    pub reason_code: String,
    pub launch_intent: ExternalLaunchIntent,
    pub integration_target: String,
    pub documentation_ref: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalLaunchUnavailable {
    pub reason_code: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "disposition", rename_all = "snake_case")]
pub enum ExternalLaunchPreparation {
    PendingIntegration(ExternalPendingIntegration),
    Unavailable(ExternalLaunchUnavailable),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalCollectionErrorKind {
    InvalidInput,
    ImmutableRemotePayload,
    ModuleUnavailable,
    ResourceKindUnsupported,
    NotFound,
    RevisionConflict,
    ResultTooLarge,
    StorageUnavailable,
    StorageIntegrity,
    NetworkUnavailable,
    NetworkTimeout,
    NetworkResponseInvalid,
    NetworkPolicyViolation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalCollectionError {
    kind: ExternalCollectionErrorKind,
}

impl ExternalCollectionError {
    #[must_use]
    pub const fn new(kind: ExternalCollectionErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> ExternalCollectionErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self.kind {
            ExternalCollectionErrorKind::InvalidInput => "external_collection.invalid_input",
            ExternalCollectionErrorKind::ImmutableRemotePayload => {
                "external_collection.immutable_remote_payload"
            }
            ExternalCollectionErrorKind::ModuleUnavailable => {
                "external_collection.module_unavailable"
            }
            ExternalCollectionErrorKind::ResourceKindUnsupported => {
                "external_collection.resource_kind_unsupported"
            }
            ExternalCollectionErrorKind::NotFound => "external_collection.not_found",
            ExternalCollectionErrorKind::RevisionConflict => {
                "external_collection.revision_conflict"
            }
            ExternalCollectionErrorKind::ResultTooLarge => "external_collection.result_too_large",
            ExternalCollectionErrorKind::StorageUnavailable => {
                "external_collection.storage_unavailable"
            }
            ExternalCollectionErrorKind::StorageIntegrity => {
                "external_collection.storage_integrity"
            }
            ExternalCollectionErrorKind::NetworkUnavailable => {
                "external_collection.network_unavailable"
            }
            ExternalCollectionErrorKind::NetworkTimeout => "external_collection.network_timeout",
            ExternalCollectionErrorKind::NetworkResponseInvalid => {
                "external_collection.network_response_invalid"
            }
            ExternalCollectionErrorKind::NetworkPolicyViolation => {
                "external_collection.network_policy_violation"
            }
        }
    }
}

impl fmt::Display for ExternalCollectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for ExternalCollectionError {}

pub(crate) fn invalid_input() -> ExternalCollectionError {
    ExternalCollectionError::new(ExternalCollectionErrorKind::InvalidInput)
}

pub(crate) fn immutable_remote_payload() -> ExternalCollectionError {
    ExternalCollectionError::new(ExternalCollectionErrorKind::ImmutableRemotePayload)
}

pub(crate) fn validate_text(value: &str, max_chars: usize) -> Result<(), ExternalCollectionError> {
    if value.is_empty()
        || value.trim() != value
        || value.chars().count() > max_chars
        || value.chars().any(char::is_control)
    {
        return Err(invalid_input());
    }
    Ok(())
}

pub(crate) fn validate_optional_text(
    value: Option<&str>,
    max_chars: usize,
) -> Result<(), ExternalCollectionError> {
    match value {
        Some(value) => validate_text(value, max_chars),
        None => Ok(()),
    }
}

pub(crate) fn validate_owner_id(value: &str) -> Result<(), ExternalCollectionError> {
    validate_text(value, EXTERNAL_COLLECTION_MAX_OWNER_ID_CHARS)?;
    if !value.is_ascii() || value.chars().any(char::is_whitespace) {
        return Err(invalid_input());
    }
    Ok(())
}

pub(crate) fn validate_time(value: u64) -> Result<(), ExternalCollectionError> {
    if value == 0 || i64::try_from(value).is_err() {
        return Err(invalid_input());
    }
    Ok(())
}

pub(crate) fn validate_id(value: u64) -> Result<(), ExternalCollectionError> {
    validate_time(value)
}

pub(crate) fn validate_source_fields(value: &Value) -> Result<(), ExternalCollectionError> {
    if !value.is_object()
        || serde_json::to_vec(value)
            .map_err(|_| invalid_input())?
            .len()
            > EXTERNAL_COLLECTION_MAX_SOURCE_FIELDS_BYTES
    {
        return Err(invalid_input());
    }
    validate_json_value(value, 0, false)
}

fn validate_json_value(
    value: &Value,
    depth: usize,
    description_text: bool,
) -> Result<(), ExternalCollectionError> {
    if depth > EXTERNAL_COLLECTION_MAX_JSON_DEPTH {
        return Err(invalid_input());
    }
    match value {
        Value::Object(values) => {
            for (key, child) in values {
                validate_text(key, 128)?;
                if forbidden_dynamic_key(key) {
                    return Err(invalid_input());
                }
                // Only the top-level description is prose; identifiers and URLs stay single-line.
                validate_json_value(child, depth + 1, depth == 0 && key == "description")?;
            }
        }
        Value::Array(values) => {
            for child in values {
                validate_json_value(child, depth + 1, false)?;
            }
        }
        Value::String(value) => {
            if value.chars().count() > EXTERNAL_COLLECTION_MAX_URL_CHARS
                || value.chars().any(|character| {
                    character.is_control()
                        && !(description_text && matches!(character, '\n' | '\r' | '\t'))
                })
            {
                return Err(invalid_input());
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
    Ok(())
}

pub(crate) fn forbidden_dynamic_key(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    let normalized = lower.replace(['-', '.'], "_");
    matches!(
        normalized.as_str(),
        "authorization"
            | "cookie"
            | "cookies"
            | "password"
            | "secret"
            | "token"
            | "access_token"
            | "refresh_token"
            | "id_token"
            | "api_key"
            | "access_key"
            | "private_key"
            | "secret_key"
            | "client_secret"
            | "auth"
            | "bearer"
            | "jwt"
            | "credential"
            | "signature"
            | "signed_url"
            | "temporary_media_url"
            | "request_headers"
            | "headers"
            | "absolute_path"
    ) || [
        "_authorization",
        "_cookie",
        "_cookies",
        "_password",
        "_secret",
        "_token",
        "_access_key",
        "_auth",
        "_bearer",
        "_jwt",
        "_credential",
        "_signature",
        "_signed_url",
        "_temporary_media_url",
        "_request_headers",
        "_headers",
        "_absolute_path",
    ]
    .iter()
    .any(|suffix| normalized.ends_with(suffix))
}

pub(crate) fn checked_u64(value: i64) -> Result<u64, ExternalCollectionError> {
    u64::try_from(value)
        .map_err(|_| ExternalCollectionError::new(ExternalCollectionErrorKind::StorageIntegrity))
}

pub(crate) fn checked_u32(value: i64) -> Result<u32, ExternalCollectionError> {
    u32::try_from(value)
        .map_err(|_| ExternalCollectionError::new(ExternalCollectionErrorKind::StorageIntegrity))
}

pub(crate) fn db_u64(value: u64) -> Result<i64, ExternalCollectionError> {
    i64::try_from(value).map_err(|_| invalid_input())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn source_fields_reject_secrets_without_hashing_normal_fields() {
        assert!(validate_source_fields(&json!({"title": "Example", "duration": 12})).is_ok());
        assert!(validate_source_fields(&json!({"cookie": "secret"})).is_err());
        assert!(validate_source_fields(&json!({"nested": {"access_token": "secret"}})).is_err());
        assert!(validate_source_fields(&json!({"session_cookie": "secret"})).is_err());
        assert!(validate_source_fields(&json!({"api-key": "secret"})).is_err());
    }

    #[test]
    fn source_description_preserves_standard_text_whitespace_only() {
        for description in ["First\nSecond\nThird", "First\r\nSecond", "First\tSecond"] {
            assert!(validate_source_fields(&json!({"description": description})).is_ok());
            for key in ["title", "bvid", "upper", "cover_url", "unknown"] {
                assert!(validate_source_fields(&json!({key: description})).is_err());
            }
            assert!(validate_source_fields(&json!({"nested": {"description": description}})).is_err());
            assert!(validate_source_fields(&json!({"description": [description]})).is_err());
        }
        for code in (0_u8..=31).chain(127..=159).filter(|code| !matches!(code, 9 | 10 | 13)) {
            let description = format!("First{}Second", char::from(code));
            assert!(validate_source_fields(&json!({"description": description})).is_err());
        }
        assert!(validate_source_fields(&json!({"description": "First\nSecond", "cookie": "secret"})).is_err());
        assert!(validate_source_fields(&json!({"description": {"access_token": "secret"}})).is_err());
        assert!(validate_source_fields(&json!({"description": "x".repeat(EXTERNAL_COLLECTION_MAX_URL_CHARS + 1)})).is_err());
    }

    #[test]
    fn source_description_exception_preserves_object_depth_and_byte_limits() {
        assert!(validate_source_fields(&json!("First\nSecond")).is_err());
        let fields: serde_json::Map<String, Value> = (0..40)
            .map(|index| (format!("field_{index}"), json!("x".repeat(2_048))))
            .collect();
        assert!(validate_source_fields(&Value::Object(fields)).is_err());
        let mut nested = json!("text");
        for _ in 0..EXTERNAL_COLLECTION_MAX_JSON_DEPTH {
            nested = json!({"child": nested});
        }
        assert!(validate_source_fields(&nested).is_ok());
        assert!(validate_source_fields(&json!({"child": nested})).is_err());
    }

    #[test]
    fn simple_external_ids_are_positive_database_integers() {
        assert_eq!(db_u64(1), Ok(1));
        assert_eq!(checked_u64(4), Ok(4));
        assert!(db_u64(u64::MAX).is_err());
        assert!(checked_u64(-1).is_err());
    }

    #[test]
    fn immutable_remote_payload_has_a_stable_error_code() {
        assert_eq!(
            immutable_remote_payload().code(),
            "external_collection.immutable_remote_payload"
        );
    }
}
