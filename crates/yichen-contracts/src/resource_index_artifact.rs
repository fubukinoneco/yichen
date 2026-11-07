use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::ContractValidationError;

pub const RESOURCE_INDEX_ARTIFACT_SCHEMA_ID: &str = "yichen.resource_index_artifact";
pub const RESOURCE_INDEX_ARTIFACT_SCHEMA_VERSION: u16 = 1;
pub const RESOURCE_INDEX_ARTIFACT_MAX_BODY_BYTES: usize = 65_536;
pub const RESOURCE_INDEX_ARTIFACT_MAX_COUNT: usize = 32;
pub const RESOURCE_INDEX_ARTIFACT_REFS_MAX_BYTES: usize = 131_072;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexArtifactKind {
    LongFormText,
    RelatedArticle,
    StructuredJson,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexArtifactOrigin {
    ModelGenerated,
    ExternalSource,
    LocalSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexArtifactAvailability {
    Embedded,
    SourceOnly,
    OmittedCapacity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexArtifactOrphanReason {
    ItemMissing,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexArtifactScope {
    pub item_id: Option<String>,
    pub field_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexArtifactRef {
    pub artifact_id: String,
    pub item_id: Option<String>,
    pub field_id: String,
    pub kind: ResourceIndexArtifactKind,
    pub origin: ResourceIndexArtifactOrigin,
    pub title: String,
    pub lead: String,
    pub summary: String,
    pub source_urls: Vec<String>,
    pub sha256: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub body_bytes: Option<u64>,
    pub extension_namespace: Option<String>,
    pub extension_ref: Option<String>,
    pub availability: ResourceIndexArtifactAvailability,
}

/// Preserves an item-owned artifact while its stable item ID is absent from
/// the latest mechanical projection. The original reference remains exact so
/// an embedded body can still be integrity-checked and rebound when that item
/// ID reappears.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexArtifactOrphan {
    pub reference: ResourceIndexArtifactRef,
    pub reason: ResourceIndexArtifactOrphanReason,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub orphaned_at_document_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexArtifactDocument {
    pub schema_id: String,
    pub schema_version: u16,
    pub reference: ResourceIndexArtifactRef,
    pub body: String,
}

impl ResourceIndexArtifactScope {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(item_id) = &self.item_id {
            validate_token("artifact_scope.item_id", item_id, 128)?;
        }
        validate_token("artifact_scope.field_id", &self.field_id, 255)
    }
}

impl ResourceIndexArtifactRef {
    #[must_use]
    pub fn scope(&self) -> ResourceIndexArtifactScope {
        ResourceIndexArtifactScope {
            item_id: self.item_id.clone(),
            field_id: self.field_id.clone(),
        }
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_token("artifact.artifact_id", &self.artifact_id, 128)?;
        self.scope().validate()?;
        validate_text("artifact.title", &self.title, 255)?;
        validate_text("artifact.lead", &self.lead, 2_048)?;
        validate_text("artifact.summary", &self.summary, 4_096)?;
        if self.source_urls.len() > 16 || self.source_urls.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(invalid(
                "artifact.source_urls",
                "must be bounded, sorted, and unique",
            ));
        }
        for url in &self.source_urls {
            validate_web_url("artifact.source_urls", url)?;
        }
        if self.origin == ResourceIndexArtifactOrigin::ExternalSource && self.source_urls.is_empty()
        {
            return Err(invalid(
                "artifact.source_urls",
                "must retain a source URL for external material",
            ));
        }

        let has_digest = self.sha256.as_deref().is_some_and(valid_sha256);
        let has_body_size = self.body_bytes.is_some_and(|bytes| {
            bytes > 0 && bytes <= RESOURCE_INDEX_ARTIFACT_MAX_BODY_BYTES as u64
        });
        let has_extension = self.extension_namespace.is_some() && self.extension_ref.is_some();
        match self.availability {
            ResourceIndexArtifactAvailability::Embedded => {
                if !has_digest || !has_body_size || !has_extension {
                    return Err(invalid(
                        "artifact.availability",
                        "embedded artifacts require digest, size, and extension location",
                    ));
                }
            }
            ResourceIndexArtifactAvailability::SourceOnly => {
                if self.sha256.is_some()
                    || self.body_bytes.is_some()
                    || self.extension_namespace.is_some()
                    || self.extension_ref.is_some()
                {
                    return Err(invalid(
                        "artifact.availability",
                        "source-only artifacts cannot claim embedded content",
                    ));
                }
            }
            ResourceIndexArtifactAvailability::OmittedCapacity => {
                if !has_digest
                    || !has_body_size
                    || self.extension_namespace.is_some()
                    || self.extension_ref.is_some()
                {
                    return Err(invalid(
                        "artifact.availability",
                        "capacity omissions retain only digest and size",
                    ));
                }
            }
        }
        if let Some(namespace) = &self.extension_namespace {
            validate_namespace(namespace)?;
        }
        if let Some(reference) = &self.extension_ref {
            if !reference.starts_with("extensions/")
                || !reference.ends_with(".json")
                || reference.contains('\\')
                || reference.split('/').any(|part| {
                    part.is_empty() || part == "." || part == ".." || part.contains(':')
                })
            {
                return Err(invalid(
                    "artifact.extension_ref",
                    "must be a normalized extensions/*.json reference",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceIndexArtifactOrphan {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.reference.validate()?;
        if self.reference.item_id.is_none() || self.orphaned_at_document_revision == 0 {
            return Err(invalid(
                "artifact_orphan",
                "must retain an item association and a document revision",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexArtifactDocument {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_id != RESOURCE_INDEX_ARTIFACT_SCHEMA_ID
            || self.schema_version != RESOURCE_INDEX_ARTIFACT_SCHEMA_VERSION
            || self.reference.availability != ResourceIndexArtifactAvailability::Embedded
        {
            return Err(invalid(
                "artifact_document",
                "contains an invalid schema or availability",
            ));
        }
        self.reference.validate()?;
        validate_text(
            "artifact_document.body",
            &self.body,
            RESOURCE_INDEX_ARTIFACT_MAX_BODY_BYTES,
        )?;
        if self.reference.body_bytes != Some(self.body.len() as u64) {
            return Err(invalid(
                "artifact_document.body",
                "does not match the declared byte length",
            ));
        }
        if self.reference.kind == ResourceIndexArtifactKind::StructuredJson
            && serde_json::from_str::<serde_json::Value>(&self.body).is_err()
        {
            return Err(invalid(
                "artifact_document.body",
                "must contain valid JSON for a structured artifact",
            ));
        }
        Ok(())
    }
}

pub fn validate_resource_index_artifact_refs(
    refs: &[ResourceIndexArtifactRef],
) -> Result<(), ContractValidationError> {
    if refs.len() > RESOURCE_INDEX_ARTIFACT_MAX_COUNT
        || refs
            .windows(2)
            .any(|pair| pair[0].artifact_id >= pair[1].artifact_id)
    {
        return Err(invalid(
            "artifact_refs",
            "must be bounded, sorted, and unique",
        ));
    }
    let mut extension_namespaces = BTreeSet::new();
    let mut extension_refs = BTreeSet::new();
    for reference in refs {
        reference.validate()?;
        if let Some(namespace) = &reference.extension_namespace
            && !extension_namespaces.insert(namespace.as_str())
        {
            return Err(invalid("artifact_refs", "reuse an extension namespace"));
        }
        if let Some(extension_ref) = &reference.extension_ref
            && !extension_refs.insert(extension_ref.as_str())
        {
            return Err(invalid("artifact_refs", "reuse an extension file"));
        }
    }
    if serde_json::to_vec(refs).map_or(true, |bytes| {
        bytes.len() > RESOURCE_INDEX_ARTIFACT_REFS_MAX_BYTES
    }) {
        return Err(invalid(
            "artifact_refs",
            "exceed the aggregate metadata limit",
        ));
    }
    Ok(())
}

pub fn validate_resource_index_artifact_associations(
    refs: &[ResourceIndexArtifactRef],
    orphans: &[ResourceIndexArtifactOrphan],
) -> Result<(), ContractValidationError> {
    validate_resource_index_artifact_refs(refs)?;
    if refs.len().saturating_add(orphans.len()) > RESOURCE_INDEX_ARTIFACT_MAX_COUNT
        || orphans
            .windows(2)
            .any(|pair| pair[0].reference.artifact_id >= pair[1].reference.artifact_id)
    {
        return Err(invalid(
            "artifact_orphans",
            "live and orphaned artifacts must be bounded, sorted, and unique",
        ));
    }
    for orphan in orphans {
        orphan.validate()?;
    }

    let mut artifact_ids = BTreeSet::new();
    let mut extension_namespaces = BTreeSet::new();
    let mut extension_refs = BTreeSet::new();
    for reference in refs
        .iter()
        .chain(orphans.iter().map(|orphan| &orphan.reference))
    {
        if !artifact_ids.insert(reference.artifact_id.as_str()) {
            return Err(invalid(
                "artifact_orphans",
                "must not duplicate a live artifact",
            ));
        }
        if let Some(namespace) = &reference.extension_namespace
            && !extension_namespaces.insert(namespace.as_str())
        {
            return Err(invalid(
                "artifact_orphans",
                "must not reuse an extension namespace",
            ));
        }
        if let Some(extension_ref) = &reference.extension_ref
            && !extension_refs.insert(extension_ref.as_str())
        {
            return Err(invalid(
                "artifact_orphans",
                "must not reuse an extension file",
            ));
        }
    }
    if serde_json::to_vec(&(refs, orphans)).map_or(true, |bytes| {
        bytes.len() > RESOURCE_INDEX_ARTIFACT_REFS_MAX_BYTES
    }) {
        return Err(invalid(
            "artifact_orphans",
            "exceed the aggregate metadata limit",
        ));
    }
    Ok(())
}

fn validate_token(
    field: &'static str,
    value: &str,
    maximum: usize,
) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > maximum
        || !value.is_ascii()
        || value.chars().any(char::is_whitespace)
        || value.contains(['/', '\\', ':'])
    {
        return Err(invalid(
            field,
            "must be bounded ASCII without whitespace or path separators",
        ));
    }
    Ok(())
}

fn validate_text(
    field: &'static str,
    value: &str,
    maximum: usize,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty()
        || value.len() > maximum
        || value.contains('\0')
        || value
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err(invalid(field, "must contain bounded visible text"));
    }
    Ok(())
}

fn validate_web_url(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.len() > 4_096
        || value.contains(char::is_whitespace)
        || !(value.starts_with("https://") || value.starts_with("http://"))
    {
        return Err(invalid(field, "must contain a bounded HTTP(S) URL"));
    }
    Ok(())
}

fn validate_namespace(value: &str) -> Result<(), ContractValidationError> {
    let parts = value.split('.').collect::<Vec<_>>();
    if parts.len() < 2
        || parts.iter().any(|part| {
            part.is_empty()
                || !part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        })
    {
        return Err(invalid(
            "artifact.extension_namespace",
            "must be a lowercase dotted namespace",
        ));
    }
    Ok(())
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

const fn invalid(field: &'static str, reason: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_only_external_artifacts_keep_urls_without_claiming_body() {
        let reference = ResourceIndexArtifactRef {
            artifact_id: "article_1".to_owned(),
            item_id: Some("item_1".to_owned()),
            field_id: "software.related_article".to_owned(),
            kind: ResourceIndexArtifactKind::RelatedArticle,
            origin: ResourceIndexArtifactOrigin::ExternalSource,
            title: "Source article".to_owned(),
            lead: "A source is known, but its full text is not stored.".to_owned(),
            summary: "Only bounded citation metadata is retained.".to_owned(),
            source_urls: vec!["https://example.com/article".to_owned()],
            sha256: None,
            body_bytes: None,
            extension_namespace: None,
            extension_ref: None,
            availability: ResourceIndexArtifactAvailability::SourceOnly,
        };
        reference.validate().expect("valid source-only reference");
    }

    #[test]
    fn package_and_item_scopes_with_the_same_field_remain_distinct() {
        let package = ResourceIndexArtifactScope {
            item_id: None,
            field_id: "review.long_form".to_owned(),
        };
        let item = ResourceIndexArtifactScope {
            item_id: Some("item_1".to_owned()),
            field_id: "review.long_form".to_owned(),
        };

        package.validate().expect("package scope");
        item.validate().expect("item scope");
        assert_ne!(package, item);
        assert!(package < item);
    }

    #[test]
    fn orphan_associations_remain_item_owned_and_disjoint_from_live_refs() {
        let reference = ResourceIndexArtifactRef {
            artifact_id: "review_1".to_owned(),
            item_id: Some("item_1".to_owned()),
            field_id: "review.long_form".to_owned(),
            kind: ResourceIndexArtifactKind::LongFormText,
            origin: ResourceIndexArtifactOrigin::ModelGenerated,
            title: "Review".to_owned(),
            lead: "A retained review.".to_owned(),
            summary: "The item is temporarily absent.".to_owned(),
            source_urls: Vec::new(),
            sha256: None,
            body_bytes: None,
            extension_namespace: None,
            extension_ref: None,
            availability: ResourceIndexArtifactAvailability::SourceOnly,
        };
        let orphan = ResourceIndexArtifactOrphan {
            reference: reference.clone(),
            reason: ResourceIndexArtifactOrphanReason::ItemMissing,
            orphaned_at_document_revision: 2,
        };

        validate_resource_index_artifact_associations(&[], std::slice::from_ref(&orphan))
            .expect("valid orphan association");
        assert!(
            validate_resource_index_artifact_associations(
                std::slice::from_ref(&reference),
                std::slice::from_ref(&orphan),
            )
            .is_err()
        );

        let mut package_orphan = orphan;
        package_orphan.reference.item_id = None;
        assert!(package_orphan.validate().is_err());
    }
}
