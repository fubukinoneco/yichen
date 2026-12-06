//! Pure Stage 3 test-knowledge-base domain logic.
//!
//! This first construction batch deliberately has no database, desktop, UI,
//! or Workbench dependencies. Adapters can persist and execute these stable
//! state, text, candidate, publication and retrieval contracts later.

mod candidate;
mod classification;
mod enrichment;
mod error;
mod knowledge_execution;
mod knowledge_index;
mod ocr;
mod retrieval;
mod slicing;
mod state;
mod structure;
mod text;

pub use candidate::{
    RESOURCE_STAGE3_GATE_AUDIT_COMPLETENESS, RESOURCE_STAGE3_GATE_EVIDENCE_COVERAGE,
    RESOURCE_STAGE3_GATE_NO_UNRESOLVED_EFFECTS, RESOURCE_STAGE3_GATE_RETRIEVAL_PROJECTION,
    RESOURCE_STAGE3_GATE_REVISION_RECONCILIATION, RESOURCE_STAGE3_GATE_SEMANTIC_FINALIZED,
    RESOURCE_STAGE3_GATE_SOURCE_INTEGRITY, RESOURCE_STAGE3_GATE_STRUCTURE_INTEGRITY,
    RESOURCE_STAGE3_GATE_TEXT_NORMALIZATION, RESOURCE_STAGE3_GATE_VERIFICATION_FINALIZED,
    RESOURCE_STAGE3_REQUIRED_READY_ARTIFACTS, RESOURCE_STAGE3_REQUIRED_READY_GATE_IDS,
    build_stage3_candidate_manifest, build_stage3_replacement_session,
    build_stage3_replacement_session_at_generation, build_stage3_review_pending,
    build_stage3_test_corpus, select_stage3_test_corpus_root_artifact, stage3_test_corpus_id,
    validate_stage3_new_candidate_materials,
};
pub use classification::{
    RESOURCE_STAGE3_SLICE_CLASSIFICATION_DIRECTORY, Stage3ClassificationDesignRunSnapshot,
    Stage3ClassificationDesignService, Stage3ClassificationDesignSubmission,
    Stage3ClassificationDesignWorkbenchPort, Stage3ClassificationRegistry,
    Stage3ClassificationRegistryError, Stage3ClassificationRegistryErrorKind,
    Stage3ClassificationWorkbenchError, builtin_stage3_slice_classifications,
    stage3_slice_classification_authoring_prompt,
};
pub use enrichment::{
    Stage3AnalysisArtifactDraft, Stage3AnalysisArtifactTarget, Stage3WorkbenchEnrichment,
    build_stage3_workbench_enrichment, prepare_stage3_analysis_artifact_target,
};
pub use error::{Stage3DomainError, Stage3DomainErrorKind};
pub use knowledge_execution::{
    RESOURCE_DATABASE_INDEX_ADMISSION_BUSY_CODE, RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL,
    RESOURCE_STAGE3_SLICE_CLASSIFICATION_BINDING_MIGRATION_SQL,
    Stage3KnowledgeActiveWorkbenchBinding, Stage3KnowledgeAdmission,
    Stage3KnowledgeAdmissionDisposition, Stage3KnowledgeBindingState, Stage3KnowledgeCancelEvidence,
    Stage3KnowledgeControlGate,
    Stage3KnowledgeExecutionError, Stage3KnowledgeExecutionErrorKind, Stage3KnowledgeTargetClaim,
    Stage3KnowledgeTaskClaim, Stage3KnowledgeWorkbenchBinding,
    stage3_knowledge_snapshot_source_fence,
};
pub use knowledge_index::{
    RESOURCE_STAGE3_SEMANTIC_BATCH_SIZE, Stage3KnowledgeBatchCompletionError,
    Stage3KnowledgeBatchCompletionPort, Stage3KnowledgeBatchPlanner,
    Stage3KnowledgeBatchSourceError, Stage3KnowledgeBatchSourcePort, Stage3KnowledgeIndexCommand,
    Stage3KnowledgeIndexError, Stage3KnowledgeIndexErrorKind, Stage3KnowledgeIndexOutcome,
    Stage3KnowledgeIndexService, Stage3KnowledgeIndexWorkbenchPort, Stage3KnowledgeIngestError,
    Stage3KnowledgeIngestPort, Stage3KnowledgeInputRoute, Stage3KnowledgeOcrError,
    Stage3KnowledgeOcrTextPort, Stage3KnowledgePackageSnapshot, Stage3KnowledgePackageTarget,
    Stage3KnowledgePatternRequest, Stage3KnowledgeSemanticRepair, Stage3KnowledgeSemanticRequest,
    Stage3KnowledgeSliceRef, Stage3KnowledgeSourceInput, Stage3KnowledgeWorkbenchError,
    UnsupportedStage3KnowledgeOcr, classify_stage3_knowledge_input, prepare_stage3_knowledge_text,
    stage3_pattern_recognition_prompt, stage3_semantic_metadata_prompt,
};
pub use ocr::{
    STAGE3_DEEPSEEK_OCR_NVIDIA_GPU_ENGINE_ID, STAGE3_OCR_DEFAULT_MAX_INPUT_BYTES,
    STAGE3_OCR_DEFAULT_MAX_OUTPUT_BYTES, STAGE3_OCR_DEFAULT_MAX_RSS_BYTES, STAGE3_OCR_MAX_TIMEOUT,
    STAGE3_PP_OCRV5_MOBILE_CPU_ENGINE_ID, Stage3OcrCancellationProbe, Stage3OcrCancellationState,
    Stage3OcrExperimentEngine, Stage3OcrExperimentError, Stage3OcrExperimentErrorKind,
    Stage3OcrExperimentLimits, Stage3OcrExperimentRequest, Stage3OcrExperimentService,
    Stage3OcrHostExecution, Stage3OcrHostPort, Stage3OcrWorkerInvocation, SubprocessStage3OcrHost,
    WorkbenchStage3OcrHost,
};
pub(crate) use retrieval::stage3_lexical_query_tokens;
pub use retrieval::{
    Stage3LexicalDocument, Stage3LexicalIndex, Stage3LexicalMatch,
    retain_stage3_query_hits_for_active_corpora,
};
pub use slicing::{
    Stage3AppliedSlices, Stage3SlicePreview, apply_stage3_slice_preview, preview_stage3_slicing,
    validate_stage3_slice_structure,
};
pub use state::{advance_stage3_session, stage3_transition_allowed};
pub use structure::{Stage3StructuredDocument, Stage3TextChunk, build_stage3_structure};
pub use text::{
    RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES, RESOURCE_STAGE3_SUPPORTED_TEXT_EXTENSIONS,
    Stage3DecodedText, Stage3SourceMapEntry, decode_stage3_normalized_utf8_owned,
    decode_stage3_text, stage3_material_source_matches, stage3_text_extension_supported,
};
