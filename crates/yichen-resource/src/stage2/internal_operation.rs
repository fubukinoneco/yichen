use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use yichen_contracts::{
    ResourceIndexPipelineEvidenceRequirement, ResourceIndexPipelineFieldContract,
    ResourceIndexPipelineUnknownPolicy, ResourceStage2CandidateStatus, ResourceStage2FieldWrite,
    ResourceStage2PipelineNode, ResourceStage2PipelineNodeConfig, ResourceStage2Session,
};

use super::{Stage2DomainError, validate_stage2_field_values};

/// Bounded, already-authorized input for one resource-module operation. Internal
/// operations are ordinary local code; they are never exposed as Workbench tools.
pub struct Stage2InternalOperationContext<'a> {
    pub session: &'a ResourceStage2Session,
    pub node: &'a ResourceStage2PipelineNode,
    pub restricted_resource_view: Option<&'a Value>,
    pub upstream_visible_values: &'a BTreeMap<String, Vec<Value>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stage2InternalNodeResult {
    pub fields: Vec<ResourceStage2FieldWrite>,
    pub policy_gate_approved: Option<bool>,
    pub note: String,
}

impl Stage2InternalNodeResult {
    #[must_use]
    pub fn completed(fields: Vec<ResourceStage2FieldWrite>) -> Self {
        Self {
            fields,
            policy_gate_approved: None,
            note: String::new(),
        }
    }
}

pub trait Stage2InternalOperation: Send + Sync {
    fn operation_id(&self) -> &str;
    fn operation_version(&self) -> u32;

    fn execute(
        &self,
        context: &Stage2InternalOperationContext<'_>,
        parameters: &Value,
    ) -> Result<Stage2InternalNodeResult, Stage2DomainError>;
}

pub trait Stage2PolicyEvaluator {
    /// Capability probe used before a session starts. Evaluators that resolve
    /// policies dynamically must still explicitly attest that the ID resolves.
    fn supports(&self, policy_id: &str) -> bool;

    fn evaluate(
        &self,
        policy_id: &str,
        context: &Stage2InternalOperationContext<'_>,
    ) -> Result<Stage2InternalNodeResult, Stage2DomainError>;
}

pub trait Stage2Policy: Send + Sync {
    fn policy_id(&self) -> &str;

    fn evaluate(
        &self,
        context: &Stage2InternalOperationContext<'_>,
    ) -> Result<Stage2InternalNodeResult, Stage2DomainError>;
}

#[derive(Default)]
pub struct Stage2PolicyRegistry {
    policies: BTreeMap<String, Box<dyn Stage2Policy>>,
}

impl Stage2PolicyRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, policy: Box<dyn Stage2Policy>) -> Result<(), Stage2DomainError> {
        let policy_id = policy.policy_id();
        if policy_id.is_empty()
            || !policy_id.is_ascii()
            || policy_id.chars().any(char::is_whitespace)
        {
            return Err(Stage2DomainError::validation(
                "policy requires a plain non-empty ID",
            ));
        }
        if self.policies.contains_key(policy_id) {
            return Err(Stage2DomainError::conflict(
                "policy ID is already registered",
            ));
        }
        self.policies.insert(policy_id.to_owned(), policy);
        Ok(())
    }
}

impl Stage2PolicyEvaluator for Stage2PolicyRegistry {
    fn supports(&self, policy_id: &str) -> bool {
        self.policies.contains_key(policy_id)
    }

    fn evaluate(
        &self,
        policy_id: &str,
        context: &Stage2InternalOperationContext<'_>,
    ) -> Result<Stage2InternalNodeResult, Stage2DomainError> {
        self.policies
            .get(policy_id)
            .ok_or_else(|| {
                Stage2DomainError::not_found(format!("policy {policy_id} is not registered"))
            })?
            .evaluate(context)
    }
}

#[derive(Default)]
pub struct Stage2InternalOperationRegistry {
    operations: BTreeMap<(String, u32), Box<dyn Stage2InternalOperation>>,
}

impl Stage2InternalOperationRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &mut self,
        operation: Box<dyn Stage2InternalOperation>,
    ) -> Result<(), Stage2DomainError> {
        let operation_id = operation.operation_id();
        let operation_version = operation.operation_version();
        if operation_id.is_empty()
            || !operation_id.is_ascii()
            || operation_id.chars().any(char::is_whitespace)
            || operation_version == 0
        {
            return Err(Stage2DomainError::validation(
                "internal operation requires a plain ID and positive version",
            ));
        }
        let key = (operation_id.to_owned(), operation_version);
        if self.operations.contains_key(&key) {
            return Err(Stage2DomainError::conflict(
                "internal operation ID and version are already registered",
            ));
        }
        self.operations.insert(key, operation);
        Ok(())
    }

    pub fn execute(
        &self,
        operation_id: &str,
        operation_version: u32,
        context: &Stage2InternalOperationContext<'_>,
        parameters: &Value,
    ) -> Result<Stage2InternalNodeResult, Stage2DomainError> {
        let operation = self
            .operations
            .get(&(operation_id.to_owned(), operation_version))
            .ok_or_else(|| {
                Stage2DomainError::not_found(format!(
                    "internal operation {operation_id} v{operation_version} is not registered"
                ))
            })?;
        operation.execute(context, parameters)
    }

    #[must_use]
    pub fn supports(&self, operation_id: &str, operation_version: u32) -> bool {
        self.operations
            .contains_key(&(operation_id.to_owned(), operation_version))
    }
}

pub fn validate_stage2_runtime_capabilities(
    pipeline: &yichen_contracts::ResourceStage2PipelineVersion,
    registry: &Stage2InternalOperationRegistry,
    policy_evaluator: &dyn Stage2PolicyEvaluator,
) -> Result<(), Stage2DomainError> {
    for node in &pipeline.nodes {
        match &node.config {
            ResourceStage2PipelineNodeConfig::InternalScript {
                operation_id,
                operation_version,
                ..
            } if !registry.supports(operation_id, *operation_version) => {
                return Err(Stage2DomainError::not_found(format!(
                    "internal operation {operation_id} v{operation_version} is not registered"
                )));
            }
            ResourceStage2PipelineNodeConfig::PolicyGate { policy_id }
                if !policy_evaluator.supports(policy_id) =>
            {
                return Err(Stage2DomainError::not_found(format!(
                    "policy {policy_id} is not registered"
                )));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Executes one closed internal node and validates its complete output against
/// the node's frozen field contracts. The caller persists the result and the
/// node/session transition in one transaction.
pub fn execute_stage2_internal_node(
    registry: &Stage2InternalOperationRegistry,
    policy_evaluator: &dyn Stage2PolicyEvaluator,
    context: &Stage2InternalOperationContext<'_>,
    field_contracts: &BTreeMap<String, ResourceIndexPipelineFieldContract>,
) -> Result<Stage2InternalNodeResult, Stage2DomainError> {
    let result = match &context.node.config {
        ResourceStage2PipelineNodeConfig::FixedInput => {
            Stage2InternalNodeResult::completed(Vec::new())
        }
        ResourceStage2PipelineNodeConfig::InternalScript {
            operation_id,
            operation_version,
            parameters,
        } => registry.execute(operation_id, *operation_version, context, parameters)?,
        ResourceStage2PipelineNodeConfig::PolicyGate { policy_id } => {
            let result = policy_evaluator.evaluate(policy_id, context)?;
            if result.policy_gate_approved.is_none() || result.note.trim().is_empty() {
                return Err(Stage2DomainError::validation(
                    "policy gate requires an explicit decision and reason",
                ));
            }
            result
        }
        ResourceStage2PipelineNodeConfig::PromptStep { .. }
        | ResourceStage2PipelineNodeConfig::FinalVerification { .. }
        | ResourceStage2PipelineNodeConfig::Completion => {
            return Err(Stage2DomainError::invalid_state(
                "only fixed input, internal script, and policy gate execute locally",
            ));
        }
    };
    validate_internal_fields(context.node, field_contracts, &result.fields)?;
    Ok(result)
}

pub(crate) fn validate_internal_fields(
    node: &ResourceStage2PipelineNode,
    field_contracts: &BTreeMap<String, ResourceIndexPipelineFieldContract>,
    fields: &[ResourceStage2FieldWrite],
) -> Result<(), Stage2DomainError> {
    let expected = node.output_field_ids.iter().collect::<BTreeSet<_>>();
    let mut actual = BTreeSet::new();
    for field in fields {
        if !actual.insert(&field.field_id) {
            return Err(Stage2DomainError::validation(
                "internal operation returned a duplicate field",
            ));
        }
        let contract = field_contracts.get(&field.field_id).ok_or_else(|| {
            Stage2DomainError::forbidden(format!(
                "internal operation cannot write field {}",
                field.field_id
            ))
        })?;
        match field.status {
            ResourceStage2CandidateStatus::Missing => {
                return Err(Stage2DomainError::validation(
                    "internal operation must return a final candidate status",
                ));
            }
            ResourceStage2CandidateStatus::Present => {
                validate_stage2_field_values(contract, &field.values)?;
                if contract.evidence_requirement
                    == ResourceIndexPipelineEvidenceRequirement::Required
                    && field.source_refs.is_empty()
                {
                    return Err(Stage2DomainError::validation(format!(
                        "field {} requires source references",
                        field.field_id
                    )));
                }
            }
            ResourceStage2CandidateStatus::Unknown => {
                if contract.unknown_policy == ResourceIndexPipelineUnknownPolicy::Forbidden
                    || !field.values.is_empty()
                {
                    return Err(Stage2DomainError::validation(format!(
                        "field {} does not allow this unknown result",
                        field.field_id
                    )));
                }
            }
            ResourceStage2CandidateStatus::NotApplicable => {
                if !field.values.is_empty() {
                    return Err(Stage2DomainError::validation(format!(
                        "field {} not-applicable result must be empty",
                        field.field_id
                    )));
                }
            }
        }
        if field
            .source_refs
            .iter()
            .any(|source| source.trim().is_empty() || source.len() > 512)
        {
            return Err(Stage2DomainError::validation(
                "internal operation returned an invalid source reference",
            ));
        }
    }
    if actual != expected {
        return Err(Stage2DomainError::validation(
            "internal operation must return exactly the fields assigned to its node",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage2::seed_stage2_catalogs;

    struct NoPolicies;

    impl Stage2PolicyEvaluator for NoPolicies {
        fn supports(&self, _policy_id: &str) -> bool {
            false
        }

        fn evaluate(
            &self,
            _policy_id: &str,
            _context: &Stage2InternalOperationContext<'_>,
        ) -> Result<Stage2InternalNodeResult, Stage2DomainError> {
            Err(Stage2DomainError::not_found("policy is not registered"))
        }
    }

    struct EmptyOperation;

    impl Stage2InternalOperation for EmptyOperation {
        fn operation_id(&self) -> &str {
            "test.empty"
        }

        fn operation_version(&self) -> u32 {
            1
        }

        fn execute(
            &self,
            _context: &Stage2InternalOperationContext<'_>,
            _parameters: &Value,
        ) -> Result<Stage2InternalNodeResult, Stage2DomainError> {
            Ok(Stage2InternalNodeResult::completed(Vec::new()))
        }
    }

    struct AllowPolicy;

    impl Stage2Policy for AllowPolicy {
        fn policy_id(&self) -> &str {
            "test.allow"
        }

        fn evaluate(
            &self,
            _context: &Stage2InternalOperationContext<'_>,
        ) -> Result<Stage2InternalNodeResult, Stage2DomainError> {
            Ok(Stage2InternalNodeResult {
                fields: Vec::new(),
                policy_gate_approved: Some(true),
                note: "allowed by test policy".to_owned(),
            })
        }
    }

    #[test]
    fn runtime_capability_registry_fail_closes_each_generic_node_kind() {
        let (classifications, catalogs) = seed_stage2_catalogs(1).expect("seed");
        let resolved = crate::stage2::resolve_stage2_pipeline(
            &classifications,
            &catalogs,
            crate::stage2::RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        )
        .expect("resolve");
        let mut pipeline = resolved.pipeline;
        let input = pipeline
            .nodes
            .iter_mut()
            .find(|node| node.node_id == "input")
            .expect("input node");
        input.config = ResourceStage2PipelineNodeConfig::InternalScript {
            operation_id: "test.empty".to_owned(),
            operation_version: 1,
            parameters: Value::Null,
        };
        let mut operations = Stage2InternalOperationRegistry::new();
        let mut policies = Stage2PolicyRegistry::new();
        assert_eq!(
            validate_stage2_runtime_capabilities(&pipeline, &operations, &policies)
                .expect_err("missing operation")
                .kind(),
            crate::stage2::Stage2DomainErrorKind::NotFound,
        );
        operations
            .register(Box::new(EmptyOperation))
            .expect("register operation");
        assert!(validate_stage2_runtime_capabilities(&pipeline, &operations, &policies).is_ok());
        assert!(operations.register(Box::new(EmptyOperation)).is_err());

        let input = pipeline
            .nodes
            .iter_mut()
            .find(|node| node.node_id == "input")
            .expect("input node");
        input.config = ResourceStage2PipelineNodeConfig::PolicyGate {
            policy_id: "test.allow".to_owned(),
        };
        assert_eq!(
            validate_stage2_runtime_capabilities(&pipeline, &operations, &policies)
                .expect_err("missing policy")
                .kind(),
            crate::stage2::Stage2DomainErrorKind::NotFound,
        );
        policies
            .register(Box::new(AllowPolicy))
            .expect("register policy");
        assert!(validate_stage2_runtime_capabilities(&pipeline, &operations, &policies).is_ok());
        assert!(policies.register(Box::new(AllowPolicy)).is_err());
    }

    #[test]
    fn fixed_input_completes_without_a_workbench_tool_or_field_write() {
        let (classifications, catalogs) = seed_stage2_catalogs(1).expect("seed");
        let resolved = crate::stage2::resolve_stage2_pipeline(
            &classifications,
            &catalogs,
            crate::stage2::RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        )
        .expect("resolve");
        let pipeline = &resolved.pipeline;
        let node = pipeline
            .nodes
            .iter()
            .find(|node| matches!(node.config, ResourceStage2PipelineNodeConfig::FixedInput))
            .expect("fixed input");
        let session = crate::stage2::prepare_stage2_session(
            "1",
            "owner-1",
            1,
            "1",
            yichen_contracts::ResourceStage2Stage1SourceRef {
                record_id: "record-1".to_owned(),
                publication_revision: 1,
                data_revision: 1,
                index_revision: 1,
                stage_id: crate::stage2::RESOURCE_STAGE1_PUBLICATION_STAGE_ID.to_owned(),
                schema_manifest_sha256: "a".repeat(64),
            },
            crate::stage2::test_stage2_fact_context(&resolved),
            &resolved,
        )
        .expect("session");
        let values = BTreeMap::new();
        let context = Stage2InternalOperationContext {
            session: &session,
            node,
            restricted_resource_view: None,
            upstream_visible_values: &values,
        };
        let contracts = pipeline
            .output_manifest
            .field_definitions
            .iter()
            .cloned()
            .map(|field| (field.field_id.clone(), field))
            .collect();
        let result = execute_stage2_internal_node(
            &Stage2InternalOperationRegistry::new(),
            &NoPolicies,
            &context,
            &contracts,
        )
        .expect("fixed input is built in");
        assert!(result.fields.is_empty());
        assert_eq!(result.policy_gate_approved, None);
    }
}
