//! Stage 2 resource-index domain logic.
//!
//! This module is intentionally independent from the resource-manager and
//! external-resource adapters. Persistence and desktop wiring can implement
//! the small traits exposed here without changing the pipeline semantics.

mod error;
mod execution_service;
mod internal_operation;
mod pipeline;
mod postgres_execution_store;
mod prompt;
mod runtime;
mod seeds;
mod tool_service;

pub use error::{Stage2DomainError, Stage2DomainErrorKind};
pub use execution_service::{
    RESOURCE_STAGE2_MAX_WRITER_RUN_ID_BYTES, RESOURCE_STAGE2_WORKBENCH_BINDING_TTL_MS,
    Stage2ExecutionContextPort, Stage2ExecutionService, Stage2ExecutionStore,
    Stage2ReviewCommitPort, Stage2TickOutcome, Stage2TickTrigger, Stage2WorkbenchPort,
    Stage2WorkbenchRunSnapshot, Stage2WorkbenchRunState, Stage2WorkbenchSubmission,
};
pub use internal_operation::{
    Stage2InternalNodeResult, Stage2InternalOperation, Stage2InternalOperationContext,
    Stage2InternalOperationRegistry, Stage2Policy, Stage2PolicyEvaluator, Stage2PolicyRegistry,
    execute_stage2_internal_node, validate_stage2_runtime_capabilities,
};
pub use pipeline::{
    RESOURCE_STAGE1_PUBLICATION_STAGE_ID, RESOURCE_STAGE2_PUBLICATION_STAGE_ID,
    ResolvedStage2Pipeline, Stage2ClassificationOption, Stage2ClassificationOptionTone,
    materialize_stage2_pipeline_for_stage1, resolve_stage2_pipeline,
    resolve_stage2_pipeline_for_stage1, revise_stage2_pipeline_prompt_goal,
    stage1_classification_catalog_version_key, stage2_all_pipeline_fields,
    stage2_classification_options, stage2_topological_order, validate_stage2_catalogs,
    validate_stage2_classification_catalog_for_storage, validate_stage2_field_values,
    validate_stage2_pipeline, validate_stage2_pipeline_catalog_for_storage,
    validate_stage2_pipeline_coverage_for_stage1,
};
pub use postgres_execution_store::PostgresStage2ExecutionStore;
pub use prompt::{Stage2PromptCompileInput, Stage2PromptSection, compile_stage2_prompt};
#[cfg(test)]
pub(crate) use runtime::test_stage2_fact_context;
pub use runtime::{
    Stage2CancellationPlan, Stage2CleanupCounts, Stage2LlmRunGateway, Stage2RunOutcome,
    Stage2RunWriteStore, Stage2RuntimeAction, begin_stage2_cancellation,
    commit_stage2_ready_for_review, finish_stage2_cancellation,
    freeze_stage2_session_after_restart, freeze_stage2_session_for_source_change,
    mark_stage2_node_skipped, mark_stage2_node_started, next_stage2_runtime_action,
    pause_stage2_session, prepare_next_stage2_generation, prepare_stage2_session,
    reconcile_stage2_run, reset_failed_stage2_node, resume_stage2_session, start_stage2_session,
    validate_stage2_session_snapshot,
};
pub use seeds::{
    RESOURCE_STAGE2_SEED_ALT_CLASSIFICATION_ID, RESOURCE_STAGE2_SEED_ALT_PIPELINE_ID,
    RESOURCE_STAGE2_SEED_CATALOG_VERSION, RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
    RESOURCE_STAGE2_SEED_DEFAULT_PIPELINE_ID, RESOURCE_STAGE2_SEED_GAME_CLASSIFICATION_ID,
    RESOURCE_STAGE2_SEED_GAME_PIPELINE_ID, RESOURCE_STAGE2_SEED_IMAGE_CLASSIFICATION_ID,
    RESOURCE_STAGE2_SEED_IMAGE_PIPELINE_ID, RESOURCE_STAGE2_SEED_MUSIC_CLASSIFICATION_ID,
    RESOURCE_STAGE2_SEED_MUSIC_PIPELINE_ID, RESOURCE_STAGE2_SEED_PIPELINE_VERSION,
    RESOURCE_STAGE2_SEED_SOFTWARE_CLASSIFICATION_ID, RESOURCE_STAGE2_SEED_SOFTWARE_PIPELINE_ID,
    RESOURCE_STAGE2_SEED_TEXT_CLASSIFICATION_ID, RESOURCE_STAGE2_SEED_TEXT_PIPELINE_ID,
    RESOURCE_STAGE2_SEED_VIDEO_CLASSIFICATION_ID, RESOURCE_STAGE2_SEED_VIDEO_PIPELINE_ID,
    seed_stage2_catalogs, upgrade_builtin_stage2_pipeline_catalog,
    upgrade_legacy_stage2_seed_catalogs,
};
pub use tool_service::{
    Stage2ToolBinding, Stage2ToolService, Stage2ToolStore, Stage2ToolWriteEffect,
};
