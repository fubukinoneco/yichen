//! Pure Stage 1 direct-write workflow rules.
//!
//! This module owns no database connection, filesystem path, LLM client, or
//! owner lookup. Adapters inject trusted identity/fence context and implement
//! persistence through narrow traits, so model input can never select a table,
//! SQL statement, path, or owner.

mod binding_factory;
mod boundary_tools;
mod errors;
mod fact_tools;
mod orchestrator;
mod pending_repository;
mod policy;
mod published_roster;
mod review_projection;
mod review_queue;
mod run_binding;
mod scheduler;
mod session;
mod target_summary;
mod verification_tools;
mod workbench_reconciliation;
mod workbench_request;
mod workflow_definition;

pub use binding_factory::{
    RESOURCE_STAGE1_DIRECT_BOUNDARY_TARGET_ID, Stage1DirectBindingFactoryInput,
    Stage1DirectPreparedBinding, prepare_stage1_direct_binding,
};
pub use errors::{Stage1DirectError, Stage1DirectErrorKind};
pub use orchestrator::{
    Stage1ResearchTargetProjection, all_targets_ready_for_review, begin_research_target,
    begin_verification_target, confirm_research_target, confirm_verification_target,
    materialize_research_targets,
};
pub(crate) use pending_repository::advance_stage1_read_coverage;
pub use pending_repository::{
    Stage1DirectToolService, Stage1PendingCommit, Stage1PendingMutation, Stage1PendingMutationBody,
    Stage1PendingRepository, Stage1PendingToolSnapshot, Stage1ReadCoverage,
    Stage1ReadCoverageAdvance, Stage1ReadCoverageStream, Stage1StoredToolReceipt,
};
pub use policy::{
    Stage1FieldScopeSource, Stage1FrozenField, Stage1FrozenFieldCatalog,
    Stage1FrozenFieldProvenance, Stage1ResearchTargetKind,
};
pub use published_roster::{
    Stage1DirectFormalProjectionState, Stage1DirectPublishedRoster,
    Stage1DirectPublishedRosterEntry, Stage1DirectPublishedRosterError,
    Stage1DirectPublishedRosterErrorKind, project_stage1_direct_formal_projection_state,
    project_stage1_direct_published_roster, read_stage1_direct_formal_projection_state,
    read_stage1_direct_published_roster,
};
pub(crate) use published_roster::{
    project_stage1_direct_catalog_document, project_stage1_direct_catalog_document_for_items,
    refresh_stage1_direct_catalog_technical_facts, stage1_direct_catalog_projection_matches_roster,
    stage1_direct_published_section_matches_formal_item,
};
pub use review_projection::{
    project_stage1_direct_cancellation_review, project_stage1_direct_review,
};
pub use review_queue::{
    RESOURCE_STAGE1_DIRECT_PENDING_REVIEW_SCHEMA_ID,
    RESOURCE_STAGE1_DIRECT_PENDING_REVIEW_SCHEMA_VERSION,
    RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID, Stage1DirectPendingReviewPayload,
    Stage1DirectReviewDecisionProjection, Stage1DirectReviewDisposition,
    Stage1DirectReviewReference, Stage1DirectStructureDecisionProjection,
    apply_stage1_direct_review_decision, apply_stage1_direct_structure_decision,
    save_stage1_direct_structure_draft, stage1_direct_review_automatic_sha256,
    stage1_direct_review_unit_id, stage1_direct_structure_automatic_sha256,
};
pub(crate) use run_binding::finalize_binding_from_tool_receipt;
pub use run_binding::{
    Stage1BindingCommand, Stage1BindingLifecycle, Stage1BindingSnapshot, Stage1BindingStage,
    Stage1BindingState, Stage1RunBindingStore, Stage1ToolAuthorization,
    Stage1WorkbenchTerminalState, authorize_tool_context, authorize_trusted_tool_call,
};
pub use scheduler::{
    Stage1DirectScheduleAction, Stage1DirectScheduleSnapshot, next_stage1_direct_schedule_action,
};
pub use session::{
    Stage1SessionCommand, Stage1SessionLifecycle, Stage1SessionSnapshot, Stage1SessionStage,
    Stage1SessionStatus, Stage1SessionStore, Stage1TargetGate,
};
pub use target_summary::build_stage1_direct_target_summary;
pub use workbench_reconciliation::{
    RESOURCE_STAGE1_WORKBENCH_FAILED_CODE, RESOURCE_STAGE1_WORKBENCH_FINALIZE_MISSING_CODE,
    Stage1BindingReconciliationTransition, Stage1WorkbenchRunDisposition,
    Stage1WorkbenchRunObservation, Stage1WorkbenchRunReconciliation,
    reconcile_stage1_workbench_run, reconcile_stage1_workbench_run_observation,
};
pub use workbench_request::{
    RESOURCE_STAGE1_DIRECT_BOUNDARY_TOOL_BUDGET, RESOURCE_STAGE1_DIRECT_FACT_TOOL_BUDGET,
    RESOURCE_STAGE1_DIRECT_WORKBENCH_CAPABILITY, Stage1DirectWorkbenchRunInput,
    Stage1DirectWorkbenchRunPlan, plan_stage1_direct_workbench_run,
    validate_stage1_direct_binding_for_workbench_plan,
};
pub use workflow_definition::{
    RESOURCE_STAGE1_DIRECT_CUSTOM_FIELD_PREFIX, RESOURCE_STAGE1_DIRECT_ENGINE_ID,
    RESOURCE_STAGE1_DIRECT_FIELD_APPLICABILITY_SCHEMA_ID,
    RESOURCE_STAGE1_DIRECT_FROZEN_POLICY_SCHEMA_ID,
    RESOURCE_STAGE1_DIRECT_ITEMIZATION_POLICY_SCHEMA_ID, RESOURCE_STAGE1_DIRECT_WORKFLOW_REVISION,
    Stage1WorkflowDefinition, stage1_direct_custom_field_contracts,
    stage1_direct_frozen_session_policy, stage1_direct_itemization_policy,
    stage1_direct_pipeline_field_catalog, stage1_direct_pipeline_target_field_catalog,
    stage1_workflow_presentation,
};

#[cfg(test)]
pub(crate) use pending_repository::{test_fixtures, test_support};
mod structure_task;
pub use structure_task::{ResourceStructureSessionBuildInput, build_resource_structure_session};
