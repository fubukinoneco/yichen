//! Frozen, model-visible Workbench request construction for direct Stage 1.
//!
//! This is deliberately a pure adapter.  It does not submit a run, store a
//! token, inspect a path, or infer business data from ordinary model text.
//! Desktop code may use its result to call the existing public `llm.run.*`
//! port after it has persisted a matching prepared binding.

use sha2::{Digest, Sha256};
use yichen_contracts::{
    LLM_WORKBENCH_RUN_SCHEMA_VERSION, LlmToolboxRoute, LlmWorkbenchRunSubmitRequest,
    LlmWorkbenchToolPackageRef, RESOURCE_STAGE1_TOOL_PACKAGE_DIGEST,
    RESOURCE_STAGE1_TOOL_PACKAGE_ID, RESOURCE_STAGE1_TOOL_PACKAGE_VERSION,
    ResourceStage1PendingFactTarget, ResourceStage1RunBinding, ResourceStage1RunBindingStage,
    ResourceStage1Session, ResourceStage1SessionStage,
};

use crate::stage1_direct_prompts::{
    ResourceStage1DirectPromptInput, ResourceStage1DirectPromptKind,
    render_stage1_direct_prompt_from_catalog,
};

use super::errors::{error, error_at};
use super::{Stage1DirectError, Stage1DirectErrorKind, Stage1FrozenFieldCatalog};

/// The fixed Workbench capability used only to expose the current Stage 1 tools to
/// a run whose desktop host route has already been registered.
pub const RESOURCE_STAGE1_DIRECT_WORKBENCH_CAPABILITY: &str = "resource_classification";
pub const RESOURCE_STAGE1_DIRECT_BOUNDARY_TOOL_BUDGET: u64 = 32;
pub const RESOURCE_STAGE1_DIRECT_FACT_TOOL_BUDGET: u64 = 12;

/// All data here is frozen or host-derived.  In particular, there is no raw
/// source path, private token, source fence, owner ID, or model-supplied table
/// selector in the final public Workbench request.
pub struct Stage1DirectWorkbenchRunInput<'a> {
    pub session: &'a ResourceStage1Session,
    pub binding_stage: ResourceStage1RunBindingStage,
    pub public_run_id: &'a str,
    pub route: &'a LlmToolboxRoute,
    /// Frozen by the accepted parent batch and projected through the durable
    /// runtime snapshot. It is never read from mutable scheme settings here.
    pub max_output_tokens: u32,
    pub target: Option<&'a ResourceStage1PendingFactTarget>,
    /// A host-derived, human-readable description of the current candidate.
    /// It must not be a raw filesystem location.
    pub target_summary: Option<&'a str>,
}

/// The exact public request plus stable digests that must be copied into the
/// prepared binding before it becomes eligible for `llm.run.submit`.
#[derive(Clone, Debug, PartialEq)]
pub struct Stage1DirectWorkbenchRunPlan {
    pub request: LlmWorkbenchRunSubmitRequest,
    pub prompt_sha256: String,
    pub input_sha256: String,
}

/// Builds one bounded direct-write A, B, or C request from the session's
/// frozen prompt, field and classification catalogs.
pub fn plan_stage1_direct_workbench_run(
    input: Stage1DirectWorkbenchRunInput<'_>,
) -> Result<Stage1DirectWorkbenchRunPlan, Stage1DirectError> {
    input
        .session
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
    if input.public_run_id.trim().is_empty() {
        return Err(error_at(
            Stage1DirectErrorKind::InvalidBinding,
            "public_run_id",
        ));
    }
    if input.max_output_tokens == 0 {
        return Err(error_at(
            Stage1DirectErrorKind::InvalidPolicy,
            "max_output_tokens",
        ));
    }

    let goal = match input.binding_stage {
        ResourceStage1RunBindingStage::Boundary => {
            if input.session.stage != ResourceStage1SessionStage::Boundary || input.target.is_some()
            {
                return Err(error(Stage1DirectErrorKind::InvalidTransition));
            }
            render_stage1_direct_prompt_from_catalog(
                &input.session.direct_prompt_catalog,
                ResourceStage1DirectPromptKind::Boundary,
                None,
            )
            .map_err(|_| error(Stage1DirectErrorKind::InvalidPolicy))?
        }
        ResourceStage1RunBindingStage::Research | ResourceStage1RunBindingStage::Verification => {
            if !stage_allows_binding(input.session.stage, input.binding_stage) {
                return Err(error(Stage1DirectErrorKind::InvalidTransition));
            }
            let target = input
                .target
                .ok_or_else(|| error_at(Stage1DirectErrorKind::TargetMismatch, "target"))?;
            validate_target(input.session, input.binding_stage, target)?;
            let target_summary = input
                .target_summary
                .ok_or_else(|| error_at(Stage1DirectErrorKind::InvalidPolicy, "target_summary"))?;
            let field_catalog = Stage1FrozenFieldCatalog::from_session(input.session)?;
            let fields = field_catalog
                .fields_for_target(target)?
                .into_iter()
                .map(|frozen| frozen.field.clone())
                .collect::<Vec<_>>();
            let classifications =
                field_catalog.classification_definitions_for_target(target.target_kind);
            let kind = match input.binding_stage {
                ResourceStage1RunBindingStage::Research => ResourceStage1DirectPromptKind::Fact,
                ResourceStage1RunBindingStage::Verification => {
                    ResourceStage1DirectPromptKind::Verification
                }
                ResourceStage1RunBindingStage::Boundary => unreachable!("handled above"),
            };

            render_stage1_direct_prompt_from_catalog(
                &input.session.direct_prompt_catalog,
                kind,
                Some(&ResourceStage1DirectPromptInput {
                    target_summary,
                    fields: &fields,
                    classifications: &classifications,
                }),
            )
            .map_err(|_| error(Stage1DirectErrorKind::InvalidPolicy))?
        }
    };

    let prompt_sha256 = sha256(goal.as_bytes());
    let (features, tool_budget) = match input.binding_stage {
        // A only interprets the host-provided directory snapshot.  It must
        // never request a network-capable Workbench run.
        ResourceStage1RunBindingStage::Boundary => (
            serde_json::json!({
                "thinking": false,
            }),
            RESOURCE_STAGE1_DIRECT_BOUNDARY_TOOL_BUDGET,
        ),
        // Fact research may search when it needs external evidence. Search is
        // not a completion gate: an explicit uncertain LLM result is valid.
        ResourceStage1RunBindingStage::Research | ResourceStage1RunBindingStage::Verification => (
            serde_json::json!({
                "thinking": false,
                "web_search": true,
            }),
            RESOURCE_STAGE1_DIRECT_FACT_TOOL_BUDGET,
        ),
    };
    let request = LlmWorkbenchRunSubmitRequest {
        schema_version: LLM_WORKBENCH_RUN_SCHEMA_VERSION.to_owned(),
        run_id: input.public_run_id.to_owned(),
        goal,
        execution_profile: Default::default(),
        context: None,
        task_files: Vec::new(),
        asset_bindings: Vec::new(),
        channel_id: Some(input.route.channel_id.clone()),
        model_id: Some(input.route.model_id.clone()),
        definition_fingerprint: Some(input.route.definition_fingerprint.clone()),
        required_capabilities: vec![RESOURCE_STAGE1_DIRECT_WORKBENCH_CAPABILITY.to_owned()],
        parameters: serde_json::json!({
            "tool_budget": tool_budget,
            "max_output_tokens": input.max_output_tokens,
            "features": features,
        }),
        tool_packages: vec![LlmWorkbenchToolPackageRef {
            package_id: RESOURCE_STAGE1_TOOL_PACKAGE_ID.to_owned(),
            package_version: RESOURCE_STAGE1_TOOL_PACKAGE_VERSION,
            package_digest: RESOURCE_STAGE1_TOOL_PACKAGE_DIGEST.to_owned(),
        }],
    };
    request
        .validate_stage1_direct()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidPolicy))?;
    let input_sha256 = sha256(
        &serde_json::to_vec(&request).map_err(|_| error(Stage1DirectErrorKind::InvalidPolicy))?,
    );

    Ok(Stage1DirectWorkbenchRunPlan {
        request,
        prompt_sha256,
        input_sha256,
    })
}

/// Verifies that the persisted prepared binding still represents the exact
/// request about to be submitted.  A caller must perform this before exposing
/// a host route, so a stale prompt, route or target cannot acquire tools.
pub fn validate_stage1_direct_binding_for_workbench_plan(
    binding: &ResourceStage1RunBinding,
    plan: &Stage1DirectWorkbenchRunPlan,
) -> Result<(), Stage1DirectError> {
    binding
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidBinding))?;
    if binding.public_run_id != plan.request.run_id
        || binding.prompt_sha256 != plan.prompt_sha256
        || binding.input_sha256 != plan.input_sha256
    {
        return Err(error(Stage1DirectErrorKind::InvalidBinding));
    }
    Ok(())
}

fn stage_allows_binding(
    session_stage: ResourceStage1SessionStage,
    binding_stage: ResourceStage1RunBindingStage,
) -> bool {
    match binding_stage {
        ResourceStage1RunBindingStage::Boundary => {
            session_stage == ResourceStage1SessionStage::Boundary
        }
        ResourceStage1RunBindingStage::Research => {
            session_stage == ResourceStage1SessionStage::Research
        }
        // C tasks can be started while the session is still aggregating B
        // outcomes, and continue after it has entered the C wave.
        ResourceStage1RunBindingStage::Verification => matches!(
            session_stage,
            ResourceStage1SessionStage::Research | ResourceStage1SessionStage::Verification
        ),
    }
}

fn validate_target(
    session: &ResourceStage1Session,
    stage: ResourceStage1RunBindingStage,
    target: &ResourceStage1PendingFactTarget,
) -> Result<(), Stage1DirectError> {
    target
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::TargetMismatch))?;
    if target.session_id != session.session_id
        || target.generation != session.generation
        || session.confirmed_draft_revision != Some(target.source_draft_revision)
    {
        return Err(error(Stage1DirectErrorKind::TargetMismatch));
    }
    if matches!(stage, ResourceStage1RunBindingStage::Boundary) {
        return Err(error(Stage1DirectErrorKind::StageMismatch));
    }
    Ok(())
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use yichen_contracts::{
        LlmToolboxRoute, ResourceStage1RunBindingState, ResourceStage1SessionStage,
    };

    use super::*;
    use crate::stage1_direct::test_fixtures;

    fn route() -> LlmToolboxRoute {
        LlmToolboxRoute {
            channel_id: "openai".to_owned(),
            model_id: "model_1".to_owned(),
            definition_fingerprint: test_fixtures::digest('f'),
        }
    }

    #[test]
    fn boundary_request_has_no_protected_context_or_legacy_schema() {
        let session = test_fixtures::session(ResourceStage1SessionStage::Boundary);
        let plan = plan_stage1_direct_workbench_run(Stage1DirectWorkbenchRunInput {
            session: &session,
            binding_stage: ResourceStage1RunBindingStage::Boundary,
            public_run_id: "run_boundary",
            route: &route(),
            max_output_tokens: 1_024,
            target: None,
            target_summary: None,
        })
        .expect("boundary plan");

        assert_eq!(
            plan.request.required_capabilities,
            vec![RESOURCE_STAGE1_DIRECT_WORKBENCH_CAPABILITY.to_owned()]
        );
        assert_eq!(plan.request.context, None);
        assert!(plan.request.task_files.is_empty());
        assert_eq!(
            plan.request.parameters["max_output_tokens"],
            serde_json::json!(1_024)
        );
        assert_eq!(
            plan.request.parameters["tool_budget"],
            serde_json::json!(32)
        );
        assert!(plan.request.parameters.get("timeout_ms").is_none());
        assert_eq!(
            plan.request.parameters["features"],
            serde_json::json!({"thinking": false})
        );
        assert!(plan.request.parameters["features"]["web_search"].is_null());
        let encoded = serde_json::to_string(&plan.request).expect("request encodes");
        assert!(!encoded.contains("private_token"));
        assert!(!encoded.contains(&session.source_fence_sha256));
        assert!(!plan.request.goal.contains("response_schema"));
    }

    #[test]
    fn fact_request_uses_frozen_target_scope_and_matches_prepared_binding() {
        let session = test_fixtures::session(ResourceStage1SessionStage::Research);
        let target = test_fixtures::target(
            yichen_contracts::ResourceStage1ResearchStatus::Queued,
            yichen_contracts::ResourceStage1VerificationStatus::NotStarted,
        );
        let route = route();
        let plan = plan_stage1_direct_workbench_run(Stage1DirectWorkbenchRunInput {
            session: &session,
            binding_stage: ResourceStage1RunBindingStage::Research,
            public_run_id: "run_research",
            route: &route,
            max_output_tokens: 1_024,
            target: Some(&target),
            target_summary: Some("当前资源项：示例资源包"),
        })
        .expect("research plan");
        assert!(plan.request.goal.contains("Title：Official title"));
        assert!(plan.request.goal.contains("resource.package | 资源包"));
        assert!(!plan.request.goal.contains("resource.document |"));
        assert_eq!(
            plan.request.parameters["features"],
            serde_json::json!({"thinking": false, "web_search": true})
        );
        assert_eq!(
            plan.request.parameters["tool_budget"],
            serde_json::json!(12)
        );
        assert!(
            plan.request
                .goal
                .contains(r#"{"field_id":"...","value":"暂无","dirty":2,"source":"暂无"}"#)
        );
        assert!(plan.request.goal.contains("没有合法来源时 source=\"暂无\""));
        assert!(!plan.request.goal.contains(r#""value":null"#));

        let mut binding =
            test_fixtures::binding(ResourceStage1RunBindingStage::Research, "target_1");
        binding.state = ResourceStage1RunBindingState::Prepared;
        binding.prompt_sha256 = plan.prompt_sha256.clone();
        binding.input_sha256 = plan.input_sha256.clone();
        validate_stage1_direct_binding_for_workbench_plan(&binding, &plan)
            .expect("prepared binding matches request");

        binding.input_sha256 = test_fixtures::digest('0');
        assert!(validate_stage1_direct_binding_for_workbench_plan(&binding, &plan).is_err());
    }

    #[test]
    fn current_workflow_does_not_create_an_independent_verification_run() {
        let session = test_fixtures::session(ResourceStage1SessionStage::Research);
        let target = test_fixtures::target(
            yichen_contracts::ResourceStage1ResearchStatus::Queued,
            yichen_contracts::ResourceStage1VerificationStatus::NotStarted,
        );

        let error = plan_stage1_direct_workbench_run(Stage1DirectWorkbenchRunInput {
            session: &session,
            binding_stage: ResourceStage1RunBindingStage::Verification,
            public_run_id: "run_verification",
            route: &route(),
            max_output_tokens: 1_024,
            target: Some(&target),
            target_summary: Some("当前资源项"),
        })
        .expect_err("the rebuilt workflow has no independent verification prompt slot");

        assert_eq!(error.kind(), Stage1DirectErrorKind::InvalidPolicy);
    }

    #[test]
    fn fact_request_rejects_a_target_from_another_generation() {
        let session = test_fixtures::session(ResourceStage1SessionStage::Research);
        let mut target = test_fixtures::target(
            yichen_contracts::ResourceStage1ResearchStatus::Queued,
            yichen_contracts::ResourceStage1VerificationStatus::NotStarted,
        );
        target.generation = 2;
        assert!(
            plan_stage1_direct_workbench_run(Stage1DirectWorkbenchRunInput {
                session: &session,
                binding_stage: ResourceStage1RunBindingStage::Research,
                public_run_id: "run_research",
                route: &route(),
                max_output_tokens: 1_024,
                target: Some(&target),
                target_summary: Some("current target"),
            })
            .is_err()
        );
    }
}
