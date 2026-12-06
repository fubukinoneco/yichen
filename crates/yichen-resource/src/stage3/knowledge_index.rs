use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::json;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    ResourceBoundaryKind, ResourceStage3KnowledgeBatchPackageResult,
    ResourceStage3KnowledgeBatchSelection, ResourceStage3KnowledgeBatchStartRequest,
    ResourceStage3KnowledgeBatchStartResult, ResourceStage3KnowledgeBatchTarget,
    ResourceStage3KnowledgeBatchTargetIdentity, ResourceStage3KnowledgeTargetDisposition,
    ResourceStage3NodeKind, ResourceStage3SliceApplyReceipt,
    ResourceStage3SliceClassificationDefinition, ResourceStage3SlicePreviewSummary,
    ResourceStage3SliceSemanticMetadata, ResourceStage3SliceToolPlan, ResourceStage3SourceLocator,
    XingshiKnowledgeMaterialEntryInput, XingshiKnowledgeMaterialIngestRequest,
    XingshiKnowledgeMaterialIngestResult, XingshiKnowledgeMaterialSourceKind,
};

use super::{
    Stage3ClassificationRegistry, Stage3DecodedText, Stage3StructuredDocument, Stage3TextChunk,
    apply_stage3_slice_preview, decode_stage3_text, preview_stage3_slicing,
};

pub const RESOURCE_STAGE3_SEMANTIC_BATCH_SIZE: usize = 16;
const RESOURCE_STAGE3_KNOWLEDGE_LEAF_MAX_BYTES: usize = 128 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage3KnowledgeInputRoute {
    DirectText,
    /// 非 OCR 文档渠道：docx/epub，以及检测为文本类的 pdf。
    ExtractDocument,
    OcrImage,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseMaterialClass {
    Text,
    Document,
    Image,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DatabaseReaderRoute {
    pub extension: &'static str,
    pub material_class: DatabaseMaterialClass,
    pub reader: Stage3KnowledgeInputRoute,
}

/// The database builder has one explicit suffix router. PDF is assigned to the
/// document reader here; that reader probes the file and sends only image-only
/// PDFs to OCR at execution time.
pub const DATABASE_READER_ROUTES: &[DatabaseReaderRoute] = &[
    DatabaseReaderRoute {
        extension: "bmp",
        material_class: DatabaseMaterialClass::Image,
        reader: Stage3KnowledgeInputRoute::OcrImage,
    },
    DatabaseReaderRoute {
        extension: "csv",
        material_class: DatabaseMaterialClass::Text,
        reader: Stage3KnowledgeInputRoute::DirectText,
    },
    DatabaseReaderRoute {
        extension: "docx",
        material_class: DatabaseMaterialClass::Document,
        reader: Stage3KnowledgeInputRoute::ExtractDocument,
    },
    DatabaseReaderRoute {
        extension: "epub",
        material_class: DatabaseMaterialClass::Document,
        reader: Stage3KnowledgeInputRoute::ExtractDocument,
    },
    DatabaseReaderRoute {
        extension: "htm",
        material_class: DatabaseMaterialClass::Text,
        reader: Stage3KnowledgeInputRoute::DirectText,
    },
    DatabaseReaderRoute {
        extension: "html",
        material_class: DatabaseMaterialClass::Text,
        reader: Stage3KnowledgeInputRoute::DirectText,
    },
    DatabaseReaderRoute {
        extension: "jpeg",
        material_class: DatabaseMaterialClass::Image,
        reader: Stage3KnowledgeInputRoute::OcrImage,
    },
    DatabaseReaderRoute {
        extension: "jpg",
        material_class: DatabaseMaterialClass::Image,
        reader: Stage3KnowledgeInputRoute::OcrImage,
    },
    DatabaseReaderRoute {
        extension: "json",
        material_class: DatabaseMaterialClass::Text,
        reader: Stage3KnowledgeInputRoute::DirectText,
    },
    DatabaseReaderRoute {
        extension: "jsonl",
        material_class: DatabaseMaterialClass::Text,
        reader: Stage3KnowledgeInputRoute::DirectText,
    },
    DatabaseReaderRoute {
        extension: "log",
        material_class: DatabaseMaterialClass::Text,
        reader: Stage3KnowledgeInputRoute::DirectText,
    },
    DatabaseReaderRoute {
        extension: "markdown",
        material_class: DatabaseMaterialClass::Text,
        reader: Stage3KnowledgeInputRoute::DirectText,
    },
    DatabaseReaderRoute {
        extension: "md",
        material_class: DatabaseMaterialClass::Text,
        reader: Stage3KnowledgeInputRoute::DirectText,
    },
    DatabaseReaderRoute {
        extension: "pdf",
        material_class: DatabaseMaterialClass::Document,
        reader: Stage3KnowledgeInputRoute::ExtractDocument,
    },
    DatabaseReaderRoute {
        extension: "png",
        material_class: DatabaseMaterialClass::Image,
        reader: Stage3KnowledgeInputRoute::OcrImage,
    },
    DatabaseReaderRoute {
        extension: "rst",
        material_class: DatabaseMaterialClass::Text,
        reader: Stage3KnowledgeInputRoute::DirectText,
    },
    DatabaseReaderRoute {
        extension: "tif",
        material_class: DatabaseMaterialClass::Image,
        reader: Stage3KnowledgeInputRoute::OcrImage,
    },
    DatabaseReaderRoute {
        extension: "tiff",
        material_class: DatabaseMaterialClass::Image,
        reader: Stage3KnowledgeInputRoute::OcrImage,
    },
    DatabaseReaderRoute {
        extension: "toml",
        material_class: DatabaseMaterialClass::Text,
        reader: Stage3KnowledgeInputRoute::DirectText,
    },
    DatabaseReaderRoute {
        extension: "tsv",
        material_class: DatabaseMaterialClass::Text,
        reader: Stage3KnowledgeInputRoute::DirectText,
    },
    DatabaseReaderRoute {
        extension: "txt",
        material_class: DatabaseMaterialClass::Text,
        reader: Stage3KnowledgeInputRoute::DirectText,
    },
    DatabaseReaderRoute {
        extension: "webp",
        material_class: DatabaseMaterialClass::Image,
        reader: Stage3KnowledgeInputRoute::OcrImage,
    },
    DatabaseReaderRoute {
        extension: "xml",
        material_class: DatabaseMaterialClass::Text,
        reader: Stage3KnowledgeInputRoute::DirectText,
    },
    DatabaseReaderRoute {
        extension: "yaml",
        material_class: DatabaseMaterialClass::Text,
        reader: Stage3KnowledgeInputRoute::DirectText,
    },
    DatabaseReaderRoute {
        extension: "yml",
        material_class: DatabaseMaterialClass::Text,
        reader: Stage3KnowledgeInputRoute::DirectText,
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3KnowledgePackageTarget {
    pub source_key: String,
    pub source_revision: String,
    pub resource_id: Option<u64>,
    pub identity: ResourceStage3KnowledgeBatchTargetIdentity,
    pub credential_revision: Option<u64>,
    pub file_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3KnowledgePackageSnapshot {
    pub selection: ResourceStage3KnowledgeBatchSelection,
    pub targets: Vec<Stage3KnowledgePackageTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3KnowledgeBatchSourceError {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3KnowledgeBatchCompletionError {
    pub code: String,
    pub message: String,
}

pub trait Stage3KnowledgeBatchSourcePort {
    /// Reads the formal resource or package roster once. Item selection is
    /// applied only after this complete snapshot has been returned.
    fn read_package(
        &mut self,
        selection: &ResourceStage3KnowledgeBatchSelection,
    ) -> Result<Stage3KnowledgePackageSnapshot, Stage3KnowledgeBatchSourceError>;
}

pub trait Stage3KnowledgeBatchCompletionPort {
    fn is_completed(
        &mut self,
        source_key: &str,
        source_revision: &str,
    ) -> Result<bool, Stage3KnowledgeBatchCompletionError>;
}

pub struct Stage3KnowledgeBatchPlanner<S, C> {
    source: S,
    completion: C,
}

impl<S, C> Stage3KnowledgeBatchPlanner<S, C>
where
    S: Stage3KnowledgeBatchSourcePort,
    C: Stage3KnowledgeBatchCompletionPort,
{
    #[must_use]
    pub fn new(source: S, completion: C) -> Self {
        Self { source, completion }
    }

    pub fn start(
        &mut self,
        request: ResourceStage3KnowledgeBatchStartRequest,
        now_unix_ms: u64,
    ) -> Result<ResourceStage3KnowledgeBatchStartResult, Stage3KnowledgeIndexError> {
        request.validate().map_err(|error| {
            Stage3KnowledgeIndexError::invalid(
                "resource.stage3.knowledge_batch_request_invalid",
                error.to_string(),
            )
        })?;
        if now_unix_ms == 0 {
            return Err(Stage3KnowledgeIndexError::invalid(
                "resource.stage3.knowledge_batch_request_invalid",
                "batch start time must be positive",
            ));
        }
        let batch_body = serde_json::to_vec(&json!({
            "selections": &request.selections,
            "reindex": request.reindex,
            "started_at_unix_ms": now_unix_ms,
        }))
        .map_err(|_| Stage3KnowledgeIndexError::integrity("cannot encode batch identity"))?;
        let batch_id = format!("stage3-batch-{}", &sha256_hex(&batch_body)[..24]);
        let mut packages = Vec::with_capacity(request.selections.len());
        for selection in request.selections {
            if matches!(
                selection,
                ResourceStage3KnowledgeBatchSelection::External { .. }
            ) {
                return Err(Stage3KnowledgeIndexError::unsupported(
                    "resource.database_index.unsupported_item",
                    "Database indexing requires a resource item backed by a resource credential.",
                ));
            }
            let mut package = self.source.read_package(&selection).map_err(|error| {
                Stage3KnowledgeIndexError {
                    kind: Stage3KnowledgeIndexErrorKind::InvalidInput,
                    code: stable_or(error.code, "resource.stage3.knowledge_package_read_failed"),
                    message: bounded_message(&error.message),
                    retryable: false,
                }
            })?;
            if package.selection != selection {
                return Err(Stage3KnowledgeIndexError::invalid(
                    "resource.stage3.knowledge_package_invalid",
                    "package snapshot belongs to another selection",
                ));
            }
            package.targets.sort_by(|left, right| {
                left.identity
                    .cmp(&right.identity)
                    .then_with(|| left.source_key.cmp(&right.source_key))
            });
            validate_package_targets(&selection, &package.targets)?;

            let selected = package
                .targets
                .iter()
                .filter(|target| selection_contains_target(&selection, &target.identity))
                .collect::<Vec<_>>();
            if selected.is_empty() {
                return Err(Stage3KnowledgeIndexError::invalid(
                    "resource.database_index.items_missing",
                    "The selection does not contain a formal resource item.",
                ));
            }
            if !request.reindex {
                for target in &selected {
                    let completed = self
                        .completion
                        .is_completed(&target.source_key, &target.source_revision)
                        .map_err(|error| Stage3KnowledgeIndexError {
                            kind: Stage3KnowledgeIndexErrorKind::Integrity,
                            code: stable_or(
                                error.code,
                                "resource.database_index.completion_read_failed",
                            ),
                            message: bounded_message(&error.message),
                            retryable: false,
                        })?;
                    if completed {
                        return Err(Stage3KnowledgeIndexError::invalid(
                            "resource.database_index.already_completed",
                            "At least one selected resource item has already completed database indexing.",
                        ));
                    }
                }
            }
            if selected.iter().any(|target| {
                classify_stage3_knowledge_input(&target.file_name)
                    == Stage3KnowledgeInputRoute::Unsupported
            }) {
                return Err(Stage3KnowledgeIndexError::unsupported(
                    "resource.database_index.unsupported_item",
                    "At least one selected resource item is not supported by the database reader.",
                ));
            }

            let queued_count = u64::try_from(selected.len()).map_err(|_| {
                Stage3KnowledgeIndexError::integrity("selected item count overflow")
            })?;
            let mut targets = Vec::with_capacity(package.targets.len());
            for target in package.targets {
                let selected_target = selection_contains_target(&selection, &target.identity);
                let (disposition, reason_code) = if selected_target {
                    (ResourceStage3KnowledgeTargetDisposition::Queued, None)
                } else {
                    (
                        ResourceStage3KnowledgeTargetDisposition::ExcludedNotSelected,
                        Some("resource.database_index.item_not_selected".to_owned()),
                    )
                };
                targets.push(ResourceStage3KnowledgeBatchTarget {
                    source_key: target.source_key,
                    source_revision: target.source_revision,
                    identity: target.identity,
                    file_name: target.file_name,
                    disposition,
                    reason_code,
                });
            }
            packages.push(ResourceStage3KnowledgeBatchPackageResult {
                selection,
                targets,
                queued_count,
            });
        }
        Ok(ResourceStage3KnowledgeBatchStartResult {
            batch_id,
            reindex: request.reindex,
            packages,
        })
    }
}

fn validate_package_targets(
    selection: &ResourceStage3KnowledgeBatchSelection,
    targets: &[Stage3KnowledgePackageTarget],
) -> Result<(), Stage3KnowledgeIndexError> {
    let mut source_keys = BTreeSet::new();
    let mut identities = BTreeSet::new();
    for target in targets {
        let identity_matches = matches!(
            (selection, &target.identity),
            (
                ResourceStage3KnowledgeBatchSelection::Local { .. },
                ResourceStage3KnowledgeBatchTargetIdentity::Local { .. }
            ) | (
                ResourceStage3KnowledgeBatchSelection::External { .. },
                ResourceStage3KnowledgeBatchTargetIdentity::External { .. }
            )
        );
        if target.source_key.trim().is_empty()
            || target.source_revision.trim().is_empty()
            || target.file_name.trim().is_empty()
            || !identity_matches
            || !source_keys.insert(target.source_key.as_str())
            || !identities.insert(target.identity.clone())
        {
            return Err(Stage3KnowledgeIndexError::invalid(
                "resource.stage3.knowledge_package_invalid",
                "package contains an invalid or duplicate target",
            ));
        }
    }

    let selection_is_valid = match selection {
        ResourceStage3KnowledgeBatchSelection::Local {
            selected_item_ids: None,
            ..
        }
        | ResourceStage3KnowledgeBatchSelection::External {
            selected_item_ids: None,
            ..
        } => true,
        ResourceStage3KnowledgeBatchSelection::Local {
            selected_item_ids: Some(selected),
            ..
        } => {
            let available = targets
                .iter()
                .filter_map(|target| match &target.identity {
                    ResourceStage3KnowledgeBatchTargetIdentity::Local {
                        item_id: Some(item_id),
                    } => Some(item_id.as_str()),
                    _ => None,
                })
                .collect::<BTreeSet<_>>();
            targets.iter().all(|target| {
                matches!(
                    &target.identity,
                    ResourceStage3KnowledgeBatchTargetIdentity::Local { item_id: Some(_) }
                )
            }) && selected
                .iter()
                .all(|item_id| available.contains(item_id.as_str()))
        }
        ResourceStage3KnowledgeBatchSelection::External {
            selected_item_ids: Some(selected),
            ..
        } => {
            let available = targets
                .iter()
                .filter_map(|target| match &target.identity {
                    ResourceStage3KnowledgeBatchTargetIdentity::External { module_resource_id } => {
                        Some(*module_resource_id)
                    }
                    ResourceStage3KnowledgeBatchTargetIdentity::Local { .. } => None,
                })
                .collect::<BTreeSet<_>>();
            selected.iter().all(|item_id| available.contains(item_id))
        }
    };
    if !selection_is_valid {
        return Err(Stage3KnowledgeIndexError::invalid(
            "resource.stage3.knowledge_item_selection_invalid",
            "selected item IDs must belong to the package roster",
        ));
    }
    Ok(())
}

fn selection_contains_target(
    selection: &ResourceStage3KnowledgeBatchSelection,
    identity: &ResourceStage3KnowledgeBatchTargetIdentity,
) -> bool {
    match (selection, identity) {
        (
            ResourceStage3KnowledgeBatchSelection::Local {
                selected_item_ids: None,
                ..
            },
            ResourceStage3KnowledgeBatchTargetIdentity::Local { .. },
        )
        | (
            ResourceStage3KnowledgeBatchSelection::External {
                selected_item_ids: None,
                ..
            },
            ResourceStage3KnowledgeBatchTargetIdentity::External { .. },
        ) => true,
        (
            ResourceStage3KnowledgeBatchSelection::Local {
                selected_item_ids: Some(selected),
                ..
            },
            ResourceStage3KnowledgeBatchTargetIdentity::Local {
                item_id: Some(item_id),
            },
        ) => selected.contains(item_id),
        (
            ResourceStage3KnowledgeBatchSelection::External {
                selected_item_ids: Some(selected),
                ..
            },
            ResourceStage3KnowledgeBatchTargetIdentity::External { module_resource_id },
        ) => selected.contains(module_resource_id),
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage3KnowledgeIndexErrorKind {
    InvalidInput,
    Unsupported,
    Workbench,
    Ingest,
    Integrity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3KnowledgeIndexError {
    kind: Stage3KnowledgeIndexErrorKind,
    code: String,
    message: String,
    retryable: bool,
}

impl Stage3KnowledgeIndexError {
    #[must_use]
    pub const fn kind(&self) -> Stage3KnowledgeIndexErrorKind {
        self.kind
    }

    #[must_use]
    pub fn code(&self) -> &str {
        &self.code
    }

    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    #[must_use]
    pub const fn retryable(&self) -> bool {
        self.retryable
    }

    fn invalid(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind: Stage3KnowledgeIndexErrorKind::InvalidInput,
            code: code.to_owned(),
            message: message.into(),
            retryable: false,
        }
    }

    fn unsupported(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind: Stage3KnowledgeIndexErrorKind::Unsupported,
            code: code.to_owned(),
            message: message.into(),
            retryable: false,
        }
    }

    fn integrity(message: impl Into<String>) -> Self {
        Self {
            kind: Stage3KnowledgeIndexErrorKind::Integrity,
            code: "resource.stage3.knowledge_index_integrity".to_owned(),
            message: message.into(),
            retryable: false,
        }
    }
}

impl std::fmt::Display for Stage3KnowledgeIndexError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Database-index error [{}]: {}",
            self.code, self.message
        )
    }
}

impl std::error::Error for Stage3KnowledgeIndexError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3KnowledgeWorkbenchError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
    pub semantic_repair: Option<Stage3KnowledgeSemanticRepair>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3KnowledgeIngestError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3KnowledgeOcrError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3KnowledgePatternRequest {
    pub session_id: String,
    pub cleaned_copy_ref: String,
    pub cleaned_text_sha256: String,
    pub prompt: String,
    pub classifications: Vec<ResourceStage3SliceClassificationDefinition>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3KnowledgeSliceRef {
    pub node_id: String,
    pub kind: ResourceStage3NodeKind,
    pub title: Option<String>,
    pub body_sha256: String,
    pub source_locator: ResourceStage3SourceLocator,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3KnowledgeSemanticRequest {
    pub session_id: String,
    /// Stable service-assigned identity for this natural metadata batch.
    /// Adapters may split one batch further, but must retain this ordinal in
    /// every durable execution lane they derive from it.
    pub batch_ordinal: u64,
    /// Zero for the natural batch and one for its only bounded correction.
    /// This is part of the durable adapter lane identity.
    pub attempt_ordinal: u8,
    pub classification_id: String,
    pub cleaned_copy_ref: String,
    pub cleaned_text_sha256: String,
    pub prompt: String,
    pub slices: Vec<Stage3KnowledgeSliceRef>,
    pub repair: Option<Stage3KnowledgeSemanticRepair>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3KnowledgeSemanticRepair {
    pub rejected_response: String,
    pub validation_failure: String,
}

pub trait Stage3KnowledgeIndexWorkbenchPort {
    /// The adapter starts one fresh Workbench run, waits for its terminal
    /// result, and returns only a typed whitelist plan.
    fn recognize_and_plan(
        &mut self,
        request: Stage3KnowledgePatternRequest,
    ) -> Result<ResourceStage3SliceToolPlan, Stage3KnowledgeWorkbenchError>;

    /// Each call is a fresh Workbench input for one natural bounded batch.
    /// The adapter binds read-only range access to `cleaned_copy_ref`; the
    /// model returns metadata only and never returns source body text.
    fn semantic_metadata(
        &mut self,
        request: Stage3KnowledgeSemanticRequest,
    ) -> Result<Vec<ResourceStage3SliceSemanticMetadata>, Stage3KnowledgeWorkbenchError>;
}

pub trait Stage3KnowledgeIngestPort {
    /// One atomic replace call. A failure must leave the prior knowledge
    /// version active.
    fn ingest_knowledge_material(
        &mut self,
        request: &XingshiKnowledgeMaterialIngestRequest,
    ) -> Result<XingshiKnowledgeMaterialIngestResult, Stage3KnowledgeIngestError>;
}

pub trait Stage3KnowledgeOcrTextPort {
    fn extract_text(
        &mut self,
        file_name: &str,
        bytes: &[u8],
    ) -> Result<String, Stage3KnowledgeOcrError>;
}

pub struct UnsupportedStage3KnowledgeOcr;

impl Stage3KnowledgeOcrTextPort for UnsupportedStage3KnowledgeOcr {
    fn extract_text(
        &mut self,
        _file_name: &str,
        _bytes: &[u8],
    ) -> Result<String, Stage3KnowledgeOcrError> {
        Err(Stage3KnowledgeOcrError {
            code: "resource.stage3.ocr_adapter_unavailable".to_owned(),
            message: "No OCR text adapter is installed for Stage 3.".to_owned(),
            retryable: false,
        })
    }
}

pub enum Stage3KnowledgeSourceInput<'a> {
    DirectText {
        file_name: &'a str,
        boundary_kind: ResourceBoundaryKind,
        bytes: &'a [u8],
    },
    OcrImage {
        file_name: &'a str,
        bytes: &'a [u8],
    },
    /// 占位：文档提取由 Stage 3 材料 worker 完成，prepare 不直接处理。
    ExtractDocument,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3KnowledgeIndexCommand {
    pub session_id: String,
    pub body_artifact_id: String,
    pub workspace_id: String,
    pub source_kind: XingshiKnowledgeMaterialSourceKind,
    pub source_key: String,
    pub source_revision: String,
    pub resource_id: Option<u64>,
    pub item_id: Option<String>,
    pub credential_revision: Option<u64>,
    pub source_sha256: String,
    pub cleaned_copy_ref: String,
    pub classification_id: String,
    pub ingest_id: String,
    pub indexed_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stage3KnowledgeIndexOutcome {
    pub classification_id: String,
    pub slice_preview: ResourceStage3SlicePreviewSummary,
    pub slice_receipt: ResourceStage3SliceApplyReceipt,
    pub ingest_result: XingshiKnowledgeMaterialIngestResult,
}

pub struct Stage3KnowledgeIndexService<W, K> {
    classifications: Stage3ClassificationRegistry,
    workbench: W,
    knowledge: K,
}

impl<W, K> Stage3KnowledgeIndexService<W, K>
where
    W: Stage3KnowledgeIndexWorkbenchPort,
    K: Stage3KnowledgeIngestPort,
{
    #[must_use]
    pub fn new(classifications: Stage3ClassificationRegistry, workbench: W, knowledge: K) -> Self {
        Self {
            classifications,
            workbench,
            knowledge,
        }
    }

    pub fn execute(
        &mut self,
        command: Stage3KnowledgeIndexCommand,
        decoded: &Stage3DecodedText,
    ) -> Result<Stage3KnowledgeIndexOutcome, Stage3KnowledgeIndexError> {
        validate_command(&command, decoded)?;
        let catalog = self.classifications.list().map_err(|error| {
            Stage3KnowledgeIndexError::integrity(format!(
                "classification catalog unavailable: {}",
                error.code()
            ))
        })?;
        let definition = catalog
            .definitions
            .iter()
            .find(|definition| definition.classification_id == command.classification_id)
            .ok_or_else(|| {
                Stage3KnowledgeIndexError::invalid(
                    "resource.database_index.slice_classification_missing",
                    "The selected database slice classification is unavailable.",
                )
            })?;
        let plan = self
            .workbench
            .recognize_and_plan(Stage3KnowledgePatternRequest {
                session_id: command.session_id.clone(),
                cleaned_copy_ref: command.cleaned_copy_ref.clone(),
                cleaned_text_sha256: decoded.normalized_sha256.clone(),
                prompt: stage3_pattern_recognition_prompt(),
                classifications: vec![definition.clone()],
            })
            .map_err(workbench_error)?;
        if plan.classification_id != command.classification_id {
            return Err(Stage3KnowledgeIndexError::invalid(
                "resource.database_index.slice_classification_changed",
                "Workbench returned a plan for a different database slice classification.",
            ));
        }
        let preview = preview_stage3_slicing(
            &command.session_id,
            &command.body_artifact_id,
            decoded,
            definition,
            &plan,
        )
        .map_err(|error| Stage3KnowledgeIndexError::invalid(error.code(), error.message()))?;
        let applied = apply_stage3_slice_preview(decoded, definition, &preview)
            .map_err(|error| Stage3KnowledgeIndexError::integrity(error.message()))?;
        let preview_summary = preview.summary.clone();
        drop(preview);
        let slice_receipt = applied.receipt;
        let structure = subdivide_oversized_leaves(decoded, applied.structure)?;
        let metadata = self.collect_metadata(&command, decoded, definition, &structure)?;
        let ingest_request = build_ingest_request(
            &command,
            decoded,
            definition,
            &preview_summary,
            &structure,
            &metadata,
        )?;
        drop(structure);
        drop(metadata);
        ingest_request.validate().map_err(|error| {
            Stage3KnowledgeIndexError::invalid(
                "resource.stage3.knowledge_handoff_invalid",
                error.to_string(),
            )
        })?;
        let ingest_result = self
            .knowledge
            .ingest_knowledge_material(&ingest_request)
            .map_err(ingest_error)?;
        if ingest_result.source_key != command.source_key
            || ingest_result.source_revision != command.source_revision
            || ingest_result.source_sha256 != command.source_sha256
            || ingest_result.cleaned_copy_ref != command.cleaned_copy_ref
            || ingest_result.category != definition.classification_id
            || ingest_result.ingest_id != command.ingest_id
            || ingest_result.entry_count != ingest_request.entries.len() as u64
        {
            return Err(Stage3KnowledgeIndexError::integrity(
                "knowledge ingest receipt does not match the submitted material",
            ));
        }
        Ok(Stage3KnowledgeIndexOutcome {
            classification_id: definition.classification_id.clone(),
            slice_preview: preview_summary,
            slice_receipt,
            ingest_result,
        })
    }

    fn collect_metadata(
        &mut self,
        command: &Stage3KnowledgeIndexCommand,
        decoded: &Stage3DecodedText,
        definition: &ResourceStage3SliceClassificationDefinition,
        structure: &Stage3StructuredDocument,
    ) -> Result<BTreeMap<String, ResourceStage3SliceSemanticMetadata>, Stage3KnowledgeIndexError>
    {
        let refs = structure
            .chunks
            .iter()
            .map(|chunk| Stage3KnowledgeSliceRef {
                node_id: chunk.node.node_id.clone(),
                kind: chunk.node.kind,
                title: chunk.node.title.clone(),
                body_sha256: chunk.node.body_sha256.clone(),
                source_locator: chunk.node.source_locator.clone(),
            })
            .collect::<Vec<_>>();
        let mut result = BTreeMap::new();
        for (batch_ordinal, batch) in refs.chunks(RESOURCE_STAGE3_SEMANTIC_BATCH_SIZE).enumerate() {
            let batch_ordinal = u64::try_from(batch_ordinal).map_err(|_| {
                Stage3KnowledgeIndexError::integrity("semantic batch ordinal exceeds u64")
            })?;
            let expected = batch
                .iter()
                .map(|slice| slice.node_id.clone())
                .collect::<BTreeSet<_>>();
            if expected.len() != batch.len() {
                return Err(Stage3KnowledgeIndexError::integrity(
                    "semantic batch contains duplicate slice identities",
                ));
            }
            let first = self
                .workbench
                .semantic_metadata(Stage3KnowledgeSemanticRequest {
                    session_id: command.session_id.clone(),
                    batch_ordinal,
                    attempt_ordinal: 0,
                    classification_id: definition.classification_id.clone(),
                    cleaned_copy_ref: command.cleaned_copy_ref.clone(),
                    cleaned_text_sha256: decoded.normalized_sha256.clone(),
                    prompt: stage3_semantic_metadata_prompt(definition),
                    slices: batch.to_vec(),
                    repair: None,
                });
            let (mut accepted, first_exact, requires_full_repair, mut repair_feedback) = match first
            {
                Ok(records) => {
                    let rejected_response = serde_json::to_string(&records).unwrap_or_default();
                    let (accepted, exact, full_repair, validation_failure) =
                        validated_semantic_records(&expected, records);
                    let feedback = (!exact).then_some(Stage3KnowledgeSemanticRepair {
                        rejected_response,
                        validation_failure,
                    });
                    (accepted, exact, full_repair, feedback)
                }
                Err(error) if error.code == "resource.stage3.semantic_metadata_invalid" => {
                    let Stage3KnowledgeWorkbenchError {
                        message,
                        semantic_repair,
                        ..
                    } = error;
                    let feedback = semantic_repair.or_else(|| {
                        Some(Stage3KnowledgeSemanticRepair {
                            rejected_response: String::new(),
                            validation_failure: message,
                        })
                    });
                    (BTreeMap::new(), false, true, feedback)
                }
                Err(error) => return Err(workbench_error(error)),
            };

            if !first_exact {
                if requires_full_repair {
                    accepted.clear();
                }
                let mut repair_slices = batch
                    .iter()
                    .filter(|slice| !accepted.contains_key(&slice.node_id))
                    .cloned()
                    .collect::<Vec<_>>();
                // An otherwise complete response with extra or duplicate output
                // has no smaller source subset that can prove an exact correction.
                if repair_slices.is_empty() {
                    accepted.clear();
                    repair_slices = batch.to_vec();
                }
                let repair_expected = repair_slices
                    .iter()
                    .map(|slice| slice.node_id.clone())
                    .collect::<BTreeSet<_>>();
                let repaired = self
                    .workbench
                    .semantic_metadata(Stage3KnowledgeSemanticRequest {
                        session_id: command.session_id.clone(),
                        batch_ordinal,
                        attempt_ordinal: 1,
                        classification_id: definition.classification_id.clone(),
                        cleaned_copy_ref: command.cleaned_copy_ref.clone(),
                        cleaned_text_sha256: decoded.normalized_sha256.clone(),
                        prompt: stage3_semantic_metadata_prompt(definition),
                        slices: repair_slices,
                        repair: repair_feedback.take(),
                    })
                    .map_err(|error| {
                        if error.code == "resource.stage3.semantic_metadata_invalid" {
                            semantic_metadata_repair_incomplete()
                        } else {
                            workbench_error(error)
                        }
                    })?;
                let (repaired, repair_exact, _, _) =
                    validated_semantic_records(&repair_expected, repaired);
                if !repair_exact {
                    return Err(semantic_metadata_repair_incomplete());
                }
                accepted.extend(repaired);
            }
            if accepted.len() != expected.len()
                || accepted.keys().collect::<BTreeSet<_>>()
                    != expected.iter().collect::<BTreeSet<_>>()
            {
                return Err(semantic_metadata_repair_incomplete());
            }
            for (node_id, record) in accepted {
                if result.insert(node_id, record).is_some() {
                    return Err(Stage3KnowledgeIndexError::invalid(
                        "resource.stage3.semantic_metadata_duplicate",
                        "Workbench repeated metadata for one slice",
                    ));
                }
            }
        }
        Ok(result)
    }
}

fn validated_semantic_records(
    expected: &BTreeSet<String>,
    records: Vec<ResourceStage3SliceSemanticMetadata>,
) -> (
    BTreeMap<String, ResourceStage3SliceSemanticMetadata>,
    bool,
    bool,
    String,
) {
    let record_count = records.len();
    let mut counts = BTreeMap::<String, usize>::new();
    for record in &records {
        *counts.entry(record.node_id.clone()).or_default() += 1;
    }
    let has_unexpected = counts.keys().any(|node_id| !expected.contains(node_id));
    let has_duplicate = counts.values().any(|count| *count != 1);
    let mut accepted = BTreeMap::new();
    let mut first_invalid = None;
    for mut record in records {
        if !expected.contains(&record.node_id) || counts.get(&record.node_id).copied() != Some(1) {
            continue;
        }
        if let Err(error) = record.validate() {
            first_invalid.get_or_insert_with(|| {
                format!(
                    "record for node_id {:?} violated the metadata contract: {error}",
                    record.node_id
                )
            });
            continue;
        }
        record.tags.sort();
        accepted.insert(record.node_id.clone(), record);
    }
    let exact =
        !has_unexpected && record_count == expected.len() && accepted.len() == expected.len();
    let validation_failure = if let Some(error) = first_invalid {
        error
    } else if has_unexpected {
        "records contains a node_id outside the supplied set; return only supplied node_id values."
            .to_owned()
    } else if has_duplicate {
        "records contains duplicate node_id values; return each supplied node_id exactly once."
            .to_owned()
    } else if record_count != expected.len() {
        format!(
            "records must contain exactly {} objects, but contained {record_count}; return every supplied node_id exactly once.",
            expected.len()
        )
    } else {
        "Return exactly one valid metadata object for every supplied node_id.".to_owned()
    };
    (
        accepted,
        exact,
        has_unexpected || has_duplicate,
        validation_failure,
    )
}

fn semantic_metadata_repair_incomplete() -> Stage3KnowledgeIndexError {
    Stage3KnowledgeIndexError::invalid(
        "resource.stage3.semantic_metadata_incomplete",
        "Workbench did not return exactly one valid metadata record for every requested slice after one bounded correction attempt",
    )
}

fn subdivide_oversized_leaves(
    decoded: &Stage3DecodedText,
    structure: Stage3StructuredDocument,
) -> Result<Stage3StructuredDocument, Stage3KnowledgeIndexError> {
    let parent_ids = structure
        .nodes
        .iter()
        .filter_map(|node| node.parent_node_id.clone())
        .collect::<BTreeSet<_>>();
    let mut chunks = structure
        .chunks
        .into_iter()
        .map(|chunk| (chunk.node.node_id.clone(), chunk))
        .collect::<BTreeMap<_, _>>();
    let mut next_ordinal = 1_u64;
    let mut output_nodes = Vec::new();
    let mut output_chunks = Vec::new();

    for mut node in structure.nodes {
        if node.kind == ResourceStage3NodeKind::Document {
            output_nodes.push(node);
            continue;
        }
        let Some(chunk) = chunks.remove(&node.node_id) else {
            if node.retrievable {
                return Err(Stage3KnowledgeIndexError::integrity(
                    "retrievable node has no exact text chunk",
                ));
            }
            node.ordinal = next_ordinal;
            next_ordinal = next_ordinal.checked_add(1).ok_or_else(|| {
                Stage3KnowledgeIndexError::integrity("knowledge node ordinal overflow")
            })?;
            output_nodes.push(node);
            continue;
        };
        if chunk.node != node || parent_ids.contains(node.node_id.as_str()) {
            return Err(Stage3KnowledgeIndexError::integrity(
                "only leaf text nodes may be subdivided",
            ));
        }
        let source_start =
            usize::try_from(node.source_locator.normalized_start_byte).map_err(|_| {
                Stage3KnowledgeIndexError::integrity("leaf start exceeds platform range")
            })?;
        let source_end = usize::try_from(node.source_locator.normalized_end_byte)
            .map_err(|_| Stage3KnowledgeIndexError::integrity("leaf end exceeds platform range"))?;
        if decoded.text.get(source_start..source_end) != Some(chunk.text.as_str()) {
            return Err(Stage3KnowledgeIndexError::integrity(
                "leaf chunk does not match its cleaned-text range",
            ));
        }
        let ranges = safe_leaf_ranges(&chunk.text, RESOURCE_STAGE3_KNOWLEDGE_LEAF_MAX_BYTES);
        if ranges.len() == 1 {
            node.ordinal = next_ordinal;
            next_ordinal = next_ordinal.checked_add(1).ok_or_else(|| {
                Stage3KnowledgeIndexError::integrity("knowledge node ordinal overflow")
            })?;
            output_chunks.push(Stage3TextChunk {
                node: node.clone(),
                text: chunk.text,
            });
            output_nodes.push(node);
            continue;
        }

        let mut expected_relative_start = 0_usize;
        for (relative_start, relative_end) in ranges {
            if relative_start != expected_relative_start || relative_end <= relative_start {
                return Err(Stage3KnowledgeIndexError::integrity(
                    "leaf subdivision contains a gap, overlap, or empty range",
                ));
            }
            let start = source_start.saturating_add(relative_start);
            let end = source_start.saturating_add(relative_end);
            let text = decoded
                .text
                .get(start..end)
                .ok_or_else(|| Stage3KnowledgeIndexError::integrity("leaf split range is invalid"))?
                .to_owned();
            let mut fragment = node.clone();
            fragment.node_id = subdivided_node_id(&node.node_id, start, end);
            fragment.ordinal = next_ordinal;
            next_ordinal = next_ordinal.checked_add(1).ok_or_else(|| {
                Stage3KnowledgeIndexError::integrity("knowledge node ordinal overflow")
            })?;
            fragment.source_locator = source_locator(decoded, start, end)?;
            fragment.body_sha256 = sha256_hex(text.as_bytes());
            fragment.validate().map_err(|error| {
                Stage3KnowledgeIndexError::integrity(format!(
                    "subdivided knowledge node is invalid: {error}"
                ))
            })?;
            output_nodes.push(fragment.clone());
            output_chunks.push(Stage3TextChunk {
                node: fragment,
                text,
            });
            expected_relative_start = relative_end;
        }
        if expected_relative_start != chunk.text.len() {
            return Err(Stage3KnowledgeIndexError::integrity(
                "leaf subdivision did not restore the exact source text",
            ));
        }
    }
    if !chunks.is_empty() {
        return Err(Stage3KnowledgeIndexError::integrity(
            "text chunk has no matching knowledge node",
        ));
    }
    Ok(Stage3StructuredDocument {
        nodes: output_nodes,
        chunks: output_chunks,
    })
}

fn safe_leaf_ranges(text: &str, max_bytes: usize) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut start = 0_usize;
    while start < text.len() {
        let mut hard_end = start.saturating_add(max_bytes).min(text.len());
        while hard_end > start && !text.is_char_boundary(hard_end) {
            hard_end -= 1;
        }
        let end = if hard_end == text.len() {
            hard_end
        } else {
            let candidate = &text[start..hard_end];
            candidate
                .rfind("\n\n")
                .map(|offset| start + offset + 2)
                .or_else(|| candidate.rfind('\n').map(|offset| start + offset + 1))
                .filter(|boundary| *boundary > start)
                .unwrap_or(hard_end)
        };
        ranges.push((start, end));
        start = end;
    }
    ranges
}

fn subdivided_node_id(parent_node_id: &str, start: usize, end: usize) -> String {
    let payload = format!("{parent_node_id}|knowledge-leaf|{start}|{end}");
    format!("stage3-node-{}", &sha256_hex(payload.as_bytes())[..24])
}

fn source_locator(
    decoded: &Stage3DecodedText,
    start: usize,
    end: usize,
) -> Result<ResourceStage3SourceLocator, Stage3KnowledgeIndexError> {
    let start_u64 = u64::try_from(start)
        .map_err(|_| Stage3KnowledgeIndexError::integrity("leaf start exceeds source range"))?;
    let end_u64 = u64::try_from(end)
        .map_err(|_| Stage3KnowledgeIndexError::integrity("leaf end exceeds source range"))?;
    let (original_start_byte, original_end_byte) = decoded
        .original_range(start_u64, end_u64)
        .ok_or_else(|| Stage3KnowledgeIndexError::integrity("leaf cannot map original bytes"))?;
    Ok(ResourceStage3SourceLocator {
        normalized_start_byte: start_u64,
        normalized_end_byte: end_u64,
        start_line: decoded.line_for_offset(start_u64),
        end_line: decoded.line_for_offset(end_u64.saturating_sub(1)),
        original_start_byte: Some(original_start_byte),
        original_end_byte: Some(original_end_byte),
    })
}

pub fn prepare_stage3_knowledge_text(
    input: Stage3KnowledgeSourceInput<'_>,
    max_source_bytes: usize,
    ocr: &mut impl Stage3KnowledgeOcrTextPort,
) -> Result<Stage3DecodedText, Stage3KnowledgeIndexError> {
    match input {
        Stage3KnowledgeSourceInput::DirectText {
            file_name,
            boundary_kind,
            bytes,
        } => decode_stage3_text(file_name, boundary_kind, bytes, max_source_bytes)
            .map_err(|error| map_source_error(error.code(), error.message())),
        Stage3KnowledgeSourceInput::OcrImage { file_name, bytes } => {
            if !ocr_extension_supported(file_name) {
                return Err(Stage3KnowledgeIndexError::unsupported(
                    "resource.stage3.ocr_format_unsupported",
                    "OCR input is not a supported image format",
                ));
            }
            let text =
                ocr.extract_text(file_name, bytes)
                    .map_err(|error| Stage3KnowledgeIndexError {
                        kind: if error.code == "resource.stage3.ocr_adapter_unavailable" {
                            Stage3KnowledgeIndexErrorKind::Unsupported
                        } else {
                            Stage3KnowledgeIndexErrorKind::Workbench
                        },
                        code: error.code,
                        message: error.message,
                        retryable: error.retryable,
                    })?;
            decode_stage3_text(
                "stage3-ocr-output.txt",
                ResourceBoundaryKind::SingleFile,
                text.as_bytes(),
                max_source_bytes,
            )
            .map_err(|error| map_source_error(error.code(), error.message()))
        }
        Stage3KnowledgeSourceInput::ExtractDocument { .. } => {
            Err(Stage3KnowledgeIndexError::unsupported(
                "resource.stage3.document_extraction_required",
                "document extraction is handled by the Stage 3 material worker",
            ))
        }
    }
}

#[must_use]
pub fn classify_stage3_knowledge_input(file_name: &str) -> Stage3KnowledgeInputRoute {
    Path::new(file_name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .and_then(|extension| {
            DATABASE_READER_ROUTES
                .binary_search_by_key(&extension.as_str(), |route| route.extension)
                .ok()
                .map(|index| DATABASE_READER_ROUTES[index].reader)
        })
        .unwrap_or(Stage3KnowledgeInputRoute::Unsupported)
}

#[must_use]
pub fn stage3_pattern_recognition_prompt() -> String {
    "Read the bound cleaned text copy. Select one active slicing classification, identify only its real heading, marker, paragraph, or line-range pattern, and fill that classification's whitelist tool plan. Do not copy, rewrite, summarize, or slice the text yourself."
        .to_owned()
}

#[must_use]
pub fn stage3_semantic_metadata_prompt(
    definition: &ResourceStage3SliceClassificationDefinition,
) -> String {
    let instruction = definition
        .nodes
        .iter()
        .find(|node| {
            node.kind == yichen_contracts::ResourceStage3SlicePipelineNodeKind::LlmSemanticMetadata
        })
        .and_then(|node| node.instruction.as_deref())
        .unwrap_or("Create concise summary, tags, and attributes for each slice.");
    format!(
        "Read only the requested source ranges from the bound cleaned text copy. {instruction} Return one metadata record per node ID. Do not return or edit source body text."
    )
}

fn build_ingest_request(
    command: &Stage3KnowledgeIndexCommand,
    decoded: &Stage3DecodedText,
    definition: &ResourceStage3SliceClassificationDefinition,
    preview: &ResourceStage3SlicePreviewSummary,
    structure: &Stage3StructuredDocument,
    metadata: &BTreeMap<String, ResourceStage3SliceSemanticMetadata>,
) -> Result<XingshiKnowledgeMaterialIngestRequest, Stage3KnowledgeIndexError> {
    let chunks = structure
        .chunks
        .iter()
        .map(|chunk| (chunk.node.node_id.as_str(), chunk.text.as_str()))
        .collect::<BTreeMap<_, _>>();
    let document_id = structure
        .nodes
        .iter()
        .find(|node| node.kind == ResourceStage3NodeKind::Document)
        .map(|node| node.node_id.as_str())
        .ok_or_else(|| Stage3KnowledgeIndexError::integrity("document root is missing"))?;
    let mut entries = Vec::with_capacity(structure.nodes.len().saturating_sub(1));
    for node in structure
        .nodes
        .iter()
        .filter(|node| node.kind != ResourceStage3NodeKind::Document)
    {
        let node_type = node_kind_name(node.kind).to_owned();
        let content_text = if node.retrievable {
            chunks
                .get(node.node_id.as_str())
                .copied()
                .ok_or_else(|| {
                    Stage3KnowledgeIndexError::integrity("retrievable node has no exact text chunk")
                })?
                .to_owned()
        } else {
            node.title.clone().unwrap_or_else(|| node_type.clone())
        };
        let semantic = metadata.get(&node.node_id);
        if node.retrievable && semantic.is_none() {
            return Err(Stage3KnowledgeIndexError::integrity(
                "retrievable slice has no semantic metadata",
            ));
        }
        let (summary, tags, semantic_attributes) = if let Some(semantic) = semantic {
            (
                Some(semantic.summary.clone()),
                semantic.tags.clone(),
                semantic.attributes.clone(),
            )
        } else {
            (
                Some(node.title.clone().unwrap_or_else(|| node_type.clone())),
                vec![node_type.clone()],
                json!({}),
            )
        };
        entries.push(XingshiKnowledgeMaterialEntryInput {
            node_key: node.node_id.clone(),
            parent_node_key: node
                .parent_node_id
                .as_ref()
                .filter(|parent| parent.as_str() != document_id)
                .cloned(),
            ordinal: node.ordinal,
            node_type: node_type.clone(),
            title: node
                .title
                .clone()
                .unwrap_or_else(|| format!("{node_type} {}", node.ordinal)),
            content_text,
            summary,
            attributes: json!({
                "stage3": {
                    "classification_id": definition.classification_id,
                    "plan_sha256": preview.plan_sha256,
                    "preview_sha256": preview.preview_sha256,
                    "cleaned_text_sha256": decoded.normalized_sha256,
                    "body_sha256": node.body_sha256,
                    "retrievable": node.retrievable,
                },
                "semantic": semantic_attributes,
            }),
            tags,
            source_locator: serde_json::to_value(&node.source_locator).map_err(|_| {
                Stage3KnowledgeIndexError::integrity("cannot encode source locator")
            })?,
        });
    }
    Ok(XingshiKnowledgeMaterialIngestRequest {
        workspace_id: command.workspace_id.clone(),
        source_kind: command.source_kind,
        source_key: command.source_key.clone(),
        source_revision: command.source_revision.clone(),
        resource_id: command.resource_id,
        item_id: command.item_id.clone(),
        credential_revision: command.credential_revision,
        source_sha256: command.source_sha256.clone(),
        cleaned_copy_ref: command.cleaned_copy_ref.clone(),
        category: definition.classification_id.clone(),
        ingest_id: command.ingest_id.clone(),
        entries,
        indexed_at_unix_ms: command.indexed_at_unix_ms,
    })
}

fn validate_command(
    command: &Stage3KnowledgeIndexCommand,
    decoded: &Stage3DecodedText,
) -> Result<(), Stage3KnowledgeIndexError> {
    if command.session_id.trim().is_empty()
        || command.body_artifact_id.trim().is_empty()
        || command.workspace_id.trim().is_empty()
        || command.source_key.trim().is_empty()
        || command.source_revision.trim().is_empty()
        || command.cleaned_copy_ref.trim().is_empty()
        || command.classification_id.trim().is_empty()
        || command.ingest_id.trim().is_empty()
        || command.indexed_at_unix_ms == 0
        || command.source_sha256.len() != 64
        || !command
            .source_sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || decoded.text.is_empty()
    {
        return Err(Stage3KnowledgeIndexError::invalid(
            "resource.stage3.knowledge_index_request_invalid",
            "knowledge-index command is incomplete",
        ));
    }
    Ok(())
}

fn workbench_error(error: Stage3KnowledgeWorkbenchError) -> Stage3KnowledgeIndexError {
    Stage3KnowledgeIndexError {
        kind: Stage3KnowledgeIndexErrorKind::Workbench,
        code: if stable_code(&error.code) {
            error.code
        } else {
            "resource.stage3.workbench_failed".to_owned()
        },
        message: bounded_message(&error.message),
        retryable: error.retryable,
    }
}

fn ingest_error(error: Stage3KnowledgeIngestError) -> Stage3KnowledgeIndexError {
    Stage3KnowledgeIndexError {
        kind: Stage3KnowledgeIndexErrorKind::Ingest,
        code: if stable_code(&error.code) {
            error.code
        } else {
            "resource.stage3.knowledge_ingest_failed".to_owned()
        },
        message: bounded_message(&error.message),
        retryable: error.retryable,
    }
}

fn map_source_error(code: &str, message: &str) -> Stage3KnowledgeIndexError {
    Stage3KnowledgeIndexError {
        kind: if code.contains("unsupported") {
            Stage3KnowledgeIndexErrorKind::Unsupported
        } else {
            Stage3KnowledgeIndexErrorKind::InvalidInput
        },
        code: code.to_owned(),
        message: message.to_owned(),
        retryable: false,
    }
}

fn stable_code(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.is_ascii()
        && !value.chars().any(char::is_whitespace)
}

fn stable_or(value: String, fallback: &'static str) -> String {
    if stable_code(&value) {
        value
    } else {
        fallback.to_owned()
    }
}

fn bounded_message(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        "Stage 3 operation failed.".to_owned()
    } else {
        trimmed.chars().take(512).collect()
    }
}

fn ocr_extension_supported(file_name: &str) -> bool {
    classify_stage3_knowledge_input(file_name) == Stage3KnowledgeInputRoute::OcrImage
}

const fn node_kind_name(kind: ResourceStage3NodeKind) -> &'static str {
    match kind {
        ResourceStage3NodeKind::Document => "document",
        ResourceStage3NodeKind::Part => "part",
        ResourceStage3NodeKind::Volume => "volume",
        ResourceStage3NodeKind::Chapter => "chapter",
        ResourceStage3NodeKind::Section => "section",
        ResourceStage3NodeKind::Outline => "outline",
        ResourceStage3NodeKind::Scene => "scene",
        ResourceStage3NodeKind::Segment => "segment",
        ResourceStage3NodeKind::ArgumentSegment => "argument_segment",
        ResourceStage3NodeKind::FunctionalUnit => "functional_unit",
        ResourceStage3NodeKind::RuleUnit => "rule_unit",
        ResourceStage3NodeKind::ProcedureUnit => "procedure_unit",
        ResourceStage3NodeKind::FaqUnit => "faq_unit",
        ResourceStage3NodeKind::Retrieval => "retrieval",
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut encoded = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        write!(&mut encoded, "{byte:02x}").expect("writing to String cannot fail");
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage3::{
        RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES, build_stage3_structure,
        builtin_stage3_slice_classifications,
    };
    use yichen_contracts::{
        RESOURCE_STAGE3_ARGUMENTATIVE_CLASSIFICATION_ID,
        RESOURCE_STAGE3_NARRATIVE_CLASSIFICATION_ID, ResourceStage3ArgumentBoundaries,
        ResourceStage3ArgumentSlicePlan, ResourceStage3HeadingMatcher, ResourceStage3HeadingRule,
        ResourceStage3NarrativeSlicePlan, ResourceStage3SliceToolPlanKind,
    };

    #[derive(Default)]
    struct FakeWorkbench {
        semantic_requests: Vec<Stage3KnowledgeSemanticRequest>,
        fail_semantic_batch: Option<u64>,
        incomplete_semantic_batch: Option<u64>,
        omitted_records: usize,
        incomplete_repair: bool,
        invalid_json_semantic_batch: Option<u64>,
        invalid_without_feedback_semantic_batch: Option<u64>,
        duplicate_extra_semantic_batch: Option<u64>,
        invalid_record_semantic_batch: Option<u64>,
    }

    impl Stage3KnowledgeIndexWorkbenchPort for FakeWorkbench {
        fn recognize_and_plan(
            &mut self,
            _request: Stage3KnowledgePatternRequest,
        ) -> Result<ResourceStage3SliceToolPlan, Stage3KnowledgeWorkbenchError> {
            Ok(ResourceStage3SliceToolPlan {
                classification_id: RESOURCE_STAGE3_ARGUMENTATIVE_CLASSIFICATION_ID.to_owned(),
                plan: ResourceStage3SliceToolPlanKind::ArgumentOutline(
                    ResourceStage3ArgumentSlicePlan {
                        heading_rules: Vec::new(),
                        boundaries: ResourceStage3ArgumentBoundaries::Paragraphs,
                    },
                ),
            })
        }

        fn semantic_metadata(
            &mut self,
            request: Stage3KnowledgeSemanticRequest,
        ) -> Result<Vec<ResourceStage3SliceSemanticMetadata>, Stage3KnowledgeWorkbenchError>
        {
            self.semantic_requests.push(request.clone());
            if self.fail_semantic_batch == Some(request.batch_ordinal) {
                return Err(Stage3KnowledgeWorkbenchError {
                    code: "resource.stage3.semantic_metadata_test_failure".to_owned(),
                    message: "Injected semantic metadata failure.".to_owned(),
                    retryable: false,
                    semantic_repair: None,
                });
            }
            if self.invalid_json_semantic_batch == Some(request.batch_ordinal)
                && request.attempt_ordinal == 0
            {
                return Err(Stage3KnowledgeWorkbenchError {
                    code: "resource.stage3.semantic_metadata_invalid".to_owned(),
                    message: "Injected invalid JSON output.".to_owned(),
                    retryable: false,
                    semantic_repair: Some(Stage3KnowledgeSemanticRepair {
                        rejected_response: "not-json".to_owned(),
                        validation_failure: "Expected one JSON array.".to_owned(),
                    }),
                });
            }
            if self.invalid_without_feedback_semantic_batch == Some(request.batch_ordinal)
                && request.attempt_ordinal == 0
            {
                return Err(Stage3KnowledgeWorkbenchError {
                    code: "resource.stage3.semantic_metadata_invalid".to_owned(),
                    message: "Expected one complete metadata array.".to_owned(),
                    retryable: false,
                    semantic_repair: None,
                });
            }
            let should_omit = self.incomplete_semantic_batch == Some(request.batch_ordinal)
                && (request.attempt_ordinal == 0 || self.incomplete_repair);
            let mut records = request
                .slices
                .into_iter()
                .map(|slice| ResourceStage3SliceSemanticMetadata {
                    node_id: slice.node_id,
                    summary: "One argument unit.".to_owned(),
                    tags: vec!["argument".to_owned()],
                    attributes: json!({"role": "claim"}),
                })
                .collect::<Vec<_>>();
            if should_omit {
                records.truncate(records.len().saturating_sub(self.omitted_records));
            }
            if self.duplicate_extra_semantic_batch == Some(request.batch_ordinal)
                && request.attempt_ordinal == 0
                && let Some(first) = records.first().cloned()
            {
                records.push(first);
                records.push(ResourceStage3SliceSemanticMetadata {
                    node_id: "unexpected-node".to_owned(),
                    summary: "Unexpected output.".to_owned(),
                    tags: vec!["unexpected".to_owned()],
                    attributes: json!({}),
                });
            }
            if self.invalid_record_semantic_batch == Some(request.batch_ordinal)
                && request.attempt_ordinal == 0
                && let Some(first) = records.first_mut()
            {
                first.summary.clear();
            }
            Ok(records)
        }
    }

    #[derive(Default)]
    struct FakeKnowledge {
        requests: Vec<XingshiKnowledgeMaterialIngestRequest>,
    }

    impl Stage3KnowledgeIngestPort for FakeKnowledge {
        fn ingest_knowledge_material(
            &mut self,
            request: &XingshiKnowledgeMaterialIngestRequest,
        ) -> Result<XingshiKnowledgeMaterialIngestResult, Stage3KnowledgeIngestError> {
            request.validate().expect("formal handoff");
            self.requests.push(request.clone());
            Ok(XingshiKnowledgeMaterialIngestResult {
                workspace_id: request.workspace_id.clone(),
                source_kind: request.source_kind,
                source_key: request.source_key.clone(),
                source_revision: request.source_revision.clone(),
                resource_id: request.resource_id,
                item_id: request.item_id.clone(),
                credential_revision: request.credential_revision,
                knowledge_version: 1,
                entry_count: request.entries.len() as u64,
                source_sha256: request.source_sha256.clone(),
                cleaned_copy_ref: request.cleaned_copy_ref.clone(),
                category: request.category.clone(),
                ingest_id: request.ingest_id.clone(),
                indexed_at_unix_ms: request.indexed_at_unix_ms,
            })
        }
    }

    fn test_command(
        decoded: &Stage3DecodedText,
        suffix: &str,
        resource_id: u64,
    ) -> Stage3KnowledgeIndexCommand {
        Stage3KnowledgeIndexCommand {
            session_id: format!("session-{suffix}"),
            body_artifact_id: format!("clean-copy-{suffix}"),
            workspace_id: "workspace-main".to_owned(),
            source_kind: XingshiKnowledgeMaterialSourceKind::LocalItem,
            source_key: format!("local:resource:{suffix}:item:item-{suffix}"),
            source_revision: format!("credential-{suffix}"),
            resource_id: Some(resource_id),
            item_id: Some(format!("item-{suffix}")),
            credential_revision: Some(1),
            source_sha256: decoded.original_sha256.clone(),
            cleaned_copy_ref: format!("resource-{suffix}-auto-cleaned-copy.txt"),
            classification_id: RESOURCE_STAGE3_ARGUMENTATIVE_CLASSIFICATION_ID.to_owned(),
            ingest_id: format!("stage3-ingest-{suffix}"),
            indexed_at_unix_ms: resource_id,
        }
    }

    #[test]
    fn one_service_runs_plan_script_metadata_and_formal_ingest() {
        let root = std::env::temp_dir().join(format!(
            "yichen-stage3-knowledge-index-{}",
            std::process::id()
        ));
        let registry = Stage3ClassificationRegistry::new(&root);
        let text = (0..20)
            .map(|index| format!("Argument {index}.\n"))
            .collect::<Vec<_>>()
            .join("\n");
        let decoded = decode_stage3_text(
            "paper.txt",
            ResourceBoundaryKind::SingleFile,
            text.as_bytes(),
            RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
        )
        .expect("decoded");
        let mut service = Stage3KnowledgeIndexService::new(
            registry,
            FakeWorkbench::default(),
            FakeKnowledge::default(),
        );
        let outcome = service
            .execute(
                Stage3KnowledgeIndexCommand {
                    session_id: "session-1".to_owned(),
                    body_artifact_id: "clean-copy".to_owned(),
                    workspace_id: "workspace-main".to_owned(),
                    source_kind: XingshiKnowledgeMaterialSourceKind::LocalItem,
                    source_key: "local:resource:1:item:item-1".to_owned(),
                    source_revision: "credential-1".to_owned(),
                    resource_id: Some(1),
                    item_id: Some("item-1".to_owned()),
                    credential_revision: Some(1),
                    source_sha256: decoded.original_sha256.clone(),
                    cleaned_copy_ref: "resource-1-paper-auto-cleaned-copy.txt".to_owned(),
                    classification_id: RESOURCE_STAGE3_ARGUMENTATIVE_CLASSIFICATION_ID.to_owned(),
                    ingest_id: "stage3-ingest-1".to_owned(),
                    indexed_at_unix_ms: 10,
                },
                &decoded,
            )
            .expect("knowledge index");
        assert_eq!(
            outcome.classification_id,
            RESOURCE_STAGE3_ARGUMENTATIVE_CLASSIFICATION_ID
        );
        assert!(outcome.ingest_result.entry_count >= 20);
        assert_eq!(service.workbench.semantic_requests.len(), 2);
        assert_eq!(
            service
                .workbench
                .semantic_requests
                .iter()
                .map(|request| request.batch_ordinal)
                .collect::<Vec<_>>(),
            vec![0, 1]
        );
        assert!(
            service.knowledge.requests[0]
                .entries
                .iter()
                .filter(|entry| entry.node_type == "argument_segment")
                .all(|entry| entry.summary.is_some() && !entry.tags.is_empty())
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn semantic_metadata_batches_128_slices_without_loss_and_ingests_once() {
        let root = std::env::temp_dir().join(format!(
            "yichen-stage3-knowledge-index-128-{}",
            std::process::id()
        ));
        let registry = Stage3ClassificationRegistry::new(&root);
        let text = (0..128)
            .map(|index| format!("Argument {index}.\n\n"))
            .collect::<String>();
        let decoded = decode_stage3_text(
            "large-paper.txt",
            ResourceBoundaryKind::SingleFile,
            text.as_bytes(),
            RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
        )
        .expect("decoded");
        let mut service = Stage3KnowledgeIndexService::new(
            registry,
            FakeWorkbench::default(),
            FakeKnowledge::default(),
        );

        service
            .execute(
                Stage3KnowledgeIndexCommand {
                    session_id: "session-128".to_owned(),
                    body_artifact_id: "clean-copy-128".to_owned(),
                    workspace_id: "workspace-main".to_owned(),
                    source_kind: XingshiKnowledgeMaterialSourceKind::LocalItem,
                    source_key: "local:resource:128:item:item-128".to_owned(),
                    source_revision: "credential-128".to_owned(),
                    resource_id: Some(128),
                    item_id: Some("item-128".to_owned()),
                    credential_revision: Some(1),
                    source_sha256: decoded.original_sha256.clone(),
                    cleaned_copy_ref: "resource-128-auto-cleaned-copy.txt".to_owned(),
                    classification_id: RESOURCE_STAGE3_ARGUMENTATIVE_CLASSIFICATION_ID.to_owned(),
                    ingest_id: "stage3-ingest-128".to_owned(),
                    indexed_at_unix_ms: 128,
                },
                &decoded,
            )
            .expect("knowledge index");

        let batches = &service.workbench.semantic_requests;
        assert_eq!(batches.len(), 8);
        assert!(
            batches
                .iter()
                .all(|request| request.slices.len() == RESOURCE_STAGE3_SEMANTIC_BATCH_SIZE)
        );
        assert_eq!(
            batches
                .iter()
                .map(|request| request.batch_ordinal)
                .collect::<Vec<_>>(),
            (0_u64..8).collect::<Vec<_>>()
        );
        let requested_node_ids = batches
            .iter()
            .flat_map(|request| request.slices.iter().map(|slice| slice.node_id.clone()))
            .collect::<Vec<_>>();
        assert_eq!(requested_node_ids.len(), 128);
        assert_eq!(
            requested_node_ids.iter().collect::<BTreeSet<_>>().len(),
            requested_node_ids.len()
        );

        assert_eq!(service.knowledge.requests.len(), 1);
        let ingested_node_ids = service.knowledge.requests[0]
            .entries
            .iter()
            .map(|entry| entry.node_key.clone())
            .collect::<BTreeSet<_>>();
        assert_eq!(
            requested_node_ids.into_iter().collect::<BTreeSet<_>>(),
            ingested_node_ids
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn semantic_metadata_repairs_only_the_missing_subset_once() {
        let root = std::env::temp_dir().join(format!(
            "yichen-stage3-knowledge-index-repair-{}",
            std::process::id()
        ));
        let decoded = decode_stage3_text(
            "paper.txt",
            ResourceBoundaryKind::SingleFile,
            (0..80)
                .map(|index| format!("Argument {index}.\n\n"))
                .collect::<String>()
                .as_bytes(),
            RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
        )
        .expect("decoded");
        let mut service = Stage3KnowledgeIndexService::new(
            Stage3ClassificationRegistry::new(&root),
            FakeWorkbench {
                incomplete_semantic_batch: Some(4),
                omitted_records: 2,
                ..FakeWorkbench::default()
            },
            FakeKnowledge::default(),
        );

        service
            .execute(
                Stage3KnowledgeIndexCommand {
                    session_id: "session-repair".to_owned(),
                    body_artifact_id: "clean-copy-repair".to_owned(),
                    workspace_id: "workspace-main".to_owned(),
                    source_kind: XingshiKnowledgeMaterialSourceKind::LocalItem,
                    source_key: "local:resource:repair:item:item-repair".to_owned(),
                    source_revision: "credential-repair".to_owned(),
                    resource_id: Some(130),
                    item_id: Some("item-repair".to_owned()),
                    credential_revision: Some(1),
                    source_sha256: decoded.original_sha256.clone(),
                    cleaned_copy_ref: "resource-repair-auto-cleaned-copy.txt".to_owned(),
                    classification_id: RESOURCE_STAGE3_ARGUMENTATIVE_CLASSIFICATION_ID.to_owned(),
                    ingest_id: "stage3-ingest-repair".to_owned(),
                    indexed_at_unix_ms: 130,
                },
                &decoded,
            )
            .expect("one bounded correction completes the batch");

        assert_eq!(service.workbench.semantic_requests.len(), 6);
        let repair = service
            .workbench
            .semantic_requests
            .last()
            .expect("repair request");
        assert_eq!(repair.batch_ordinal, 4);
        assert_eq!(repair.attempt_ordinal, 1);
        assert_eq!(repair.slices.len(), 2);
        let repair_feedback = repair.repair.as_ref().expect("actionable repair feedback");
        assert!(repair_feedback.rejected_response.contains("node_id"));
        assert!(
            repair_feedback
                .validation_failure
                .contains("exactly 16 objects")
        );
        assert_eq!(
            service
                .workbench
                .semantic_requests
                .iter()
                .map(|request| (request.batch_ordinal, request.attempt_ordinal))
                .collect::<Vec<_>>(),
            vec![(0, 0), (1, 0), (2, 0), (3, 0), (4, 0), (4, 1)]
        );
        assert_eq!(service.knowledge.requests.len(), 1);
        assert_eq!(service.knowledge.requests[0].entries.len(), 80);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn semantic_metadata_repairs_invalid_json_and_duplicate_extra_output_as_full_batches() {
        for (suffix, workbench) in [
            (
                "invalid-json",
                FakeWorkbench {
                    invalid_json_semantic_batch: Some(0),
                    ..FakeWorkbench::default()
                },
            ),
            (
                "duplicate-extra",
                FakeWorkbench {
                    duplicate_extra_semantic_batch: Some(0),
                    ..FakeWorkbench::default()
                },
            ),
            (
                "invalid-without-feedback",
                FakeWorkbench {
                    invalid_without_feedback_semantic_batch: Some(0),
                    ..FakeWorkbench::default()
                },
            ),
        ] {
            let root = std::env::temp_dir().join(format!(
                "yichen-stage3-knowledge-index-{suffix}-{}",
                std::process::id()
            ));
            let decoded = decode_stage3_text(
                "paper.txt",
                ResourceBoundaryKind::SingleFile,
                (0..16)
                    .map(|index| format!("Argument {index}.\n\n"))
                    .collect::<String>()
                    .as_bytes(),
                RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
            )
            .expect("decoded");
            let mut service = Stage3KnowledgeIndexService::new(
                Stage3ClassificationRegistry::new(&root),
                workbench,
                FakeKnowledge::default(),
            );

            service
                .execute(test_command(&decoded, suffix, 132), &decoded)
                .expect("one full-batch correction succeeds");

            assert_eq!(service.workbench.semantic_requests.len(), 2);
            assert_eq!(service.workbench.semantic_requests[0].attempt_ordinal, 0);
            assert_eq!(service.workbench.semantic_requests[1].attempt_ordinal, 1);
            assert_eq!(service.workbench.semantic_requests[1].slices.len(), 16);
            let repair = service.workbench.semantic_requests[1]
                .repair
                .as_ref()
                .expect("repair carries the rejected output and failure");
            if suffix == "invalid-json" {
                assert_eq!(repair.rejected_response, "not-json");
                assert!(repair.validation_failure.contains("JSON array"));
            } else if suffix == "invalid-without-feedback" {
                assert!(repair.rejected_response.is_empty());
                assert!(repair.validation_failure.contains("metadata array"));
            } else {
                assert!(repair.rejected_response.contains("node_id"));
                assert!(repair.validation_failure.contains("node_id"));
            }
            assert_eq!(service.knowledge.requests.len(), 1);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn semantic_metadata_repair_path_is_shared_by_all_builtin_and_custom_classifications() {
        let root = std::env::temp_dir().join(format!(
            "yichen-stage3-knowledge-index-classifications-{}",
            std::process::id()
        ));
        let decoded = decode_stage3_text(
            "material.txt",
            ResourceBoundaryKind::SingleFile,
            b"One bounded material unit.",
            RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
        )
        .expect("decoded");
        let structure = build_stage3_structure("session-shared", "clean-copy-shared", &decoded)
            .expect("structure");
        let mut definitions = builtin_stage3_slice_classifications();
        let mut custom = definitions[0].clone();
        custom.classification_id = "knowledge.custom_shared_repair".to_owned();
        custom.display_name = "Custom shared repair".to_owned();
        custom.purpose = "Prove the common semantic repair path.".to_owned();
        custom.essential = false;
        definitions.push(custom);

        for (index, definition) in definitions.iter().enumerate() {
            let mut service = Stage3KnowledgeIndexService::new(
                Stage3ClassificationRegistry::new(&root),
                FakeWorkbench {
                    incomplete_semantic_batch: Some(0),
                    omitted_records: 1,
                    ..FakeWorkbench::default()
                },
                FakeKnowledge::default(),
            );
            let command = test_command(&decoded, &format!("shared-{index}"), 140 + index as u64);
            let metadata = service
                .collect_metadata(&command, &decoded, definition, &structure)
                .expect("shared repair succeeds");

            assert_eq!(metadata.len(), 1);
            assert_eq!(service.workbench.semantic_requests.len(), 2);
            assert_eq!(
                service.workbench.semantic_requests[1].classification_id,
                definition.classification_id
            );
            assert_eq!(service.workbench.semantic_requests[1].attempt_ordinal, 1);
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn semantic_metadata_repairs_only_an_invalid_record() {
        let root = std::env::temp_dir().join(format!(
            "yichen-stage3-knowledge-index-invalid-record-{}",
            std::process::id()
        ));
        let decoded = decode_stage3_text(
            "paper.txt",
            ResourceBoundaryKind::SingleFile,
            (0..16)
                .map(|index| format!("Argument {index}.\n\n"))
                .collect::<String>()
                .as_bytes(),
            RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
        )
        .expect("decoded");
        let mut service = Stage3KnowledgeIndexService::new(
            Stage3ClassificationRegistry::new(&root),
            FakeWorkbench {
                invalid_record_semantic_batch: Some(0),
                ..FakeWorkbench::default()
            },
            FakeKnowledge::default(),
        );

        service
            .execute(test_command(&decoded, "invalid-record", 145), &decoded)
            .expect("one-record correction succeeds");

        assert_eq!(service.workbench.semantic_requests.len(), 2);
        assert_eq!(service.workbench.semantic_requests[1].attempt_ordinal, 1);
        assert_eq!(service.workbench.semantic_requests[1].slices.len(), 1);
        let repair = service.workbench.semantic_requests[1]
            .repair
            .as_ref()
            .expect("invalid record has field-level repair feedback");
        assert!(repair.rejected_response.contains("summary"));
        assert!(repair.validation_failure.contains("metadata_summary"));
        assert_eq!(service.knowledge.requests.len(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn semantic_metadata_stops_after_one_incomplete_repair_without_ingest() {
        let root = std::env::temp_dir().join(format!(
            "yichen-stage3-knowledge-index-repair-terminal-{}",
            std::process::id()
        ));
        let decoded = decode_stage3_text(
            "paper.txt",
            ResourceBoundaryKind::SingleFile,
            (0..80)
                .map(|index| format!("Argument {index}.\n\n"))
                .collect::<String>()
                .as_bytes(),
            RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
        )
        .expect("decoded");
        let mut service = Stage3KnowledgeIndexService::new(
            Stage3ClassificationRegistry::new(&root),
            FakeWorkbench {
                incomplete_semantic_batch: Some(4),
                omitted_records: 1,
                incomplete_repair: true,
                ..FakeWorkbench::default()
            },
            FakeKnowledge::default(),
        );

        let error = service
            .execute(
                Stage3KnowledgeIndexCommand {
                    session_id: "session-repair-terminal".to_owned(),
                    body_artifact_id: "clean-copy-repair-terminal".to_owned(),
                    workspace_id: "workspace-main".to_owned(),
                    source_kind: XingshiKnowledgeMaterialSourceKind::LocalItem,
                    source_key: "local:resource:repair-terminal:item:item-repair".to_owned(),
                    source_revision: "credential-repair-terminal".to_owned(),
                    resource_id: Some(131),
                    item_id: Some("item-repair-terminal".to_owned()),
                    credential_revision: Some(1),
                    source_sha256: decoded.original_sha256.clone(),
                    cleaned_copy_ref: "resource-repair-terminal-auto-cleaned-copy.txt".to_owned(),
                    classification_id: RESOURCE_STAGE3_ARGUMENTATIVE_CLASSIFICATION_ID.to_owned(),
                    ingest_id: "stage3-ingest-repair-terminal".to_owned(),
                    indexed_at_unix_ms: 131,
                },
                &decoded,
            )
            .expect_err("the second incomplete response is terminal");

        assert_eq!(error.code(), "resource.stage3.semantic_metadata_incomplete");
        assert!(!error.retryable());
        assert_eq!(service.workbench.semantic_requests.len(), 6);
        assert!(service.knowledge.requests.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn semantic_metadata_failure_never_calls_atomic_ingest() {
        let root = std::env::temp_dir().join(format!(
            "yichen-stage3-knowledge-index-failure-{}",
            std::process::id()
        ));
        let registry = Stage3ClassificationRegistry::new(&root);
        let text = (0..128)
            .map(|index| format!("Argument {index}.\n\n"))
            .collect::<String>();
        let decoded = decode_stage3_text(
            "large-paper.txt",
            ResourceBoundaryKind::SingleFile,
            text.as_bytes(),
            RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
        )
        .expect("decoded");
        let mut service = Stage3KnowledgeIndexService::new(
            registry,
            FakeWorkbench {
                semantic_requests: Vec::new(),
                fail_semantic_batch: Some(4),
                ..FakeWorkbench::default()
            },
            FakeKnowledge::default(),
        );

        let error = service
            .execute(
                Stage3KnowledgeIndexCommand {
                    session_id: "session-failure".to_owned(),
                    body_artifact_id: "clean-copy-failure".to_owned(),
                    workspace_id: "workspace-main".to_owned(),
                    source_kind: XingshiKnowledgeMaterialSourceKind::LocalItem,
                    source_key: "local:resource:failure:item:item-failure".to_owned(),
                    source_revision: "credential-failure".to_owned(),
                    resource_id: Some(129),
                    item_id: Some("item-failure".to_owned()),
                    credential_revision: Some(1),
                    source_sha256: decoded.original_sha256.clone(),
                    cleaned_copy_ref: "resource-failure-auto-cleaned-copy.txt".to_owned(),
                    classification_id: RESOURCE_STAGE3_ARGUMENTATIVE_CLASSIFICATION_ID.to_owned(),
                    ingest_id: "stage3-ingest-failure".to_owned(),
                    indexed_at_unix_ms: 129,
                },
                &decoded,
            )
            .expect_err("semantic metadata failure");

        assert_eq!(
            error.code(),
            "resource.stage3.semantic_metadata_test_failure"
        );
        assert_eq!(service.workbench.semantic_requests.len(), 5);
        assert!(service.knowledge.requests.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn oversized_leaf_is_subdivided_without_losing_one_byte() {
        let text = (0..4_000)
            .map(|index| format!("第{index}段：这是用于验证安全边界与完整还原的正文。\n\n"))
            .collect::<String>();
        assert!(text.len() > RESOURCE_STAGE3_KNOWLEDGE_LEAF_MAX_BYTES);
        let decoded = decode_stage3_text(
            "long-manual.txt",
            ResourceBoundaryKind::SingleFile,
            text.as_bytes(),
            RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
        )
        .expect("decoded long text");
        let original = build_stage3_structure("long-session", "clean-copy", &decoded)
            .expect("one initial leaf");
        let expected_parent = original.chunks[0].node.parent_node_id.clone();
        let structure = subdivide_oversized_leaves(&decoded, original)
            .expect("deterministic fallback subdivision");

        assert!(structure.chunks.len() > 1);
        assert!(
            structure
                .chunks
                .iter()
                .all(|chunk| chunk.text.len() <= RESOURCE_STAGE3_KNOWLEDGE_LEAF_MAX_BYTES)
        );
        assert!(
            structure
                .chunks
                .iter()
                .all(|chunk| chunk.node.parent_node_id == expected_parent)
        );
        assert_eq!(
            structure
                .chunks
                .iter()
                .map(|chunk| chunk.text.as_str())
                .collect::<String>(),
            decoded.text
        );
        let mut expected_start = 0_u64;
        for chunk in &structure.chunks {
            assert_eq!(
                chunk.node.source_locator.normalized_start_byte,
                expected_start
            );
            expected_start = chunk.node.source_locator.normalized_end_byte;
        }
        assert_eq!(expected_start, decoded.text.len() as u64);
    }

    #[test]
    fn nested_narrative_parents_store_labels_not_duplicate_descendant_text() {
        let text = "卷 一\n卷序。\n章 一\n正文甲。\n\n章 二\n正文乙。\n";
        let decoded = decode_stage3_text(
            "novel.txt",
            ResourceBoundaryKind::SingleFile,
            text.as_bytes(),
            RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
        )
        .expect("decoded narrative");
        let definition = builtin_stage3_slice_classifications()
            .into_iter()
            .find(|item| item.classification_id == RESOURCE_STAGE3_NARRATIVE_CLASSIFICATION_ID)
            .expect("narrative definition");
        let plan = ResourceStage3SliceToolPlan {
            classification_id: RESOURCE_STAGE3_NARRATIVE_CLASSIFICATION_ID.to_owned(),
            plan: ResourceStage3SliceToolPlanKind::NarrativeHierarchy(
                ResourceStage3NarrativeSlicePlan {
                    heading_rules: vec![
                        ResourceStage3HeadingRule {
                            rule_id: "volume".to_owned(),
                            node_kind: ResourceStage3NodeKind::Volume,
                            hierarchy_depth: 1,
                            max_title_chars: 80,
                            matcher: ResourceStage3HeadingMatcher::LiteralPrefix {
                                prefix: "卷 ".to_owned(),
                            },
                        },
                        ResourceStage3HeadingRule {
                            rule_id: "chapter".to_owned(),
                            node_kind: ResourceStage3NodeKind::Chapter,
                            hierarchy_depth: 2,
                            max_title_chars: 80,
                            matcher: ResourceStage3HeadingMatcher::LiteralPrefix {
                                prefix: "章 ".to_owned(),
                            },
                        },
                    ],
                    scene_markers: Vec::new(),
                },
            ),
        };
        let preview =
            preview_stage3_slicing("nested-session", "clean-copy", &decoded, &definition, &plan)
                .expect("narrative preview");
        let structure = apply_stage3_slice_preview(&decoded, &definition, &preview)
            .expect("narrative apply")
            .structure;
        let metadata = structure
            .chunks
            .iter()
            .map(|chunk| {
                (
                    chunk.node.node_id.clone(),
                    ResourceStage3SliceSemanticMetadata {
                        node_id: chunk.node.node_id.clone(),
                        summary: "叙事片段。".to_owned(),
                        tags: vec!["叙事".to_owned()],
                        attributes: json!({}),
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        let request = build_ingest_request(
            &Stage3KnowledgeIndexCommand {
                session_id: "nested-session".to_owned(),
                body_artifact_id: "clean-copy".to_owned(),
                workspace_id: "workspace-main".to_owned(),
                source_kind: XingshiKnowledgeMaterialSourceKind::LocalItem,
                source_key: "local:resource:1:item:novel".to_owned(),
                source_revision: "credential-1".to_owned(),
                resource_id: Some(1),
                item_id: Some("novel".to_owned()),
                credential_revision: Some(1),
                source_sha256: decoded.original_sha256.clone(),
                cleaned_copy_ref: "novel-auto-cleaned-copy.txt".to_owned(),
                classification_id: RESOURCE_STAGE3_NARRATIVE_CLASSIFICATION_ID.to_owned(),
                ingest_id: "stage3-ingest-nested".to_owned(),
                indexed_at_unix_ms: 10,
            },
            &decoded,
            &definition,
            &preview.summary,
            &structure,
            &metadata,
        )
        .expect("formal handoff");
        request.validate().expect("valid material request");

        let structural = request
            .entries
            .iter()
            .filter(|entry| matches!(entry.node_type.as_str(), "volume" | "chapter"))
            .collect::<Vec<_>>();
        assert!(!structural.is_empty());
        assert!(
            structural
                .iter()
                .all(|entry| entry.content_text == entry.title)
        );
        assert!(
            structural
                .iter()
                .all(|entry| !entry.content_text.contains("正文"))
        );
    }

    #[test]
    fn missing_ocr_adapter_is_explicitly_unsupported() {
        let mut ocr = UnsupportedStage3KnowledgeOcr;
        let error = prepare_stage3_knowledge_text(
            Stage3KnowledgeSourceInput::OcrImage {
                file_name: "scan.png",
                bytes: b"not-read-by-the-missing-adapter",
            },
            1024,
            &mut ocr,
        )
        .expect_err("missing OCR adapter");
        assert_eq!(error.kind(), Stage3KnowledgeIndexErrorKind::Unsupported);
        assert_eq!(error.code(), "resource.stage3.ocr_adapter_unavailable");
    }

    #[test]
    fn builtin_canvas_includes_semantic_metadata_node() {
        for definition in builtin_stage3_slice_classifications() {
            assert!(definition.nodes.iter().any(|node| {
                node.kind
                    == yichen_contracts::ResourceStage3SlicePipelineNodeKind::LlmSemanticMetadata
            }));
            definition.validate().expect("builtin DAG");
        }
    }

    #[test]
    fn database_suffix_router_is_sorted_unique_and_keeps_pdf_on_the_probe_reader() {
        assert!(
            DATABASE_READER_ROUTES
                .windows(2)
                .all(|pair| pair[0].extension < pair[1].extension)
        );
        assert_eq!(
            classify_stage3_knowledge_input("manual.PDF"),
            Stage3KnowledgeInputRoute::ExtractDocument
        );
        assert_eq!(
            classify_stage3_knowledge_input("scan.png"),
            Stage3KnowledgeInputRoute::OcrImage
        );
        assert_eq!(
            classify_stage3_knowledge_input("notes.md"),
            Stage3KnowledgeInputRoute::DirectText
        );
        assert_eq!(
            classify_stage3_knowledge_input("archive.zip"),
            Stage3KnowledgeInputRoute::Unsupported
        );
    }

    #[derive(Default)]
    struct FakePackageSource {
        reads: usize,
    }

    impl Stage3KnowledgeBatchSourcePort for FakePackageSource {
        fn read_package(
            &mut self,
            selection: &ResourceStage3KnowledgeBatchSelection,
        ) -> Result<Stage3KnowledgePackageSnapshot, Stage3KnowledgeBatchSourceError> {
            self.reads += 1;
            if let ResourceStage3KnowledgeBatchSelection::External { .. } = selection {
                return Ok(Stage3KnowledgePackageSnapshot {
                    selection: selection.clone(),
                    targets: vec![Stage3KnowledgePackageTarget {
                        source_key: "external:bilibili:20".to_owned(),
                        source_revision: "external-revision-20".to_owned(),
                        resource_id: None,
                        identity: ResourceStage3KnowledgeBatchTargetIdentity::External {
                            module_resource_id: 20,
                        },
                        credential_revision: None,
                        file_name: "external.txt".to_owned(),
                    }],
                });
            }
            Ok(Stage3KnowledgePackageSnapshot {
                selection: selection.clone(),
                targets: vec![
                    Stage3KnowledgePackageTarget {
                        source_key: "local:resource:1:item:a".to_owned(),
                        source_revision: "revision-a".to_owned(),
                        resource_id: Some(1),
                        identity: ResourceStage3KnowledgeBatchTargetIdentity::Local {
                            item_id: Some("item-a".to_owned()),
                        },
                        credential_revision: Some(1),
                        file_name: "a.txt".to_owned(),
                    },
                    Stage3KnowledgePackageTarget {
                        source_key: "local:resource:1:item:b".to_owned(),
                        source_revision: "revision-b".to_owned(),
                        resource_id: Some(1),
                        identity: ResourceStage3KnowledgeBatchTargetIdentity::Local {
                            item_id: Some("item-b".to_owned()),
                        },
                        credential_revision: Some(1),
                        file_name: "b.exe".to_owned(),
                    },
                    Stage3KnowledgePackageTarget {
                        source_key: "local:resource:1:item:c".to_owned(),
                        source_revision: "revision-c".to_owned(),
                        resource_id: Some(1),
                        identity: ResourceStage3KnowledgeBatchTargetIdentity::Local {
                            item_id: Some("item-c".to_owned()),
                        },
                        credential_revision: Some(1),
                        file_name: "c.png".to_owned(),
                    },
                ],
            })
        }
    }

    struct FakeCompletion;

    impl Stage3KnowledgeBatchCompletionPort for FakeCompletion {
        fn is_completed(
            &mut self,
            source_key: &str,
            _source_revision: &str,
        ) -> Result<bool, Stage3KnowledgeBatchCompletionError> {
            Ok(source_key.ends_with(":a"))
        }
    }

    struct EmptyPackageSource;

    impl Stage3KnowledgeBatchSourcePort for EmptyPackageSource {
        fn read_package(
            &mut self,
            selection: &ResourceStage3KnowledgeBatchSelection,
        ) -> Result<Stage3KnowledgePackageSnapshot, Stage3KnowledgeBatchSourceError> {
            Ok(Stage3KnowledgePackageSnapshot {
                selection: selection.clone(),
                targets: Vec::new(),
            })
        }
    }

    #[test]
    fn empty_whole_package_is_rejected_before_task_creation() {
        let mut planner = Stage3KnowledgeBatchPlanner::new(EmptyPackageSource, FakeCompletion);
        let error = planner
            .start(
                ResourceStage3KnowledgeBatchStartRequest {
                    selections: vec![ResourceStage3KnowledgeBatchSelection::Local {
                        entry_id: "empty-entry".to_owned(),
                        selected_item_ids: None,
                    }],
                    reindex: false,
                },
                9,
            )
            .expect_err("an empty package cannot start database indexing");
        assert_eq!(error.code(), "resource.database_index.items_missing");
    }

    #[test]
    fn database_gate_rejects_completed_or_unsupported_items_and_allows_reindex() {
        let mut planner =
            Stage3KnowledgeBatchPlanner::new(FakePackageSource::default(), FakeCompletion);
        let completed = planner
            .start(
                ResourceStage3KnowledgeBatchStartRequest {
                    selections: vec![ResourceStage3KnowledgeBatchSelection::Local {
                        entry_id: "entry-1".to_owned(),
                        selected_item_ids: Some(vec!["item-a".to_owned()]),
                    }],
                    reindex: false,
                },
                10,
            )
            .expect_err("completed items require the explicit reindex action");
        assert_eq!(
            completed.code(),
            "resource.database_index.already_completed"
        );

        let selected_reindex = planner
            .start(
                ResourceStage3KnowledgeBatchStartRequest {
                    selections: vec![ResourceStage3KnowledgeBatchSelection::Local {
                        entry_id: "entry-1".to_owned(),
                        selected_item_ids: Some(vec!["item-a".to_owned()]),
                    }],
                    reindex: true,
                },
                11,
            )
            .expect("selected reindex batch");
        assert_eq!(selected_reindex.packages[0].queued_count, 1);
        assert_eq!(
            selected_reindex.packages[0].targets[0].disposition,
            ResourceStage3KnowledgeTargetDisposition::Queued
        );
        assert!(
            selected_reindex.packages[0].targets[1..]
                .iter()
                .all(|target| {
                    target.disposition
                        == ResourceStage3KnowledgeTargetDisposition::ExcludedNotSelected
                })
        );

        let selected_unsupported = planner
            .start(
                ResourceStage3KnowledgeBatchStartRequest {
                    selections: vec![ResourceStage3KnowledgeBatchSelection::Local {
                        entry_id: "entry-1".to_owned(),
                        selected_item_ids: Some(vec!["item-b".to_owned()]),
                    }],
                    reindex: false,
                },
                12,
            )
            .expect_err("unsupported items must not create tasks");
        assert_eq!(
            selected_unsupported.code(),
            "resource.database_index.unsupported_item"
        );

        let supported = planner
            .start(
                ResourceStage3KnowledgeBatchStartRequest {
                    selections: vec![ResourceStage3KnowledgeBatchSelection::Local {
                        entry_id: "entry-1".to_owned(),
                        selected_item_ids: Some(vec!["item-c".to_owned()]),
                    }],
                    reindex: false,
                },
                13,
            )
            .expect("supported, unindexed item");
        assert_eq!(supported.packages[0].queued_count, 1);
        assert_eq!(
            supported.packages[0]
                .targets
                .iter()
                .find(|target| {
                    target.identity
                        == ResourceStage3KnowledgeBatchTargetIdentity::Local {
                            item_id: Some("item-c".to_owned()),
                        }
                })
                .expect("selected item")
                .disposition,
            ResourceStage3KnowledgeTargetDisposition::Queued
        );
    }
}
