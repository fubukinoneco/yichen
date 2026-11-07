//! Structure admission contains no fact fields, classification scheme or model route.
use serde_json::json;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    ResourceIndexExecutionRouteState, ResourceManagerIndexBatch, ResourceManagerIndexRun,
    ResourceStage1ReviewAtomicity, ResourceStage1Session, ResourceStage1SessionStage,
    ResourceStage1SessionStatus, resource_stage1_direct_prompt_catalog_sha256,
};

pub struct ResourceStructureSessionBuildInput<'a> {
    pub owner: &'a str,
    pub batch: &'a ResourceManagerIndexBatch,
    pub run: &'a ResourceManagerIndexRun,
    pub resource_id: u64,
    pub generation: u64,
    pub session_id: String,
    pub source_fence_sha256: String,
    pub now: u64,
}

pub fn build_resource_structure_session(
    input: ResourceStructureSessionBuildInput<'_>,
) -> Result<ResourceStage1Session, &'static str> {
    let ResourceStructureSessionBuildInput {
        owner,
        batch,
        run,
        resource_id,
        generation,
        session_id,
        source_fence_sha256,
        now,
    } = input;
    if !batch.stage1_structure_only
        || batch.execution_snapshot.route_state
            != ResourceIndexExecutionRouteState::WorkbenchManaged
        || batch.pipeline_snapshot.is_some()
        || !batch.custom_fields.is_empty()
    {
        return Err("resource.structure.admission_invalid");
    }
    let catalog = batch
        .stage1_direct_prompt_catalog
        .clone()
        .ok_or("resource.structure.prompt_missing")?;
    let hash = |value: &serde_json::Value| -> Result<String, &'static str> {
        Ok(format!(
            "{:x}",
            Sha256::digest(
                serde_json::to_vec(value).map_err(|_| "resource.structure.serialization_failed")?
            )
        ))
    };
    let policy = super::stage1_direct_itemization_policy();
    let session = ResourceStage1Session {
        session_id,
        owner_id: owner.to_owned(),
        batch_id: batch.batch_id.clone(),
        resource_id,
        generation,
        engine_id: yichen_contracts::RESOURCE_STRUCTURE_TASK_ENGINE_ID.to_owned(),
        stage: ResourceStage1SessionStage::Boundary,
        status: ResourceStage1SessionStatus::Queued,
        paused_from_status: None,
        state_revision: 1,
        root_binding_sha256: hash(
            &json!({"schema_id":"resource.structure.task_binding.v2","owner_id":owner,
            "batch_id":batch.batch_id,"parent_run_id":run.run_id,"resource_id":resource_id,"generation":generation,
            "boundary_policy":policy,"prompt_catalog":catalog,"force":batch.force}),
        )?,
        source_fence_sha256,
        itemization_policy_sha256: hash(&policy)?,
        itemization_policy: policy,
        field_catalog: vec![],
        field_catalog_sha256: hash(&json!([]))?,
        classification_catalog_generation: 1,
        scheme_revision: batch.scheme_revision,
        classification_definitions: vec![],
        classification_catalog_sha256: hash(&json!([]))?,
        prompt_catalog_sha256: resource_stage1_direct_prompt_catalog_sha256(&catalog)
            .map_err(|_| "resource.structure.prompt_invalid")?,
        direct_prompt_catalog: catalog,
        review_atomicity: ResourceStage1ReviewAtomicity::PerItemWithGroupSummaryAfterAllComplete,
        confirmed_draft_revision: None,
        last_error_code: None,
        created_at_unix_ms: now,
        updated_at_unix_ms: now,
    };
    session
        .validate()
        .map_err(|_| "resource.structure.session_invalid")?;
    Ok(session)
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::*;

    fn admission() -> (ResourceManagerIndexBatch, ResourceManagerIndexRun) {
        let batch = ResourceManagerIndexBatch {
            batch_id: "structure-batch".into(),
            prompt: String::new(),
            engine_selector: ResourceIndexBatchEngineSelector::Stage1DirectV1,
            stage1_direct_prompt_catalog: Some(default_resource_stage1_direct_prompt_catalog()),
            execution_mode: ResourceIndexStageExecutionMode::Automatic,
            stage_workflow: None,
            fact_review_rerun: None,
            stage1_direct_target_plan: None,
            fact_reindex_entries: vec![],
            scheme_revision: 1,
            default_max_output_tokens: RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS,
            custom_fields: vec![],
            prompt_catalog: None,
            pipeline_snapshot: None,
            execution_snapshot: ResourceIndexExecutionSnapshot::workbench_managed(),
            resolved_llm_route: None,
            force: false,
            stage1_structure_only: true,
            status: ResourceManagerIndexRunStatus::WaitingForChannel,
            resource_count: 1,
            created_at_unix_ms: 1000,
            updated_at_unix_ms: 1000,
        };
        let run = ResourceManagerIndexRun {
            run_id: "structure-parent".into(),
            batch_id: batch.batch_id.clone(),
            entry_id: "entry-one".into(),
            expected_revision: 1,
            status: ResourceManagerIndexRunStatus::WaitingForChannel,
            error_code: None,
            llm_invocation: None,
            stage1_direct_target_plan: None,
            created_at_unix_ms: 1000,
            updated_at_unix_ms: 1000,
        };
        (batch, run)
    }

    #[test]
    fn structure_admission_has_no_fact_pipeline_or_model_route() {
        let (batch, run) = admission();
        batch.validate().expect("standalone structure admission");
        let session = build_resource_structure_session(ResourceStructureSessionBuildInput {
            owner: "person-one",
            batch: &batch,
            run: &run,
            resource_id: 1,
            generation: 2,
            session_id: "structure-session".into(),
            source_fence_sha256: "a".repeat(64),
            now: 1000,
        })
        .expect("valid structure admission builds a session");
        assert!(session.field_catalog.is_empty());
        assert!(session.classification_definitions.is_empty());
        let mut invalid_fact_stage = session.clone();
        invalid_fact_stage.stage = ResourceStage1SessionStage::Research;
        assert!(invalid_fact_stage.validate().is_err());
        assert!(batch.execution_snapshot.resolved_route.is_none());
        assert!(!batch.execution_snapshot.has_frozen_route());
        assert!(batch.execution_snapshot.has_execution_authority());
        let mut changed = batch.clone();
        changed.execution_snapshot.binding_revision = 99;
        assert!(changed.validate().is_err());
        changed = batch.clone();
        changed.stage1_structure_only = false;
        assert!(changed.validate().is_err());
    }

    #[test]
    fn structure_binding_is_fenced_by_package_and_parent_not_caller_budget() {
        let (mut batch, run) = admission();
        let build = |batch: &ResourceManagerIndexBatch, resource| {
            build_resource_structure_session(ResourceStructureSessionBuildInput {
                owner: "person-one",
                batch,
                run: &run,
                resource_id: resource,
                generation: 2,
                session_id: "structure-session".into(),
                source_fence_sha256: "a".repeat(64),
                now: 1000,
            })
            .expect("valid structure binding inputs build a session")
        };
        let initial = build(&batch, 1);
        batch.default_max_output_tokens *= 2;
        assert_eq!(
            build(&batch, 1).root_binding_sha256,
            initial.root_binding_sha256
        );
        assert_ne!(
            build(&batch, 2).root_binding_sha256,
            initial.root_binding_sha256
        );
    }
}
