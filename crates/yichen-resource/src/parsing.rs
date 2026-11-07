use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use yichen_contracts::{
    FileReadRequest, FileReferenceKind, ResourceLocalFactsStatus, ResourceParseContentMode,
    ResourceParseNodePolicy, ResourceParsePlan, ResourceParsePlanRequest, ResourceParsePlanStatus,
    ResourceParseUnsupportedPolicy,
};
use yichen_files::{ControlledFileRegistry, FileAccessScope, FileService};

use crate::{
    ResourceAccessService, ResourceCredentialReadStatus, ResourceCredentialService,
    ResourceLocationCache,
};

pub struct ResourceParsingPlanner;

impl ResourceParsingPlanner {
    pub fn plan(
        request: &ResourceParsePlanRequest,
    ) -> Result<ResourceParsePlan, ResourceParsingError> {
        request
            .validate()
            .map_err(|_| parsing_error(ResourceParsingErrorKind::InvalidRequest))?;
        let media_type = request.local_facts.primary_media_type.clone();
        let (status, code) =
            if request.policy.content_mode == ResourceParseContentMode::MetadataOnly {
                (
                    ResourceParsePlanStatus::MetadataOnly,
                    "resource.parse.metadata_only",
                )
            } else if request.local_facts.status == ResourceLocalFactsStatus::MissingEntries {
                (
                    ResourceParsePlanStatus::Skipped,
                    "resource.parse.boundary_unavailable",
                )
            } else if !media_type.as_ref().is_some_and(|value| {
                request
                    .policy
                    .supported_media_types
                    .binary_search(value)
                    .is_ok()
            }) {
                match request.policy.unsupported_policy {
                    ResourceParseUnsupportedPolicy::MetadataOnly => (
                        ResourceParsePlanStatus::MetadataOnly,
                        "resource.parse.unsupported_metadata_only",
                    ),
                    ResourceParseUnsupportedPolicy::SkipResource => (
                        ResourceParsePlanStatus::Skipped,
                        "resource.parse.unsupported_media",
                    ),
                }
            } else if request.local_facts.status == ResourceLocalFactsStatus::Truncated
                || request.local_facts.file_count > u64::from(request.policy.max_files)
                || request.local_facts.total_size_bytes > request.policy.max_total_read_bytes
            {
                (
                    ResourceParsePlanStatus::ReadyLimited,
                    "resource.parse.ready_limited",
                )
            } else {
                (ResourceParsePlanStatus::Ready, "resource.parse.ready")
            };
        let plan = ResourceParsePlan {
            graph_id: request.graph_id.clone(),
            node_id: request.node_id.clone(),
            resource_id: request.resource_id,
            credential_revision: request.credential_revision,
            status,
            code: code.to_owned(),
            primary_media_type: media_type,
            policy: request.policy.clone(),
            index_output_refs: request.index_output_refs.clone(),
        };
        plan.validate()
            .map_err(|_| parsing_error(ResourceParsingErrorKind::InvalidPlan))?;
        Ok(plan)
    }
}

pub struct ResourceParseBudgetLedger {
    policy: ResourceParseNodePolicy,
    opened_files: BTreeSet<String>,
    consumed_bytes: u64,
}

impl ResourceParseBudgetLedger {
    pub fn new(policy: ResourceParseNodePolicy) -> Result<Self, ResourceParsingError> {
        policy
            .validate()
            .map_err(|_| parsing_error(ResourceParsingErrorKind::InvalidRequest))?;
        if policy.content_mode != ResourceParseContentMode::Utf8Text {
            return Err(parsing_error(ResourceParsingErrorKind::DirectReadDenied));
        }
        Ok(Self {
            policy,
            opened_files: BTreeSet::new(),
            consumed_bytes: 0,
        })
    }

    pub fn authorize_text_chunk(
        &mut self,
        relative_ref: &str,
        media_type: &str,
        file_size_bytes: u64,
        requested_bytes: u32,
    ) -> Result<u32, ResourceParsingError> {
        if relative_ref.is_empty()
            || relative_ref.starts_with(['/', '\\'])
            || relative_ref.contains('\\')
            || relative_ref
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
            || requested_bytes == 0
            || requested_bytes > self.policy.read_chunk_bytes
        {
            return Err(parsing_error(ResourceParsingErrorKind::InvalidRequest));
        }
        if self
            .policy
            .supported_media_types
            .binary_search(&media_type.to_owned())
            .is_err()
        {
            return Err(parsing_error(ResourceParsingErrorKind::UnsupportedMedia));
        }
        if file_size_bytes > self.policy.max_single_file_bytes {
            return Err(parsing_error(ResourceParsingErrorKind::FileTooLarge));
        }
        if !self.opened_files.contains(relative_ref)
            && self.opened_files.len() >= self.policy.max_files as usize
        {
            return Err(parsing_error(ResourceParsingErrorKind::FileBudgetExhausted));
        }
        let remaining = self
            .policy
            .max_total_read_bytes
            .saturating_sub(self.consumed_bytes);
        if remaining == 0 {
            return Err(parsing_error(ResourceParsingErrorKind::ReadBudgetExhausted));
        }
        let permitted = u64::from(requested_bytes).min(remaining) as u32;
        self.opened_files.insert(relative_ref.to_owned());
        self.consumed_bytes = self.consumed_bytes.saturating_add(u64::from(permitted));
        Ok(permitted)
    }

    #[must_use]
    pub const fn consumed_bytes(&self) -> u64 {
        self.consumed_bytes
    }

    #[must_use]
    pub fn opened_file_count(&self) -> usize {
        self.opened_files.len()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceTextChunk {
    pub source_ref: String,
    pub offset_bytes: u64,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceTextSource {
    pub resource_id: u64,
    pub credential_revision: u64,
    pub source_ref: String,
    pub media_type: String,
    pub chunks: Vec<ResourceTextChunk>,
    pub bytes_read: u64,
}

pub struct ResourceTextSourceService {
    registry: Arc<ControlledFileRegistry>,
    locations: Arc<ResourceLocationCache>,
}

impl ResourceTextSourceService {
    #[must_use]
    pub const fn new(
        registry: Arc<ControlledFileRegistry>,
        locations: Arc<ResourceLocationCache>,
    ) -> Self {
        Self {
            registry,
            locations,
        }
    }

    pub fn read_primary(
        &self,
        resource_id: u64,
        expected_credential_revision: u64,
        policy: &ResourceParseNodePolicy,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<ResourceTextSource, ResourceParsingError> {
        if resource_id == 0 || expected_credential_revision == 0 || now_unix_ms == 0 {
            return Err(parsing_error(ResourceParsingErrorKind::InvalidRequest));
        }
        let mut ledger = ResourceParseBudgetLedger::new(policy.clone())?;
        let location = self
            .locations
            .location_by_resource_id(resource_id)
            .map_err(|_| parsing_error(ResourceParsingErrorKind::LocationUnavailable))?;
        if location.local_facts.credential_revision != expected_credential_revision {
            return Err(parsing_error(ResourceParsingErrorKind::RevisionConflict));
        }
        let access = ResourceAccessService::new(&self.registry, &self.locations);
        let credential_reference = access
            .issue_descendant(
                &location,
                &location.credential_relative_path,
                scope,
                now_unix_ms,
            )
            .map_err(|_| parsing_error(ResourceParsingErrorKind::CredentialUnavailable))?;
        let report = ResourceCredentialService::new(&self.registry)
            .inspect(&credential_reference.reference_id, scope, now_unix_ms)
            .map_err(|_| parsing_error(ResourceParsingErrorKind::CredentialUnavailable))?;
        if report.status != ResourceCredentialReadStatus::Valid {
            return Err(parsing_error(
                ResourceParsingErrorKind::CredentialUnavailable,
            ));
        }
        let package = report
            .package
            .ok_or_else(|| parsing_error(ResourceParsingErrorKind::CredentialUnavailable))?;
        if package.credential.credential_revision != expected_credential_revision {
            return Err(parsing_error(ResourceParsingErrorKind::RevisionConflict));
        }
        let media_type = location
            .local_facts
            .primary_media_type
            .clone()
            .ok_or_else(|| parsing_error(ResourceParsingErrorKind::UnsupportedMedia))?;
        let primary_reference = access
            .issue_descendant(
                &location,
                &location.primary_relative_path,
                scope,
                now_unix_ms,
            )
            .map_err(|_| parsing_error(ResourceParsingErrorKind::LocationUnavailable))?;
        let files = FileService::new(&self.registry);
        let metadata = files
            .metadata(&primary_reference.reference_id, scope, now_unix_ms)
            .map_err(|_| parsing_error(ResourceParsingErrorKind::ReadUnavailable))?;
        if metadata.kind != FileReferenceKind::File {
            return Err(parsing_error(ResourceParsingErrorKind::NotTextFile));
        }
        if metadata.size_bytes > policy.max_single_file_bytes {
            return Err(parsing_error(ResourceParsingErrorKind::FileTooLarge));
        }
        if metadata.size_bytes > policy.max_total_read_bytes {
            return Err(parsing_error(ResourceParsingErrorKind::ReadBudgetExhausted));
        }
        let mut bytes = Vec::with_capacity(metadata.size_bytes as usize);
        let mut offset = 0_u64;
        while offset < metadata.size_bytes {
            let requested =
                u64::from(policy.read_chunk_bytes).min(metadata.size_bytes - offset) as u32;
            let permitted = ledger.authorize_text_chunk(
                &package.credential.primary_entry,
                &media_type,
                metadata.size_bytes,
                requested,
            )?;
            let chunk = files
                .read(
                    &FileReadRequest {
                        reference_id: primary_reference.reference_id.clone(),
                        offset,
                        max_bytes: permitted,
                    },
                    scope,
                    now_unix_ms,
                )
                .map_err(|_| parsing_error(ResourceParsingErrorKind::ReadUnavailable))?;
            if chunk.bytes.is_empty() && !chunk.end_of_file {
                return Err(parsing_error(ResourceParsingErrorKind::ReadUnavailable));
            }
            offset = offset.saturating_add(chunk.bytes.len() as u64);
            bytes.extend_from_slice(&chunk.bytes);
            if chunk.end_of_file {
                break;
            }
        }
        if offset != metadata.size_bytes {
            return Err(parsing_error(ResourceParsingErrorKind::ReadUnavailable));
        }
        let text = String::from_utf8(bytes)
            .map_err(|_| parsing_error(ResourceParsingErrorKind::InvalidUtf8))?;
        if text.is_empty() {
            return Err(parsing_error(ResourceParsingErrorKind::EmptyText));
        }
        let chunks = split_utf8_chunks(&package.credential.primary_entry, &text, 4_096);
        Ok(ResourceTextSource {
            resource_id,
            credential_revision: expected_credential_revision,
            source_ref: package.credential.primary_entry,
            media_type,
            chunks,
            bytes_read: offset,
        })
    }
}

fn split_utf8_chunks(source_ref: &str, text: &str, max_bytes: usize) -> Vec<ResourceTextChunk> {
    let mut chunks = Vec::new();
    let mut start = 0_usize;
    while start < text.len() {
        let mut end = (start + max_bytes).min(text.len());
        while end > start && !text.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            break;
        }
        chunks.push(ResourceTextChunk {
            source_ref: source_ref.to_owned(),
            offset_bytes: start as u64,
            text: text[start..end].to_owned(),
        });
        start = end;
    }
    chunks
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceParsingErrorKind {
    InvalidRequest,
    InvalidPlan,
    DirectReadDenied,
    UnsupportedMedia,
    FileTooLarge,
    FileBudgetExhausted,
    ReadBudgetExhausted,
    LocationUnavailable,
    CredentialUnavailable,
    RevisionConflict,
    ReadUnavailable,
    NotTextFile,
    InvalidUtf8,
    EmptyText,
}

pub struct ResourceParsingError {
    kind: ResourceParsingErrorKind,
}

impl ResourceParsingError {
    #[must_use]
    pub const fn kind(&self) -> ResourceParsingErrorKind {
        self.kind
    }
}

impl fmt::Debug for ResourceParsingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResourceParsingError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ResourceParsingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen resource parsing error: {:?}", self.kind)
    }
}

impl std::error::Error for ResourceParsingError {}

const fn parsing_error(kind: ResourceParsingErrorKind) -> ResourceParsingError {
    ResourceParsingError { kind }
}

#[cfg(test)]
mod tests {
    use yichen_contracts::{
        RESOURCE_PARSE_POLICY_VERSION, ResourceFactCount, ResourceLocalFacts,
        ResourceParseUnsupportedPolicy,
    };

    use super::*;

    #[test]
    fn game_binary_becomes_metadata_only_without_a_direct_read() {
        let request = plan_request("application/octet-stream", 8_000_000_000);
        let plan = ResourceParsingPlanner::plan(&request).expect("plan");
        assert_eq!(plan.status, ResourceParsePlanStatus::MetadataOnly);
        assert_eq!(plan.code, "resource.parse.unsupported_metadata_only");
    }

    #[test]
    fn text_reads_stop_at_file_and_total_budgets() {
        let mut policy = text_policy();
        policy.max_total_read_bytes = 20;
        policy.max_single_file_bytes = 20;
        policy.read_chunk_bytes = 16;
        let mut ledger = ResourceParseBudgetLedger::new(policy).expect("ledger");
        assert_eq!(
            ledger
                .authorize_text_chunk("book.txt", "text/plain", 20, 16)
                .expect("first chunk"),
            16
        );
        assert_eq!(
            ledger
                .authorize_text_chunk("book.txt", "text/plain", 20, 16)
                .expect("bounded final chunk"),
            4
        );
        assert_eq!(ledger.consumed_bytes(), 20);
        assert_eq!(
            ledger
                .authorize_text_chunk("book.txt", "text/plain", 20, 1)
                .expect_err("budget exhausted")
                .kind(),
            ResourceParsingErrorKind::ReadBudgetExhausted
        );
    }

    fn plan_request(media_type: &str, total_size_bytes: u64) -> ResourceParsePlanRequest {
        ResourceParsePlanRequest {
            graph_id: "resource_parse_graph".to_owned(),
            node_id: "generic_text_parse".to_owned(),
            resource_id: 1,
            credential_revision: 2,
            local_facts: ResourceLocalFacts {
                resource_id: 1,
                credential_revision: 2,
                primary_file_name: "game.exe".to_owned(),
                primary_extension: Some("exe".to_owned()),
                primary_media_type: Some(media_type.to_owned()),
                file_count: 10_000,
                directory_count: 100,
                total_size_bytes,
                earliest_created_at_unix_ms: Some(1),
                effective_modified_at_unix_ms: Some(2),
                inspected_at_unix_ms: 3,
                extension_counts: vec![ResourceFactCount {
                    value: "exe".to_owned(),
                    count: 1,
                }],
                media_type_counts: vec![ResourceFactCount {
                    value: media_type.to_owned(),
                    count: 1,
                }],
                status: ResourceLocalFactsStatus::Complete,
            },
            index_output_refs: vec!["resource-index.json".to_owned()],
            policy: text_policy(),
        }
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
