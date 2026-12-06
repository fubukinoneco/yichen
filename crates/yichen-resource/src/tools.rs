use std::fmt;
use std::sync::Arc;

use serde_json::{Value, json};
use yichen_contracts::{
    ConfirmationRisk, FilePreview, FilePreviewRequest, ResourceAssociatedFile,
    ResourceBoundaryManifest, ResourceCredential, ResourceLocalFacts, YichenToolConfirmationPolicy,
    YichenToolDefinition, YichenToolExecutionLimits, YichenToolExecutionMode,
    YichenToolIdentityKind, YichenToolPackage, YichenToolSideEffect, YichenToolWorkspaceScope,
};
use yichen_files::{ControlledFileRegistry, FileAccessScope, FileReferenceLifetime, FileService};

use crate::ResourceCredentialService;
use crate::location::ResourceLocationCache;

pub const RESOURCE_ASSOCIATED_PREVIEW_TOOL_ID: &str = "yichen.resource.associated_preview";
pub const RESOURCE_CREDENTIAL_READ_TOOL_ID: &str = "yichen.resource.credential_read";
pub const RESOURCE_FACTS_READ_TOOL_ID: &str = "yichen.resource.facts_read";
pub const RESOURCE_PRIMARY_PREVIEW_TOOL_ID: &str = "yichen.resource.primary_preview";

const PACKAGE_ID: &str = "yichen.resource";
const PROVIDER_MODULE: &str = "module.resource";
const MANUAL_REF: &str = "manual.resource";
const TOOL_REFERENCE_LIFETIME_MS: u64 = 120_000;
const TOOL_PREVIEW_MAX_BYTES: u32 = 196_608;

#[derive(Clone)]
pub struct ResourceToolService {
    registry: Arc<ControlledFileRegistry>,
    locations: Arc<ResourceLocationCache>,
}

impl ResourceToolService {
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

    pub fn credential(
        &self,
        resource_id: u64,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<(ResourceCredential, ResourceBoundaryManifest), ResourceToolError> {
        let location = self.location(resource_id)?;
        let reference = self.reference(
            &location,
            &location.credential_relative_path,
            scope,
            now_unix_ms,
        )?;
        let report = ResourceCredentialService::new(&self.registry)
            .inspect(&reference.reference_id, scope, now_unix_ms)
            .map_err(|_| tool_error(ResourceToolErrorKind::CredentialUnavailable))?;
        let package = report
            .package
            .ok_or_else(|| tool_error(ResourceToolErrorKind::CredentialUnavailable))?;
        Ok((package.credential, package.manifest))
    }

    pub fn facts(&self, resource_id: u64) -> Result<ResourceLocalFacts, ResourceToolError> {
        Ok(self.location(resource_id)?.local_facts)
    }

    pub fn primary_preview(
        &self,
        resource_id: u64,
        max_bytes: u32,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<FilePreview, ResourceToolError> {
        let location = self.location(resource_id)?;
        let reference = self.reference(
            &location,
            &location.primary_relative_path,
            scope,
            now_unix_ms,
        )?;
        self.preview(&reference.reference_id, max_bytes, scope, now_unix_ms)
    }

    pub fn associated_preview(
        &self,
        resource_id: u64,
        association_id: &str,
        max_bytes: u32,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<(ResourceAssociatedFile, FilePreview), ResourceToolError> {
        let location = self.location(resource_id)?;
        let associated = location
            .associated_files
            .get(association_id)
            .ok_or_else(|| tool_error(ResourceToolErrorKind::AssociatedFileUnavailable))?;
        let reference = self.reference(&location, &associated.relative_path, scope, now_unix_ms)?;
        let preview = self.preview(&reference.reference_id, max_bytes, scope, now_unix_ms)?;
        Ok((associated.descriptor.clone(), preview))
    }

    fn location(
        &self,
        resource_id: u64,
    ) -> Result<crate::location::CachedResourceLocation, ResourceToolError> {
        self.locations
            .location_by_resource_id(resource_id)
            .map_err(|_| tool_error(ResourceToolErrorKind::RefreshRequired))
    }

    fn reference(
        &self,
        location: &crate::location::CachedResourceLocation,
        relative_path: &std::path::Path,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<yichen_contracts::FileReference, ResourceToolError> {
        let expires_at_unix_ms = now_unix_ms
            .checked_add(TOOL_REFERENCE_LIFETIME_MS)
            .ok_or_else(|| tool_error(ResourceToolErrorKind::InvalidRequest))?;
        self.registry
            .issue_readonly_descendant(
                &location.root_reference_id,
                scope,
                relative_path,
                FileReferenceLifetime::Session { expires_at_unix_ms },
                now_unix_ms,
            )
            .map_err(|_| tool_error(ResourceToolErrorKind::ReferenceRejected))
    }

    fn preview(
        &self,
        reference_id: &str,
        max_bytes: u32,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<FilePreview, ResourceToolError> {
        FileService::new(&self.registry)
            .preview(
                &FilePreviewRequest {
                    reference_id: reference_id.to_owned(),
                    max_bytes,
                },
                scope,
                now_unix_ms,
            )
            .map_err(|_| tool_error(ResourceToolErrorKind::PreviewUnavailable))
    }
}

#[must_use]
pub fn resource_tool_package() -> YichenToolPackage {
    YichenToolPackage {
        package_id: PACKAGE_ID.to_owned(),
        version: "0.1.0".to_owned(),
        display_name: "YiChen local resources".to_owned(),
        summary: "Read refreshed local resource credentials, file facts, and bounded previews. Does not run Xingshi indexing.".to_owned(),
        manual_ref: MANUAL_REF.to_owned(),
        provider_module: PROVIDER_MODULE.to_owned(),
        tools: vec![
            definition(
                RESOURCE_ASSOCIATED_PREVIEW_TOOL_ID,
                "Preview an associated file",
                "Preview one declared associated file from the refreshed local resource cache.",
                preview_input_schema(true),
                associated_preview_output_schema(),
            ),
            definition(
                RESOURCE_CREDENTIAL_READ_TOOL_ID,
                "Read resource credential",
                "Read validated credential and boundary metadata without resource content.",
                resource_id_input_schema(),
                credential_output_schema(),
            ),
            definition(
                RESOURCE_FACTS_READ_TOOL_ID,
                "Read local resource facts",
                "Read deterministic operating-system file facts captured by explicit refresh.",
                resource_id_input_schema(),
                wrapped_object_schema("facts"),
            ),
            definition(
                RESOURCE_PRIMARY_PREVIEW_TOOL_ID,
                "Preview primary resource entry",
                "Read a bounded preview of the primary local resource entry.",
                preview_input_schema(false),
                wrapped_object_schema("preview"),
            ),
        ],
    }
}

fn definition(
    tool_id: &str,
    display_name: &str,
    summary: &str,
    input_schema: Value,
    output_schema: Value,
) -> YichenToolDefinition {
    YichenToolDefinition {
        tool_id: tool_id.to_owned(),
        package_id: PACKAGE_ID.to_owned(),
        version: "0.1.0".to_owned(),
        display_name: display_name.to_owned(),
        summary: summary.to_owned(),
        input_schema,
        output_schema,
        execution_mode: YichenToolExecutionMode::Immediate,
        side_effect: YichenToolSideEffect::Read,
        risk: ConfirmationRisk::Routine,
        confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
        workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
        identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
        required_permissions: Vec::new(),
        execution_limits: Some(YichenToolExecutionLimits {
            timeout_ms: 10_000,
            max_result_bytes: 1_048_576,
            max_concurrency: 4,
        }),
        manual_ref: MANUAL_REF.to_owned(),
        provider_module: PROVIDER_MODULE.to_owned(),
    }
}

fn resource_id_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"resource_id": {"type": "integer", "minimum": 1}},
        "required": ["resource_id"],
        "additionalProperties": false
    })
}

fn preview_input_schema(associated: bool) -> Value {
    let mut properties = serde_json::Map::from_iter([
        (
            "resource_id".to_owned(),
            json!({"type": "integer", "minimum": 1}),
        ),
        (
            "max_bytes".to_owned(),
            json!({"type": "integer", "minimum": 1, "maximum": TOOL_PREVIEW_MAX_BYTES}),
        ),
    ]);
    let mut required = vec!["resource_id", "max_bytes"];
    if associated {
        properties.insert(
            "association_id".to_owned(),
            json!({"type": "string", "minLength": 1, "maxLength": 128}),
        );
        required.push("association_id");
    }
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false
    })
}

fn wrapped_object_schema(field: &str) -> Value {
    let properties = serde_json::Map::from_iter([(field.to_owned(), json!({"type": "object"}))]);
    json!({
        "type": "object",
        "properties": properties,
        "required": [field],
        "additionalProperties": false
    })
}

fn credential_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "credential": {"type": "object"},
            "manifest": {"type": "object"}
        },
        "required": ["credential", "manifest"],
        "additionalProperties": false
    })
}

fn associated_preview_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "associated_file": {"type": "object"},
            "preview": {"type": "object"}
        },
        "required": ["associated_file", "preview"],
        "additionalProperties": false
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceToolErrorKind {
    InvalidRequest,
    RefreshRequired,
    ReferenceRejected,
    CredentialUnavailable,
    AssociatedFileUnavailable,
    PreviewUnavailable,
}

pub struct ResourceToolError {
    kind: ResourceToolErrorKind,
}

impl ResourceToolError {
    #[must_use]
    pub const fn new(kind: ResourceToolErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> ResourceToolErrorKind {
        self.kind
    }
}

impl fmt::Debug for ResourceToolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResourceToolError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ResourceToolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen resource tool error: {:?}", self.kind)
    }
}

impl std::error::Error for ResourceToolError {}

const fn tool_error(kind: ResourceToolErrorKind) -> ResourceToolError {
    ResourceToolError { kind }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_package_contains_only_bounded_local_read_tools() {
        let package = resource_tool_package();
        package.validate().expect("valid resource tool package");
        assert_eq!(package.package_id, "yichen.resource");
        assert_eq!(package.tools.len(), 4);
        assert!(package.tools.iter().all(|tool| {
            tool.side_effect == YichenToolSideEffect::Read
                && tool.execution_mode == YichenToolExecutionMode::Immediate
                && tool.risk == ConfirmationRisk::Routine
                && tool.workspace_scopes == vec![YichenToolWorkspaceScope::Personal]
                && tool.identity_kinds == vec![YichenToolIdentityKind::FormalDevice]
                && !tool.tool_id.contains("index")
                && !tool.tool_id.contains("knowledge")
        }));
    }
}
