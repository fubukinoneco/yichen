use serde::{Deserialize, Serialize};

use crate::{ContractValidationError, ResourceLocalFacts};

pub const RESOURCE_PARSE_POLICY_VERSION: u16 = 1;
pub const RESOURCE_PARSE_MAX_MEDIA_TYPES: usize = 64;
pub const RESOURCE_PARSE_MAX_FILES: u32 = 4_096;
pub const RESOURCE_PARSE_MAX_SINGLE_FILE_BYTES: u64 = 16 * 1_024 * 1_024;
pub const RESOURCE_PARSE_MAX_TOTAL_READ_BYTES: u64 = 64 * 1_024 * 1_024;
pub const RESOURCE_PARSE_MAX_CHUNK_BYTES: u32 = 32 * 1_024;
pub const RESOURCE_PARSE_MAX_ARTIFACT_BYTES: usize = 1_048_576;
pub const RESOURCE_PARSE_MAX_ARTIFACT_REFS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceParseContentMode {
    Utf8Text,
    ExternalExtractor,
    MetadataOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceParseUnsupportedPolicy {
    MetadataOnly,
    SkipResource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceParseNodePolicy {
    pub policy_version: u16,
    pub content_mode: ResourceParseContentMode,
    pub supported_media_types: Vec<String>,
    pub extractor_capability_id: Option<String>,
    pub unsupported_policy: ResourceParseUnsupportedPolicy,
    pub max_files: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub max_single_file_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub max_total_read_bytes: u64,
    pub read_chunk_bytes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceParsePlanRequest {
    pub graph_id: String,
    pub node_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub credential_revision: u64,
    pub local_facts: ResourceLocalFacts,
    pub index_output_refs: Vec<String>,
    pub policy: ResourceParseNodePolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceParsePlanStatus {
    Ready,
    ReadyLimited,
    MetadataOnly,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceParsePlan {
    pub graph_id: String,
    pub node_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub credential_revision: u64,
    pub status: ResourceParsePlanStatus,
    pub code: String,
    pub primary_media_type: Option<String>,
    pub policy: ResourceParseNodePolicy,
    pub index_output_refs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceParseReadRequest {
    pub session_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub credential_revision: u64,
    pub relative_ref: String,
    pub media_type: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub offset_bytes: u64,
    pub max_bytes: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceParseReadStatus {
    Text,
    EndOfFile,
    UnsupportedMedia,
    FileTooLarge,
    BudgetExhausted,
    Missing,
    InvalidUtf8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceParseReadResult {
    pub status: ResourceParseReadStatus,
    pub code: String,
    pub text: Option<String>,
    pub bytes_read: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub next_offset_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceParseArtifactWriteRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_credential_revision: u64,
    pub artifact_id: String,
    pub relative_ref: String,
    pub display_name: String,
    pub relation_type: String,
    pub media_type: String,
    pub schema_ref: Option<String>,
    pub source_refs: Vec<String>,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceParseArtifactWriteResult {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub credential_revision: u64,
    pub relative_ref: String,
    pub local_facts: ResourceLocalFacts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceTextParseRunRequest {
    pub graph_id: String,
    pub node_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_credential_revision: u64,
    pub artifact_id: String,
    pub artifact_relative_ref: String,
    pub artifact_display_name: String,
    pub policy: ResourceParseNodePolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceTextParseRunResult {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub credential_revision: u64,
    pub artifact_ref: String,
    pub segment_count: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub bytes_read: u64,
}

impl ResourceParseNodePolicy {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.policy_version != RESOURCE_PARSE_POLICY_VERSION
            || self.supported_media_types.len() > RESOURCE_PARSE_MAX_MEDIA_TYPES
            || self
                .supported_media_types
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
        {
            return Err(invalid("resource_parse_policy"));
        }
        for media_type in &self.supported_media_types {
            validate_media_type(media_type)?;
        }
        if self.content_mode == ResourceParseContentMode::MetadataOnly {
            if !self.supported_media_types.is_empty()
                || self.extractor_capability_id.is_some()
                || self.max_files != 0
                || self.max_single_file_bytes != 0
                || self.max_total_read_bytes != 0
                || self.read_chunk_bytes != 0
            {
                return Err(invalid("resource_parse_metadata_policy"));
            }
            return Ok(());
        }
        if self.supported_media_types.is_empty()
            || self.max_files == 0
            || self.max_files > RESOURCE_PARSE_MAX_FILES
            || self.max_single_file_bytes == 0
            || self.max_single_file_bytes > RESOURCE_PARSE_MAX_SINGLE_FILE_BYTES
            || self.max_total_read_bytes == 0
            || self.max_total_read_bytes > RESOURCE_PARSE_MAX_TOTAL_READ_BYTES
            || self.max_single_file_bytes > self.max_total_read_bytes
            || self.read_chunk_bytes == 0
            || self.read_chunk_bytes > RESOURCE_PARSE_MAX_CHUNK_BYTES
        {
            return Err(invalid("resource_parse_budget"));
        }
        match self.content_mode {
            ResourceParseContentMode::Utf8Text => {
                if self.extractor_capability_id.is_some()
                    || self
                        .supported_media_types
                        .iter()
                        .any(|value| !is_direct_text_media(value))
                {
                    return Err(invalid("resource_parse_text_media"));
                }
            }
            ResourceParseContentMode::ExternalExtractor => {
                let capability_id = self
                    .extractor_capability_id
                    .as_deref()
                    .ok_or_else(|| invalid("extractor_capability_id"))?;
                validate_identifier(capability_id)?;
                if !capability_id.contains('.') {
                    return Err(invalid("extractor_capability_id"));
                }
            }
            ResourceParseContentMode::MetadataOnly => unreachable!(),
        }
        Ok(())
    }
}

impl ResourceParsePlanRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(&self.graph_id)?;
        validate_identifier(&self.node_id)?;
        self.local_facts.validate()?;
        self.policy.validate()?;
        validate_refs(&self.index_output_refs)?;
        if self.resource_id == 0
            || self.credential_revision == 0
            || self.local_facts.resource_id != self.resource_id
            || self.local_facts.credential_revision != self.credential_revision
        {
            return Err(invalid("resource_parse_plan_request"));
        }
        Ok(())
    }
}

impl ResourceParsePlan {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(&self.graph_id)?;
        validate_identifier(&self.node_id)?;
        validate_identifier(&self.code)?;
        self.policy.validate()?;
        validate_refs(&self.index_output_refs)?;
        let valid_code = match self.status {
            ResourceParsePlanStatus::Ready => self.code == "resource.parse.ready",
            ResourceParsePlanStatus::ReadyLimited => self.code == "resource.parse.ready_limited",
            ResourceParsePlanStatus::MetadataOnly => matches!(
                self.code.as_str(),
                "resource.parse.metadata_only" | "resource.parse.unsupported_metadata_only"
            ),
            ResourceParsePlanStatus::Skipped => matches!(
                self.code.as_str(),
                "resource.parse.boundary_unavailable" | "resource.parse.unsupported_media"
            ),
        };
        if self.resource_id == 0 || self.credential_revision == 0 || !valid_code {
            return Err(invalid("resource_parse_plan"));
        }
        if let Some(media_type) = &self.primary_media_type {
            validate_media_type(media_type)?;
        }
        Ok(())
    }
}

impl ResourceParseReadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(&self.session_id)?;
        validate_relative_ref(&self.relative_ref)?;
        validate_media_type(&self.media_type)?;
        if self.resource_id == 0
            || self.credential_revision == 0
            || self.max_bytes == 0
            || self.max_bytes > RESOURCE_PARSE_MAX_CHUNK_BYTES
            || self.offset_bytes > RESOURCE_PARSE_MAX_SINGLE_FILE_BYTES
        {
            return Err(invalid("resource_parse_read_request"));
        }
        Ok(())
    }
}

impl ResourceParseReadResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(&self.code)?;
        let expected_code = match self.status {
            ResourceParseReadStatus::Text => "resource.parse.text",
            ResourceParseReadStatus::EndOfFile => "resource.parse.eof",
            ResourceParseReadStatus::UnsupportedMedia => "resource.parse.unsupported_media",
            ResourceParseReadStatus::FileTooLarge => "resource.parse.file_too_large",
            ResourceParseReadStatus::BudgetExhausted => "resource.parse.budget_exhausted",
            ResourceParseReadStatus::Missing => "resource.parse.missing",
            ResourceParseReadStatus::InvalidUtf8 => "resource.parse.invalid_utf8",
        };
        if self.code != expected_code {
            return Err(invalid("resource_parse_read_code"));
        }
        if self.status == ResourceParseReadStatus::Text {
            let text = self
                .text
                .as_ref()
                .ok_or_else(|| invalid("resource_parse_text"))?;
            if text.is_empty()
                || self.bytes_read == 0
                || text.len() != self.bytes_read as usize
                || self.bytes_read > RESOURCE_PARSE_MAX_CHUNK_BYTES
                || self.next_offset_bytes.is_none()
            {
                return Err(invalid("resource_parse_text"));
            }
        } else if self.text.is_some() || self.bytes_read != 0 || self.next_offset_bytes.is_some() {
            return Err(invalid("resource_parse_non_text_result"));
        }
        Ok(())
    }
}

impl ResourceParseArtifactWriteRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(&self.artifact_id)?;
        validate_relative_ref(&self.relative_ref)?;
        validate_media_type(&self.media_type)?;
        validate_text(&self.display_name, 255)?;
        if !self.relation_type.starts_with("xingshi.parse.") {
            return Err(invalid("relation_type"));
        }
        validate_identifier(&self.relation_type)?;
        if let Some(schema_ref) = &self.schema_ref {
            validate_identifier(schema_ref)?;
        }
        validate_refs(&self.source_refs)?;
        if self.resource_id == 0
            || self.expected_credential_revision == 0
            || self.bytes.is_empty()
            || self.bytes.len() > RESOURCE_PARSE_MAX_ARTIFACT_BYTES
            || !is_artifact_media(&self.media_type)
            || std::str::from_utf8(&self.bytes).is_err()
            || self.source_refs.is_empty()
        {
            return Err(invalid("resource_parse_artifact"));
        }
        Ok(())
    }
}

impl ResourceParseArtifactWriteResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_relative_ref(&self.relative_ref)?;
        self.local_facts.validate()?;
        if self.resource_id == 0
            || self.credential_revision == 0
            || self.local_facts.resource_id != self.resource_id
            || self.local_facts.credential_revision != self.credential_revision
        {
            return Err(invalid("resource_parse_artifact_result"));
        }
        Ok(())
    }
}

impl ResourceTextParseRunRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(&self.graph_id)?;
        validate_identifier(&self.node_id)?;
        validate_identifier(&self.artifact_id)?;
        validate_relative_ref(&self.artifact_relative_ref)?;
        validate_text(&self.artifact_display_name, 255)?;
        self.policy.validate()?;
        if self.resource_id == 0
            || self.expected_credential_revision == 0
            || self.policy.content_mode != ResourceParseContentMode::Utf8Text
        {
            return Err(invalid("resource_text_parse_run"));
        }
        Ok(())
    }
}

impl ResourceTextParseRunResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_relative_ref(&self.artifact_ref)?;
        if self.resource_id == 0
            || self.credential_revision == 0
            || self.segment_count == 0
            || self.bytes_read == 0
        {
            return Err(invalid("resource_text_parse_result"));
        }
        Ok(())
    }
}

fn validate_refs(values: &[String]) -> Result<(), ContractValidationError> {
    if values.len() > RESOURCE_PARSE_MAX_ARTIFACT_REFS
        || values.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(invalid("resource_parse_refs"));
    }
    for value in values {
        validate_relative_ref(value)?;
    }
    Ok(())
}

fn is_direct_text_media(value: &str) -> bool {
    value.starts_with("text/")
        || matches!(
            value,
            "application/json" | "application/ld+json" | "application/xml" | "application/x-ndjson"
        )
}

fn is_artifact_media(value: &str) -> bool {
    is_direct_text_media(value)
}

fn validate_media_type(value: &str) -> Result<(), ContractValidationError> {
    let Some((kind, subtype)) = value.split_once('/') else {
        return Err(invalid("media_type"));
    };
    if value.len() > 127
        || kind.is_empty()
        || subtype.is_empty()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'.' | b'+' | b'-'))
    {
        return Err(invalid("media_type"));
    }
    Ok(())
}

fn validate_identifier(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(invalid("identifier"));
    }
    Ok(())
}

fn validate_relative_ref(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 1_024
        || value.starts_with(['/', '\\'])
        || value.contains('\\')
        || value
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(invalid("relative_ref"));
    }
    Ok(())
}

fn validate_text(value: &str, max: usize) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.len() > max || value.chars().any(char::is_control) {
        return Err(invalid("text"));
    }
    Ok(())
}

const fn invalid(field: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, "contains invalid or unbounded parse data")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_llm_reads_accept_only_bounded_text_media() {
        let mut policy = text_policy();
        assert!(policy.validate().is_ok());
        policy.supported_media_types = vec!["application/octet-stream".to_owned()];
        assert!(policy.validate().is_err());
        policy.content_mode = ResourceParseContentMode::ExternalExtractor;
        policy.extractor_capability_id = Some("xsy.extract.binary".to_owned());
        assert!(policy.validate().is_ok());
    }

    #[test]
    fn artifacts_are_new_bounded_textual_container_outputs() {
        let mut request = ResourceParseArtifactWriteRequest {
            resource_id: 1,
            expected_credential_revision: 2,
            artifact_id: "parse-chapter-1".to_owned(),
            relative_ref: "parse/chapter-1.json".to_owned(),
            display_name: "Chapter 1".to_owned(),
            relation_type: "xingshi.parse.chapter".to_owned(),
            media_type: "application/json".to_owned(),
            schema_ref: Some("xingshi.parse.chapter.v1".to_owned()),
            source_refs: vec!["book.txt".to_owned()],
            bytes: b"{}".to_vec(),
        };
        assert!(request.validate().is_ok());
        request.media_type = "application/octet-stream".to_owned();
        assert!(request.validate().is_err());
    }

    fn text_policy() -> ResourceParseNodePolicy {
        ResourceParseNodePolicy {
            policy_version: RESOURCE_PARSE_POLICY_VERSION,
            content_mode: ResourceParseContentMode::Utf8Text,
            supported_media_types: vec!["text/plain".to_owned()],
            extractor_capability_id: None,
            unsupported_policy: ResourceParseUnsupportedPolicy::MetadataOnly,
            max_files: 100,
            max_single_file_bytes: 1_048_576,
            max_total_read_bytes: 4_194_304,
            read_chunk_bytes: 16_384,
        }
    }
}
