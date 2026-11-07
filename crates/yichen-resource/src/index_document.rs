use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use yichen_contracts::{
    RESOURCE_CREDENTIAL_MAX_EXTENSION_BYTES, RESOURCE_INDEX_DOCUMENT_LEGACY_SCHEMA_VERSION,
    RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION, RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID,
    RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID, RESOURCE_INDEX_STAGE_SCHEMA_VERSION,
    ResourceIndexArtifactRef, ResourceIndexClassificationFact, ResourceIndexClassificationReceipt,
    ResourceIndexClassificationValue, ResourceIndexDocument, ResourceIndexDocumentProvenance,
    ResourceIndexFactKey, ResourceIndexFactProvenance, ResourceIndexFactProvenanceKind,
    ResourceIndexFactSnapshot, ResourceIndexFactsReceipt, ResourceIndexFieldValue,
    ResourceIndexFieldValueStatus, ResourceIndexGeneratedFactValue, ResourceIndexPublishedSection,
    ResourceIndexSourceSnapshot, ResourceIndexStageExecutionMode, ResourceIndexStageReceiptStatus,
    ResourceIndexStageReceipts, ResourceIndexStageState, ResourceManagerPackageLlmSemantics,
    ResourceManagerPackageScriptFacts, ResourceManagerResourceItem,
    resource_index_published_data_digest, resource_index_published_index_digest,
};

const LEGACY_CODEC_PRODUCER_ID: &str = "resource.index_document_codec.v1";
const LEGACY_FACTS_RECEIPT_ID: &str = "resource-index-legacy-facts-v1";
const LEGACY_CLASSIFICATION_RECEIPT_ID: &str = "resource-index-legacy-classification-v1";
const PACKAGE_NAME_FIELD_ID: &str = "package.name";
const PACKAGE_CATEGORY_FIELD_ID: &str = "package.category";
const ITEM_NAME_FIELD_ID: &str = "item.name";
const ITEM_CATEGORY_FIELD_ID: &str = "item.category";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceIndexDocumentCodecErrorKind {
    InvalidEnvelope,
    UnsupportedSchemaVersion,
    InvalidDocument,
    MigrationFailed,
}

pub struct ResourceIndexDocumentCodecError {
    kind: ResourceIndexDocumentCodecErrorKind,
}

impl ResourceIndexDocumentCodecError {
    #[must_use]
    pub const fn kind(&self) -> ResourceIndexDocumentCodecErrorKind {
        self.kind
    }
}

impl fmt::Debug for ResourceIndexDocumentCodecError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResourceIndexDocumentCodecError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ResourceIndexDocumentCodecError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "resource index document codec error: {:?}",
            self.kind
        )
    }
}

impl std::error::Error for ResourceIndexDocumentCodecError {}

#[derive(Deserialize)]
struct ResourceIndexDocumentSchemaProbe {
    schema_version: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyResourceIndexDocumentV1 {
    schema_id: String,
    schema_version: u16,
    document_revision: u64,
    source_snapshot: ResourceIndexSourceSnapshot,
    package_script_facts: ResourceManagerPackageScriptFacts,
    package_semantics: ResourceManagerPackageLlmSemantics,
    items: Vec<ResourceManagerResourceItem>,
    #[serde(default)]
    artifact_refs: Vec<ResourceIndexArtifactRef>,
    provenance: ResourceIndexDocumentProvenance,
}

fn peek_resource_index_document_schema_version(
    bytes: &[u8],
) -> Result<u16, ResourceIndexDocumentCodecError> {
    if bytes.is_empty() || bytes.len() as u64 > RESOURCE_CREDENTIAL_MAX_EXTENSION_BYTES {
        return Err(codec_error(
            ResourceIndexDocumentCodecErrorKind::InvalidEnvelope,
        ));
    }
    serde_json::from_slice::<ResourceIndexDocumentSchemaProbe>(bytes)
        .map(|probe| probe.schema_version)
        .map_err(|_| codec_error(ResourceIndexDocumentCodecErrorKind::InvalidEnvelope))
}

fn decode_legacy_resource_index_document(
    bytes: &[u8],
) -> Result<LegacyResourceIndexDocumentV1, ResourceIndexDocumentCodecError> {
    if peek_resource_index_document_schema_version(bytes)?
        != RESOURCE_INDEX_DOCUMENT_LEGACY_SCHEMA_VERSION
    {
        return Err(codec_error(
            ResourceIndexDocumentCodecErrorKind::UnsupportedSchemaVersion,
        ));
    }
    let document = serde_json::from_slice::<LegacyResourceIndexDocumentV1>(bytes)
        .map_err(|_| codec_error(ResourceIndexDocumentCodecErrorKind::InvalidDocument))?;
    document.validate()?;
    Ok(document)
}

pub fn decode_resource_index_document(
    bytes: &[u8],
) -> Result<ResourceIndexDocument, ResourceIndexDocumentCodecError> {
    match peek_resource_index_document_schema_version(bytes)? {
        RESOURCE_INDEX_DOCUMENT_LEGACY_SCHEMA_VERSION => migrate_legacy_resource_index_document(
            decode_legacy_resource_index_document(bytes)?,
            bytes,
        ),
        RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION => decode_current_resource_index_document(bytes),
        _ => Err(codec_error(
            ResourceIndexDocumentCodecErrorKind::UnsupportedSchemaVersion,
        )),
    }
}

pub fn encode_resource_index_document(
    document: &ResourceIndexDocument,
) -> Result<Vec<u8>, ResourceIndexDocumentCodecError> {
    // Catalog completion flags are derived after a YCR is read. Strip them at
    // the single document encoder so no writer can accidentally turn a
    // rebuildable UI projection into durable completion authority.
    let mut portable = document.clone();
    for item in &mut portable.items {
        item.information_indexed = false;
        item.knowledge_indexed = false;
    }
    portable
        .validate()
        .map_err(|_| codec_error(ResourceIndexDocumentCodecErrorKind::InvalidDocument))?;
    let bytes = serde_json::to_vec(&portable)
        .map_err(|_| codec_error(ResourceIndexDocumentCodecErrorKind::InvalidDocument))?;
    if bytes.is_empty() || bytes.len() as u64 > RESOURCE_CREDENTIAL_MAX_EXTENSION_BYTES {
        return Err(codec_error(
            ResourceIndexDocumentCodecErrorKind::InvalidDocument,
        ));
    }
    Ok(bytes)
}

/// Rebinds a portable index document to the credential revision assigned when
/// an imported YCR receives a new local resource identity.
///
/// Formal published sections carry the identity of their enclosing YCR. An
/// imported credential therefore rebinds those typed keys and their digests
/// together with the credential revision. Unknown historic sections remain
/// byte-for-byte JSON values. This transformation is in-memory only; the
/// caller owns the surrounding credential transaction.
#[cfg(test)]
pub(crate) fn rebase_resource_index_document_credential_revision(
    document: &ResourceIndexDocument,
    credential_revision: u64,
) -> Result<ResourceIndexDocument, ResourceIndexDocumentCodecError> {
    let resource_id = first_published_resource_id(document).unwrap_or(1);
    rebind_resource_index_document_source(
        document,
        &document.source_snapshot.package_name,
        resource_id,
        credential_revision,
    )
}

pub(crate) fn rebind_resource_index_document_source(
    document: &ResourceIndexDocument,
    package_name: &str,
    resource_id: u64,
    credential_revision: u64,
) -> Result<ResourceIndexDocument, ResourceIndexDocumentCodecError> {
    document
        .validate()
        .map_err(|_| codec_error(ResourceIndexDocumentCodecErrorKind::InvalidDocument))?;
    if resource_id == 0 || credential_revision == 0 || package_name.trim().is_empty() {
        return Err(codec_error(
            ResourceIndexDocumentCodecErrorKind::MigrationFailed,
        ));
    }
    if document.source_snapshot.credential_revision == credential_revision
        && document.source_snapshot.package_name == package_name
        && published_sections_match_resource_id(document, resource_id)
    {
        return Ok(document.clone());
    }

    let mut rebased = document.clone();
    rebased.document_revision = rebased
        .document_revision
        .checked_add(1)
        .ok_or_else(|| codec_error(ResourceIndexDocumentCodecErrorKind::MigrationFailed))?;
    rebased.source_snapshot.package_name = package_name.to_owned();
    rebased.source_snapshot.credential_revision = credential_revision;
    rebind_published_section_resource_ids(&mut rebased.published_sections, resource_id)?;
    if let Some(snapshot) = rebased.index_stage.fact_snapshot.as_mut() {
        snapshot.credential_revision = credential_revision;
        let snapshot_sha256 = snapshot
            .canonical_sha256()
            .map_err(|_| codec_error(ResourceIndexDocumentCodecErrorKind::MigrationFailed))?;
        if let Some(receipt) = rebased.index_stage.receipts.facts.as_mut() {
            receipt.fact_snapshot_sha256.clone_from(&snapshot_sha256);
        }
        for receipt in &mut rebased.index_stage.receipts.classifications {
            receipt.fact_snapshot_sha256.clone_from(&snapshot_sha256);
        }
        for receipt in &mut rebased.index_stage.receipts.knowledge {
            receipt.fact_snapshot_sha256.clone_from(&snapshot_sha256);
        }
    }
    rebased
        .validate()
        .map_err(|_| codec_error(ResourceIndexDocumentCodecErrorKind::MigrationFailed))?;
    Ok(rebased)
}

#[cfg(test)]
fn first_published_resource_id(document: &ResourceIndexDocument) -> Option<u64> {
    document.published_sections.iter().find_map(|raw| {
        (raw.get("schema_id").and_then(Value::as_str)
            == Some(RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID))
        .then(|| raw.get("data")?.get("key")?.get("resource_id")?.as_u64())
        .flatten()
    })
}

fn published_sections_match_resource_id(
    document: &ResourceIndexDocument,
    resource_id: u64,
) -> bool {
    document.published_sections.iter().all(|raw| {
        if raw.get("schema_id").and_then(Value::as_str)
            != Some(RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID)
        {
            return true;
        }
        serde_json::from_value::<ResourceIndexPublishedSection>(raw.clone())
            .ok()
            .is_some_and(|section| {
                section.validate().is_ok()
                    && section.data.key.resource_id == resource_id
                    && section.data.accepted.resource_id == resource_id
                    && section.index.key.resource_id == resource_id
            })
    })
}

fn rebind_published_section_resource_ids(
    sections: &mut [Value],
    resource_id: u64,
) -> Result<(), ResourceIndexDocumentCodecError> {
    for raw in sections {
        if raw.get("schema_id").and_then(Value::as_str)
            != Some(RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID)
        {
            continue;
        }
        let mut section = serde_json::from_value::<ResourceIndexPublishedSection>(raw.clone())
            .map_err(|_| codec_error(ResourceIndexDocumentCodecErrorKind::MigrationFailed))?;
        section
            .validate()
            .map_err(|_| codec_error(ResourceIndexDocumentCodecErrorKind::MigrationFailed))?;
        section.data.key.resource_id = resource_id;
        section.data.accepted.resource_id = resource_id;
        section.index.key.resource_id = resource_id;
        section.data.data_digest = resource_index_published_data_digest(&section.data)
            .map_err(|_| codec_error(ResourceIndexDocumentCodecErrorKind::MigrationFailed))?;
        section
            .index
            .data_digest
            .clone_from(&section.data.data_digest);
        section.index.index_digest = resource_index_published_index_digest(&section.index)
            .map_err(|_| codec_error(ResourceIndexDocumentCodecErrorKind::MigrationFailed))?;
        section
            .validate()
            .map_err(|_| codec_error(ResourceIndexDocumentCodecErrorKind::MigrationFailed))?;
        *raw = serde_json::to_value(section)
            .map_err(|_| codec_error(ResourceIndexDocumentCodecErrorKind::MigrationFailed))?;
    }
    Ok(())
}

fn decode_current_resource_index_document(
    bytes: &[u8],
) -> Result<ResourceIndexDocument, ResourceIndexDocumentCodecError> {
    let envelope = serde_json::from_slice::<Value>(bytes)
        .map_err(|_| codec_error(ResourceIndexDocumentCodecErrorKind::InvalidEnvelope))?;
    if !envelope
        .as_object()
        .is_some_and(|object| object.contains_key("index_stage"))
    {
        return Err(codec_error(
            ResourceIndexDocumentCodecErrorKind::InvalidDocument,
        ));
    }
    let document = serde_json::from_slice::<ResourceIndexDocument>(bytes)
        .map_err(|_| codec_error(ResourceIndexDocumentCodecErrorKind::InvalidDocument))?;
    document
        .validate()
        .map_err(|_| codec_error(ResourceIndexDocumentCodecErrorKind::InvalidDocument))?;
    Ok(document)
}

fn migrate_legacy_resource_index_document(
    legacy: LegacyResourceIndexDocumentV1,
    source_bytes: &[u8],
) -> Result<ResourceIndexDocument, ResourceIndexDocumentCodecError> {
    let recorded_at_unix_ms = legacy.provenance.committed_at_unix_ms;
    let provenance = ResourceIndexFactProvenance {
        kind: ResourceIndexFactProvenanceKind::LegacyImport,
        producer_id: LEGACY_CODEC_PRODUCER_ID.to_owned(),
        run_id: Some(legacy.provenance.run_id.clone()),
        model_ref: None,
        source_urls: Vec::new(),
        recorded_at_unix_ms,
    };
    let mut generated_values = Vec::with_capacity(legacy.items.len() * 2 + 2);
    generated_values.push(legacy_fact(
        None,
        PACKAGE_NAME_FIELD_ID,
        legacy_string_value(Some(legacy.source_snapshot.package_name.as_str())),
        &provenance,
    ));
    generated_values.push(legacy_fact(
        None,
        PACKAGE_CATEGORY_FIELD_ID,
        legacy
            .package_semantics
            .category
            .as_ref()
            .and_then(|category| serde_json::to_value(category).ok()),
        &provenance,
    ));
    for item in &legacy.items {
        generated_values.push(legacy_fact(
            Some(item.item_id.as_str()),
            ITEM_NAME_FIELD_ID,
            legacy_string_value(item.llm_semantics.name.as_deref()),
            &provenance,
        ));
        generated_values.push(legacy_fact(
            Some(item.item_id.as_str()),
            ITEM_CATEGORY_FIELD_ID,
            legacy_string_value(item.llm_semantics.category.as_deref()),
            &provenance,
        ));
    }
    generated_values.sort_by(|left, right| {
        (&left.item_id, &left.value.field_id).cmp(&(&right.item_id, &right.value.field_id))
    });
    let required_facts = generated_values
        .iter()
        .map(|fact| ResourceIndexFactKey {
            item_id: fact.item_id.clone(),
            field_id: fact.value.field_id.clone(),
        })
        .collect::<Vec<_>>();
    let item_ids = legacy
        .items
        .iter()
        .map(|item| item.item_id.clone())
        .collect::<Vec<_>>();
    let classifications = item_ids
        .iter()
        .map(|item_id| ResourceIndexClassificationFact {
            item_id: item_id.clone(),
            generated: ResourceIndexClassificationValue {
                status: ResourceIndexFieldValueStatus::Unknown,
                classification_id: None,
                confidence_basis_points: None,
                rationale: None,
                provenance: provenance.clone(),
            },
            human_override: None,
        })
        .collect::<Vec<_>>();
    let snapshot = ResourceIndexFactSnapshot {
        schema_id: RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID.to_owned(),
        schema_version: RESOURCE_INDEX_STAGE_SCHEMA_VERSION,
        revision: 1,
        generation: 1,
        credential_revision: legacy.source_snapshot.credential_revision,
        // V1 retained no source fingerprint. Binding the compatibility
        // snapshot to the exact validated V1 bytes is deterministic and makes
        // no claim about file contents that the old document did not retain.
        source_fingerprint_sha256: crate::sha256_hex(source_bytes),
        item_ids: item_ids.clone(),
        required_facts,
        script_values: Vec::new(),
        generated_values,
        human_overrides: Vec::new(),
        classifications,
        requires_review: false,
        captured_at_unix_ms: recorded_at_unix_ms,
    };
    snapshot
        .validate()
        .map_err(|_| codec_error(ResourceIndexDocumentCodecErrorKind::MigrationFailed))?;
    let snapshot_sha256 = snapshot
        .canonical_sha256()
        .map_err(|_| codec_error(ResourceIndexDocumentCodecErrorKind::MigrationFailed))?;
    let stage = ResourceIndexStageState {
        execution_mode: ResourceIndexStageExecutionMode::LegacyMonolith,
        fact_snapshot: Some(snapshot),
        boundary_review: Vec::new(),
        review_units: Vec::new(),
        receipts: ResourceIndexStageReceipts {
            facts: Some(ResourceIndexFactsReceipt {
                receipt_id: LEGACY_FACTS_RECEIPT_ID.to_owned(),
                run_id: legacy.provenance.run_id.clone(),
                status: ResourceIndexStageReceiptStatus::Completed,
                fact_snapshot_revision: 1,
                fact_snapshot_sha256: snapshot_sha256.clone(),
                completed_at_unix_ms: recorded_at_unix_ms,
            }),
            classifications: vec![ResourceIndexClassificationReceipt {
                receipt_id: LEGACY_CLASSIFICATION_RECEIPT_ID.to_owned(),
                run_id: legacy.provenance.run_id.clone(),
                status: ResourceIndexStageReceiptStatus::Completed,
                fact_snapshot_revision: 1,
                fact_snapshot_sha256: snapshot_sha256,
                pipeline_id: legacy.provenance.pipeline_id.clone(),
                pipeline_version: legacy.provenance.pipeline_version,
                item_ids,
                completed_at_unix_ms: recorded_at_unix_ms,
            }],
            knowledge: Vec::new(),
        },
    };
    let document = legacy.into_current(stage);
    document
        .validate()
        .map_err(|_| codec_error(ResourceIndexDocumentCodecErrorKind::MigrationFailed))?;
    Ok(document)
}

fn legacy_fact(
    item_id: Option<&str>,
    field_id: &str,
    value: Option<Value>,
    provenance: &ResourceIndexFactProvenance,
) -> ResourceIndexGeneratedFactValue {
    ResourceIndexGeneratedFactValue {
        item_id: item_id.map(str::to_owned),
        value: ResourceIndexFieldValue {
            field_id: field_id.to_owned(),
            status: if value.is_some() {
                ResourceIndexFieldValueStatus::Known
            } else {
                ResourceIndexFieldValueStatus::Unknown
            },
            values: value.into_iter().collect(),
            evidence_urls: Vec::new(),
        },
        provenance: provenance.clone(),
    }
}

fn legacy_string_value(value: Option<&str>) -> Option<Value> {
    value
        .filter(|value| value.trim() != "暂无")
        .map(|value| Value::String(value.to_owned()))
}

impl LegacyResourceIndexDocumentV1 {
    fn validate(&self) -> Result<(), ResourceIndexDocumentCodecError> {
        self.clone()
            .into_current(ResourceIndexStageState::default())
            .validate()
            .map_err(|_| codec_error(ResourceIndexDocumentCodecErrorKind::InvalidDocument))
    }

    fn into_current(self, index_stage: ResourceIndexStageState) -> ResourceIndexDocument {
        ResourceIndexDocument {
            schema_id: self.schema_id,
            schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
            document_revision: self.document_revision,
            source_snapshot: self.source_snapshot,
            package_script_facts: self.package_script_facts,
            package_semantics: self.package_semantics,
            items: self.items,
            artifact_refs: self.artifact_refs,
            orphaned_artifacts: Vec::new(),
            published_sections: Vec::new(),
            index_stage,
            provenance: self.provenance,
        }
    }
}

const fn codec_error(kind: ResourceIndexDocumentCodecErrorKind) -> ResourceIndexDocumentCodecError {
    ResourceIndexDocumentCodecError { kind }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use serde_json::json;
    use yichen_contracts::{
        RESOURCE_CREDENTIAL_SCHEMA_ID, RESOURCE_CREDENTIAL_SCHEMA_VERSION,
        RESOURCE_INDEX_ARTIFACT_SCHEMA_ID, RESOURCE_INDEX_DOCUMENT_SCHEMA_ID,
        RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION, RESOURCE_MANIFEST_FILE, ResourceBoundaryEntry,
        ResourceBoundaryEntryKind, ResourceBoundaryKind, ResourceBoundaryManifest,
        ResourceCredential, ResourceExtensionDeclaration, ResourceIndexArtifactAvailability,
        ResourceIndexArtifactKind, ResourceIndexArtifactOrigin, ResourceIndexArtifactRef,
        ResourceIndexDocumentProvenance, ResourceIndexPipelineCategory,
        ResourceIndexSourceSnapshot, ResourceManagerFactCompleteness,
        ResourceManagerItemLlmSemantics, ResourceManagerItemScriptFacts,
        ResourceManagerPackageLlmSemantics, ResourceManagerPackageScriptFacts,
        ResourceManagerResourceItem, ResourceManagerSourceRef,
    };

    use super::*;

    #[test]
    fn legacy_v1_strict_decode_does_not_modify_the_source_bytes() {
        let bytes = serde_json::to_vec(&legacy_document()).expect("legacy v1 fixture");
        let golden = bytes.clone();

        let decoded = decode_legacy_resource_index_document(&bytes).expect("strict legacy decode");

        assert_eq!(decoded.schema_version, 1);
        assert_eq!(bytes, golden);
    }

    #[test]
    fn legacy_v1_decode_rejects_unknown_fields_and_invalid_documents() {
        let mut unknown = serde_json::to_value(legacy_document()).expect("legacy v1 value");
        unknown
            .as_object_mut()
            .expect("object")
            .insert("unexpected".to_owned(), serde_json::Value::Bool(true));
        let unknown = serde_json::to_vec(&unknown).expect("unknown-field fixture");
        assert_eq!(
            decode_resource_index_document(&unknown)
                .expect_err("unknown fields must fail")
                .kind(),
            ResourceIndexDocumentCodecErrorKind::InvalidDocument
        );

        let mut invalid = legacy_document();
        invalid.document_revision = 0;
        let invalid = serde_json::to_vec(&invalid).expect("invalid fixture");
        assert_eq!(
            decode_resource_index_document(&invalid)
                .expect_err("contract validation must run")
                .kind(),
            ResourceIndexDocumentCodecErrorKind::InvalidDocument
        );
    }

    #[test]
    fn schema_probe_rejects_malformed_or_unsupported_versions_before_decode() {
        assert_eq!(
            decode_resource_index_document(&[])
                .expect_err("empty input")
                .kind(),
            ResourceIndexDocumentCodecErrorKind::InvalidEnvelope
        );
        assert_eq!(
            peek_resource_index_document_schema_version(br#"{"schema_version":"1"}"#)
                .expect_err("invalid envelope")
                .kind(),
            ResourceIndexDocumentCodecErrorKind::InvalidEnvelope
        );
        assert_eq!(
            decode_legacy_resource_index_document(br#"{"schema_version":2}"#)
                .expect_err("unsupported version")
                .kind(),
            ResourceIndexDocumentCodecErrorKind::UnsupportedSchemaVersion
        );
        assert_eq!(
            decode_resource_index_document(&vec![
                b' ';
                RESOURCE_CREDENTIAL_MAX_EXTENSION_BYTES as usize
                    + 1
            ])
            .expect_err("oversized extension")
            .kind(),
            ResourceIndexDocumentCodecErrorKind::InvalidEnvelope
        );
    }

    #[test]
    fn current_v2_decode_is_strict_and_validated() {
        let current = legacy_document().into_current(ResourceIndexStageState::default());
        let bytes = serde_json::to_vec(&current).expect("v2 fixture");

        assert_eq!(
            decode_current_resource_index_document(&bytes)
                .expect("strict v2 decode")
                .schema_version,
            RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION
        );

        let mut unknown = serde_json::to_value(current).expect("v2 value");
        unknown
            .as_object_mut()
            .expect("object")
            .insert("unexpected".to_owned(), serde_json::Value::Bool(true));
        assert_eq!(
            decode_current_resource_index_document(
                &serde_json::to_vec(&unknown).expect("invalid v2 fixture")
            )
            .expect_err("unknown fields must fail")
            .kind(),
            ResourceIndexDocumentCodecErrorKind::InvalidDocument
        );

        let mut missing_stage = serde_json::to_value(
            legacy_document().into_current(ResourceIndexStageState::default()),
        )
        .expect("v2 value");
        missing_stage
            .as_object_mut()
            .expect("object")
            .remove("index_stage");
        assert_eq!(
            decode_resource_index_document(
                &serde_json::to_vec(&missing_stage).expect("missing-stage fixture")
            )
            .expect_err("v2 requires an explicit stage state")
            .kind(),
            ResourceIndexDocumentCodecErrorKind::InvalidDocument
        );
    }

    #[test]
    fn unified_decode_migrates_v1_once_and_preserves_all_legacy_payloads() {
        let legacy = legacy_document_with_item();
        let expected_package_semantics = legacy.package_semantics.clone();
        let expected_items = legacy.items.clone();
        let expected_artifact_refs = legacy.artifact_refs.clone();
        let source_bytes = serde_json::to_vec(&legacy).expect("legacy v1 fixture");
        let golden_source_bytes = source_bytes.clone();

        let migrated =
            decode_resource_index_document(&source_bytes).expect("v1 compatibility migration");
        let migrated_from_same_v1 =
            decode_resource_index_document(&source_bytes).expect("repeat v1 migration");

        assert_eq!(source_bytes, golden_source_bytes);
        assert_eq!(migrated_from_same_v1, migrated);
        assert_eq!(
            migrated.schema_version,
            RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION
        );
        assert_eq!(migrated.document_revision, legacy.document_revision);
        assert_eq!(migrated.package_semantics, expected_package_semantics);
        assert_eq!(migrated.items, expected_items);
        assert_eq!(migrated.artifact_refs, expected_artifact_refs);
        assert!(migrated.orphaned_artifacts.is_empty());
        assert_eq!(
            migrated.index_stage.execution_mode,
            ResourceIndexStageExecutionMode::LegacyMonolith
        );
        assert!(!migrated.index_stage.can_enter_classification_stage());

        let snapshot = migrated
            .index_stage
            .fact_snapshot
            .as_ref()
            .expect("legacy fact snapshot");
        assert_eq!(snapshot.revision, 1);
        assert_eq!(snapshot.generation, 1);
        assert_eq!(snapshot.item_ids, vec!["item-1"]);
        assert_eq!(
            migrated_fact(snapshot, None, PACKAGE_NAME_FIELD_ID),
            (ResourceIndexFieldValueStatus::Known, vec![json!("Fixture")])
        );
        assert_eq!(
            migrated_fact(snapshot, None, PACKAGE_CATEGORY_FIELD_ID),
            (
                ResourceIndexFieldValueStatus::Known,
                vec![json!("audio_music")]
            )
        );
        assert_eq!(
            migrated_fact(snapshot, Some("item-1"), ITEM_NAME_FIELD_ID),
            (
                ResourceIndexFieldValueStatus::Known,
                vec![json!("Elden Ring OST")]
            )
        );
        assert_eq!(
            migrated_fact(snapshot, Some("item-1"), ITEM_CATEGORY_FIELD_ID),
            (ResourceIndexFieldValueStatus::Unknown, Vec::new())
        );
        assert_eq!(
            snapshot.classifications[0].generated.status,
            ResourceIndexFieldValueStatus::Unknown
        );
        assert_eq!(
            snapshot.classifications[0].generated.provenance.kind,
            ResourceIndexFactProvenanceKind::LegacyImport
        );
        assert_eq!(
            migrated
                .index_stage
                .receipts
                .facts
                .as_ref()
                .expect("facts receipt")
                .status,
            ResourceIndexStageReceiptStatus::Completed
        );
        assert_eq!(
            migrated.index_stage.receipts.classifications[0].status,
            ResourceIndexStageReceiptStatus::Completed
        );
        assert_eq!(
            migrated.index_stage.receipts.classifications[0].item_ids,
            vec!["item-1"]
        );

        let encoded = serde_json::to_vec(&migrated).expect("normalized v2 bytes");
        let decoded_again = decode_resource_index_document(&encoded).expect("idempotent v2 decode");
        assert_eq!(decoded_again, migrated);
    }

    #[test]
    fn empty_legacy_items_normalize_without_inventing_an_item_identity() {
        let bytes = serde_json::to_vec(&legacy_document()).expect("empty legacy document");

        let migrated = decode_resource_index_document(&bytes).expect("empty legacy migration");
        let snapshot = migrated
            .index_stage
            .fact_snapshot
            .as_ref()
            .expect("legacy snapshot");

        assert!(snapshot.item_ids.is_empty());
        assert!(snapshot.classifications.is_empty());
        assert!(
            migrated.index_stage.receipts.classifications[0]
                .item_ids
                .is_empty()
        );
        assert!(!migrated.index_stage.can_enter_classification_stage());
    }

    #[test]
    fn portable_index_rebase_updates_every_fact_snapshot_fence_and_digest() {
        let source = decode_resource_index_document(
            &serde_json::to_vec(&legacy_document_with_item()).expect("legacy index"),
        )
        .expect("migrated source");
        let original = source.clone();
        let previous_document_revision = source.document_revision;

        let rebased =
            rebase_resource_index_document_credential_revision(&source, 7).expect("rebase");

        assert_eq!(source, original);
        assert_eq!(rebased.document_revision, previous_document_revision + 1);
        assert_eq!(rebased.source_snapshot.credential_revision, 7);
        let snapshot = rebased
            .index_stage
            .fact_snapshot
            .as_ref()
            .expect("fact snapshot");
        assert_eq!(snapshot.credential_revision, 7);
        let digest = snapshot.canonical_sha256().expect("snapshot digest");
        assert_eq!(
            rebased
                .index_stage
                .receipts
                .facts
                .as_ref()
                .expect("facts receipt")
                .fact_snapshot_sha256,
            digest
        );
        assert!(
            rebased
                .index_stage
                .receipts
                .classifications
                .iter()
                .all(|receipt| receipt.fact_snapshot_sha256 == digest)
        );
        rebased.validate().expect("rebased document");
        assert_eq!(
            rebase_resource_index_document_credential_revision(&rebased, 0)
                .expect_err("zero credential revision")
                .kind(),
            ResourceIndexDocumentCodecErrorKind::MigrationFailed
        );
    }

    #[test]
    fn ycr_v1_artifact_read_is_migrated_in_memory_without_touching_the_file() {
        let fixture = YcrFixture::new();
        let candidate = crate::ResourceIndexArtifactCandidate {
            artifact_id: "legacy-review".to_owned(),
            item_id: Some("item-1".to_owned()),
            field_id: "item.review".to_owned(),
            kind: ResourceIndexArtifactKind::RelatedArticle,
            origin: ResourceIndexArtifactOrigin::ModelGenerated,
            title: "Legacy review".to_owned(),
            lead: "Legacy review lead.".to_owned(),
            summary: "Legacy review summary.".to_owned(),
            source_urls: Vec::new(),
            body: Some("Legacy review body.".to_owned()),
        };
        let (reference, artifact_bytes) =
            crate::index_artifacts::embedded_artifact(&candidate).expect("embedded artifact");
        let mut legacy = legacy_document_with_item();
        legacy.artifact_refs = vec![reference.clone()];
        let index_bytes = serde_json::to_vec(&legacy).expect("legacy v1 index");
        let package = ycr_package(&reference, index_bytes, artifact_bytes);
        crate::write_new_package(&fixture.credential, &package).expect("YCR fixture");
        let bytes_before = fs::read(&fixture.credential).expect("YCR bytes before");
        let modified_before = fs::metadata(&fixture.credential)
            .and_then(|metadata| metadata.modified())
            .expect("YCR mtime before");

        let artifact = crate::read_index_artifact(&fixture.credential, "legacy-review")
            .expect("artifact read");

        assert_eq!(artifact.reference, reference);
        assert_eq!(artifact.body, "Legacy review body.");
        assert_eq!(
            fs::read(&fixture.credential).expect("YCR bytes after"),
            bytes_before
        );
        assert_eq!(
            fs::metadata(&fixture.credential)
                .and_then(|metadata| metadata.modified())
                .expect("YCR mtime after"),
            modified_before
        );
    }

    fn legacy_document() -> LegacyResourceIndexDocumentV1 {
        let package_script_facts = ResourceManagerPackageScriptFacts {
            boundary_kind: ResourceBoundaryKind::Directory,
            primary_entry_ref: ".".to_owned(),
            folder_modified_at_unix_ms: Some(10),
            indexed_folder_modified_at_unix_ms: None,
            total_size_bytes: Some(512),
            observed_at_unix_ms: 20,
            extractor_id: "legacy.extractor".to_owned(),
            extractor_version: "1".to_owned(),
            completeness: ResourceManagerFactCompleteness::Complete,
        };
        LegacyResourceIndexDocumentV1 {
            schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_DOCUMENT_LEGACY_SCHEMA_VERSION,
            document_revision: 1,
            source_snapshot: ResourceIndexSourceSnapshot {
                package_name: "Fixture".to_owned(),
                credential_revision: 1,
                folder_modified_at_unix_ms: Some(10),
                total_size_bytes: Some(512),
                captured_at_unix_ms: 20,
            },
            package_script_facts,
            package_semantics: ResourceManagerPackageLlmSemantics::default(),
            items: Vec::new(),
            artifact_refs: Vec::new(),
            provenance: ResourceIndexDocumentProvenance {
                run_id: "resource-index-run-legacy".to_owned(),
                pipeline_id: "temporary.direct_index".to_owned(),
                pipeline_version: 1,
                script_producers: vec!["legacy.extractor".to_owned()],
                semantic_producers: vec!["temporary.direct_index".to_owned()],
                committed_at_unix_ms: 30,
            },
        }
    }

    fn legacy_document_with_item() -> LegacyResourceIndexDocumentV1 {
        let mut document = legacy_document();
        document.package_semantics.category = Some(ResourceIndexPipelineCategory::AudioMusic);
        document.package_semantics.custom_fields.insert(
            "future.package_payload".to_owned(),
            json!({"opaque": ["preserved", 7]}),
        );
        document.items.push(ResourceManagerResourceItem {
            item_id: "item-1".to_owned(),
            source_labels: vec![".".to_owned()],
            boundary_kind: Some(yichen_contracts::ResourceBoundaryKind::Directory),
            containing_group: None,
            indexing_note: String::new(),
            source_refs: vec![ResourceManagerSourceRef {
                relative_ref: ".".to_owned(),
                role: "package_root".to_owned(),
            }],
            script_facts: ResourceManagerItemScriptFacts {
                total_size_bytes: 512,
                modified_at_unix_ms: Some(10),
                inspected_at_unix_ms: 20,
                detected_formats: vec!["mp3".to_owned()],
                facets: Vec::new(),
                completeness: ResourceManagerFactCompleteness::Complete,
                lightweight_technical: None,
            },
            llm_semantics: ResourceManagerItemLlmSemantics {
                name: Some("Elden Ring OST".to_owned()),
                category: None,
                pipeline_fields: BTreeMap::from([(
                    "future.item_payload".to_owned(),
                    json!({"must": "remain byte-for-byte semantic JSON"}),
                )]),
                ..Default::default()
            },
            knowledge_indexed: false,
            information_indexed: false,
        });
        document.artifact_refs.push(ResourceIndexArtifactRef {
            artifact_id: "legacy-review".to_owned(),
            item_id: Some("item-1".to_owned()),
            field_id: "item.review".to_owned(),
            kind: ResourceIndexArtifactKind::RelatedArticle,
            origin: ResourceIndexArtifactOrigin::ExternalSource,
            title: "Legacy review".to_owned(),
            lead: "Legacy citation lead.".to_owned(),
            summary: "Legacy citation summary.".to_owned(),
            source_urls: vec!["https://example.com/review".to_owned()],
            sha256: None,
            body_bytes: None,
            extension_namespace: None,
            extension_ref: None,
            availability: ResourceIndexArtifactAvailability::SourceOnly,
        });
        document
    }

    fn migrated_fact(
        snapshot: &ResourceIndexFactSnapshot,
        item_id: Option<&str>,
        field_id: &str,
    ) -> (ResourceIndexFieldValueStatus, Vec<Value>) {
        let fact = snapshot
            .generated_values
            .iter()
            .find(|fact| fact.item_id.as_deref() == item_id && fact.value.field_id == field_id)
            .expect("migrated common fact");
        (fact.value.status, fact.value.values.clone())
    }

    struct YcrFixture {
        root: PathBuf,
        credential: PathBuf,
    }

    impl YcrFixture {
        fn new() -> Self {
            static SEQUENCE: AtomicU64 = AtomicU64::new(1);
            let root = std::env::temp_dir().join(format!(
                "yichen-index-document-codec-{}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .expect("fixture clock")
                    .as_nanos(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&root).expect("fixture root");
            let credential = root.join("resource.ycr");
            Self { root, credential }
        }
    }

    impl Drop for YcrFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn ycr_package(
        reference: &ResourceIndexArtifactRef,
        index_bytes: Vec<u8>,
        artifact_bytes: Vec<u8>,
    ) -> crate::ResourceCredentialPackage {
        let artifact_namespace = reference
            .extension_namespace
            .as_ref()
            .expect("artifact namespace")
            .clone();
        let artifact_ref = reference
            .extension_ref
            .as_ref()
            .expect("artifact extension ref")
            .clone();
        crate::ResourceCredentialPackage {
            credential: ResourceCredential {
                schema_id: RESOURCE_CREDENTIAL_SCHEMA_ID.to_owned(),
                schema_version: RESOURCE_CREDENTIAL_SCHEMA_VERSION,
                resource_id: 41,
                credential_revision: 1,
                created_at_unix_ms: 10,
                updated_at_unix_ms: 10,
                display_name: "Fixture".to_owned(),
                boundary_kind: ResourceBoundaryKind::Directory,
                primary_entry: ".".to_owned(),
                manifest_ref: RESOURCE_MANIFEST_FILE.to_owned(),
                extensions: BTreeMap::from([
                    (
                        crate::temporary_index_commit::TEMPORARY_INDEX_EXTENSION_NAMESPACE
                            .to_owned(),
                        ResourceExtensionDeclaration {
                            metadata_ref:
                                crate::temporary_index_commit::TEMPORARY_INDEX_EXTENSION_REF
                                    .to_owned(),
                            schema_ref: Some(RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned()),
                            size_bytes: index_bytes.len() as u64,
                        },
                    ),
                    (
                        artifact_namespace.clone(),
                        ResourceExtensionDeclaration {
                            metadata_ref: artifact_ref,
                            schema_ref: Some(RESOURCE_INDEX_ARTIFACT_SCHEMA_ID.to_owned()),
                            size_bytes: artifact_bytes.len() as u64,
                        },
                    ),
                ]),
            },
            manifest: ResourceBoundaryManifest {
                schema_id: "yichen.resource_manifest".to_owned(),
                schema_version: RESOURCE_CREDENTIAL_SCHEMA_VERSION,
                resource_id: 41,
                credential_revision: 1,
                container_relative_root: ".".to_owned(),
                primary_entry: ".".to_owned(),
                entries: vec![ResourceBoundaryEntry {
                    relative_ref: ".".to_owned(),
                    kind: ResourceBoundaryEntryKind::Directory,
                    media_type: None,
                    size_bytes: None,
                    modified_at_unix_ms: Some(10),
                }],
                include_rules: Vec::new(),
                exclude_rules: Vec::new(),
                associated_files: Vec::new(),
            },
            extension_metadata: BTreeMap::from([
                (
                    crate::temporary_index_commit::TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(),
                    index_bytes,
                ),
                (artifact_namespace, artifact_bytes),
            ]),
        }
    }
}
