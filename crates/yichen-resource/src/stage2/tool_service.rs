use std::collections::{BTreeMap, BTreeSet};
use std::time::{SystemTime, UNIX_EPOCH};

use postgres::GenericClient;
use serde_json::Value;
use yichen_contracts::{
    RESOURCE_INDEX_ARTIFACT_MAX_BODY_BYTES, ResourceIndexClassificationDefinition,
    ResourceIndexPipelineEvidenceRequirement, ResourceIndexPipelineFieldContract,
    ResourceIndexPipelineUnknownPolicy, ResourceStage2AuthoringBinding,
    ResourceStage2AuthoringOperation, ResourceStage2AuthoringTargetKind,
    ResourceStage2CandidateStatus, ResourceStage2FieldWrite, ResourceStage2NodeState,
    ResourceStage2NodeStatus, ResourceStage2PendingField, ResourceStage2PipelineCatalogAggregate,
    ResourceStage2PipelineNodeConfig, ResourceStage2PipelineVersion, ResourceStage2ReadAction,
    ResourceStage2ReadRequest, ResourceStage2Session, ResourceStage2SessionState,
    ResourceStage2Stage1FactContext, ResourceStage2ToolBindingMode, ResourceStage2ToolPage,
    ResourceStage2ToolTrustedContext, ResourceStage2ToolWriteReceipt,
    ResourceStage2VerificationStatus, ResourceStage2WriteAction, ResourceStage2WriteRequest,
};

use super::{
    Stage2DomainError, Stage2DomainErrorKind, materialize_stage2_pipeline_for_stage1,
    validate_stage2_field_values,
};
use crate::stage2_storage::{
    Stage2AggregateKind, Stage2AggregatePayload, Stage2ExecutionAuthority, Stage2StorageError,
    Stage2StorageErrorKind,
};
use crate::storage::PostgresResourceIdentityStore;

pub type Stage2ToolWriteEffect = ResourceStage2ToolWriteReceipt;

const COMMIT_CLAIMED_STAGE2_TOOL_FINALIZE_SQL: &str =
    "UPDATE yichen_resource.resource_stage2_sessions
     SET tool_revision = tool_revision + 1, nodes = $4, revision = revision + 1,
         updated_at_unix_ms = (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
     WHERE session_id = $1 AND owner_id = $2 AND tool_revision = $3
       AND (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint < $5
       AND execution_worker_id = $6 AND execution_token = $7
       AND execution_epoch = $8
       AND execution_lease_expires_at_unix_ms >=
           (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
     RETURNING tool_revision";

const COMMIT_CLAIMED_STAGE2_TOOL_WRITE_SQL: &str = "UPDATE yichen_resource.resource_stage2_sessions
     SET tool_revision = tool_revision + 1,
         updated_at_unix_ms = (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
     WHERE session_id = $1 AND owner_id = $2 AND tool_revision = $3
       AND (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint < $4
       AND execution_worker_id = $5 AND execution_token = $6
       AND execution_epoch = $7
       AND execution_lease_expires_at_unix_ms >=
           (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
     RETURNING tool_revision";

/// Host-created binding. No model-visible request can provide or override its
/// owner, session, generation, node, run, target, or expiry.
#[derive(Debug, Clone)]
pub struct Stage2ToolBinding {
    trusted: ResourceStage2ToolTrustedContext,
    allowed_fields: BTreeMap<String, ResourceIndexPipelineFieldContract>,
}

impl Stage2ToolBinding {
    pub fn for_session(
        trusted: ResourceStage2ToolTrustedContext,
        session: &ResourceStage2Session,
        pipeline: &ResourceStage2PipelineVersion,
        now_unix_ms: u64,
    ) -> Result<Self, Stage2DomainError> {
        assert_not_expired(&trusted, now_unix_ms)?;
        if trusted.mode == ResourceStage2ToolBindingMode::PipelineAuthoring
            || trusted.owner_id != session.owner_id
            || trusted.session_id.as_deref() != Some(session.session_id.as_str())
            || trusted.generation != Some(session.generation)
            || !matches!(
                session.state,
                ResourceStage2SessionState::Running | ResourceStage2SessionState::Paused
            )
        {
            return Err(Stage2DomainError::forbidden(
                "trusted tool binding does not match the live session authority",
            ));
        }
        let node_id = trusted
            .node_id
            .as_deref()
            .ok_or_else(|| Stage2DomainError::forbidden("session binding requires a node"))?;
        let session_node = session
            .nodes
            .iter()
            .find(|node| node.node_id == node_id)
            .ok_or_else(|| Stage2DomainError::not_found("bound session node is missing"))?;
        if session_node.status != ResourceStage2NodeStatus::Running
            || session_node.writer_run_id.as_deref() != Some(trusted.run_id.as_str())
        {
            return Err(Stage2DomainError::forbidden(
                "trusted tool run is not the node's active writer",
            ));
        }
        let pipeline_node = pipeline
            .nodes
            .iter()
            .find(|node| node.node_id == node_id)
            .ok_or_else(|| Stage2DomainError::not_found("bound pipeline node is missing"))?;
        let field_map = pipeline
            .output_manifest
            .field_definitions
            .iter()
            .map(|field| (field.field_id.as_str(), field))
            .collect::<BTreeMap<_, _>>();
        let allowed_ids = match (&trusted.mode, &pipeline_node.config) {
            (
                ResourceStage2ToolBindingMode::Information,
                ResourceStage2PipelineNodeConfig::PromptStep { .. },
            ) => pipeline_node
                .output_field_ids
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            (
                ResourceStage2ToolBindingMode::Verification,
                ResourceStage2PipelineNodeConfig::FinalVerification { .. },
            ) => field_map.keys().copied().collect::<Vec<_>>(),
            _ => {
                return Err(Stage2DomainError::forbidden(
                    "trusted tool mode does not match the bound node",
                ));
            }
        };
        let allowed_fields = allowed_ids
            .into_iter()
            .map(|field_id| {
                field_map
                    .get(field_id)
                    .cloned()
                    .cloned()
                    .map(|field| (field_id.to_owned(), field))
                    .ok_or_else(|| Stage2DomainError::validation("bound field is outside manifest"))
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        Ok(Self {
            trusted,
            allowed_fields,
        })
    }

    pub fn for_authoring(
        trusted: ResourceStage2ToolTrustedContext,
        owner_id: &str,
        run_id: &str,
        generation: u64,
        target: ResourceStage2AuthoringTargetKind,
        target_id: &str,
        now_unix_ms: u64,
    ) -> Result<Self, Stage2DomainError> {
        assert_not_expired(&trusted, now_unix_ms)?;
        if owner_id.is_empty()
            || run_id.is_empty()
            || target_id.is_empty()
            || target_id
                .parse::<u64>()
                .ok()
                .filter(|value| *value > 0 && value.to_string() == target_id)
                .is_none()
            || !run_id.is_ascii()
            || !target_id.is_ascii()
            || run_id.chars().any(char::is_whitespace)
            || target_id.chars().any(char::is_whitespace)
            || trusted.mode != ResourceStage2ToolBindingMode::PipelineAuthoring
            || trusted.owner_id != owner_id
            || trusted.run_id != run_id
            || trusted.generation != Some(generation)
            || trusted.authoring_target != Some(target)
            || trusted.authoring_target_id.as_deref() != Some(target_id)
            || trusted.session_id.is_some()
            || trusted.node_id.is_some()
        {
            return Err(Stage2DomainError::forbidden(
                "trusted authoring binding does not match its aggregate target",
            ));
        }
        Ok(Self {
            trusted,
            allowed_fields: BTreeMap::new(),
        })
    }

    #[must_use]
    pub fn trusted_context(&self) -> &ResourceStage2ToolTrustedContext {
        &self.trusted
    }

    fn assert_fresh(&self, now_unix_ms: u64) -> Result<(), Stage2DomainError> {
        assert_not_expired(&self.trusted, now_unix_ms)
    }
}

/// Persistence adapter for the two fixed Workbench tools. Implementations must
/// re-check the live session/aggregate generation in `assert_binding_current`
/// and apply each write plus optimistic revision change atomically.
pub trait Stage2ToolStore {
    fn assert_binding_current(
        &self,
        trusted: &ResourceStage2ToolTrustedContext,
    ) -> Result<(), Stage2DomainError>;

    fn current_revision(
        &self,
        trusted: &ResourceStage2ToolTrustedContext,
    ) -> Result<u64, Stage2DomainError>;

    fn read_action(
        &self,
        trusted: &ResourceStage2ToolTrustedContext,
        base_revision: u64,
        action: &ResourceStage2ReadAction,
    ) -> Result<ResourceStage2ToolPage, Stage2DomainError>;

    fn pending_fields(
        &self,
        trusted: &ResourceStage2ToolTrustedContext,
    ) -> Result<Vec<ResourceStage2PendingField>, Stage2DomainError>;

    fn write_action(
        &mut self,
        trusted: &ResourceStage2ToolTrustedContext,
        expected_revision: u64,
        action: &ResourceStage2WriteAction,
        execution_authority: Option<&Stage2ExecutionAuthority>,
    ) -> Result<ResourceStage2ToolWriteReceipt, Stage2DomainError>;
}

pub struct Stage2ToolService<S> {
    store: S,
    execution_authority: Option<Stage2ExecutionAuthority>,
}

impl<S> Stage2ToolService<S> {
    #[must_use]
    pub const fn new(store: S) -> Self {
        Self {
            store,
            execution_authority: None,
        }
    }

    #[must_use]
    pub fn new_claimed(store: S, authority: Stage2ExecutionAuthority) -> Self {
        Self {
            store,
            execution_authority: Some(authority),
        }
    }

    #[must_use]
    pub fn store(&self) -> &S {
        &self.store
    }

    pub fn into_store(self) -> S {
        self.store
    }
}

impl<S: Stage2ToolStore> Stage2ToolService<S> {
    pub fn current_revision(
        &self,
        binding: &Stage2ToolBinding,
        now_unix_ms: u64,
    ) -> Result<u64, Stage2DomainError> {
        binding.assert_fresh(now_unix_ms)?;
        let revision = self.store.current_revision(&binding.trusted)?;
        if revision == 0 {
            return Err(Stage2DomainError::new(
                Stage2DomainErrorKind::StorageIntegrity,
                "Stage 2 tool store returned an invalid revision",
            ));
        }
        Ok(revision)
    }

    pub fn validate_node_fields(
        &self,
        binding: &Stage2ToolBinding,
        fields: &[ResourceStage2FieldWrite],
        now_unix_ms: u64,
    ) -> Result<(), Stage2DomainError> {
        binding.assert_fresh(now_unix_ms)?;
        self.store.assert_binding_current(&binding.trusted)?;
        validate_write_against_binding(
            binding,
            &ResourceStage2WriteAction::UpsertFields {
                fields: fields.to_vec(),
            },
        )
    }

    pub fn read(
        &self,
        binding: &Stage2ToolBinding,
        request: &ResourceStage2ReadRequest,
        now_unix_ms: u64,
    ) -> Result<ResourceStage2ToolPage, Stage2DomainError> {
        binding.assert_fresh(now_unix_ms)?;
        binding
            .trusted
            .validate_read(request)
            .map_err(|error| Stage2DomainError::forbidden(error.to_string()))?;
        self.store.assert_binding_current(&binding.trusted)?;
        let page =
            self.store
                .read_action(&binding.trusted, request.base_revision, &request.action)?;
        validate_stage2_tool_page(page)
    }

    pub fn write(
        &mut self,
        binding: &Stage2ToolBinding,
        request: &ResourceStage2WriteRequest,
        now_unix_ms: u64,
    ) -> Result<Stage2ToolWriteEffect, Stage2DomainError> {
        binding.assert_fresh(now_unix_ms)?;
        binding
            .trusted
            .validate_write(request)
            .map_err(|error| Stage2DomainError::forbidden(error.to_string()))?;
        self.store.assert_binding_current(&binding.trusted)?;
        validate_write_against_binding(binding, &request.action)?;
        if matches!(
            &request.action,
            ResourceStage2WriteAction::FinalizeStep
                | ResourceStage2WriteAction::FinalizeVerification
        ) {
            let pending = self.store.pending_fields(&binding.trusted)?;
            validate_finalize(binding, &pending)?;
        }
        let receipt = self.store.write_action(
            &binding.trusted,
            request.base_revision,
            &request.action,
            self.execution_authority.as_ref(),
        )?;
        validate_stage2_tool_write_receipt(&request.action, receipt)
    }
}

fn validate_stage2_tool_page(
    page: ResourceStage2ToolPage,
) -> Result<ResourceStage2ToolPage, Stage2DomainError> {
    page.validate().map_err(|error| {
        Stage2DomainError::new(Stage2DomainErrorKind::StorageIntegrity, error.to_string())
    })?;
    Ok(page)
}

fn validate_stage2_tool_write_receipt(
    action: &ResourceStage2WriteAction,
    receipt: ResourceStage2ToolWriteReceipt,
) -> Result<ResourceStage2ToolWriteReceipt, Stage2DomainError> {
    if receipt.revision == 0 {
        return Err(Stage2DomainError::new(
            Stage2DomainErrorKind::StorageIntegrity,
            "Stage 2 tool store returned a zero write revision",
        ));
    }
    let finalize_requested = matches!(
        action,
        ResourceStage2WriteAction::FinalizeStep | ResourceStage2WriteAction::FinalizeVerification
    );
    if finalize_requested != receipt.finalized {
        return Err(Stage2DomainError::new(
            Stage2DomainErrorKind::StorageIntegrity,
            "tool receipt finalization does not match the requested action",
        ));
    }
    let artifact_requested = matches!(action, ResourceStage2WriteAction::AppendArtifact { .. });
    if artifact_requested != receipt.artifact_ref.is_some() {
        return Err(Stage2DomainError::new(
            Stage2DomainErrorKind::StorageIntegrity,
            "tool receipt artifact reference does not match the requested action",
        ));
    }
    Ok(receipt)
}

fn validate_write_against_binding(
    binding: &Stage2ToolBinding,
    action: &ResourceStage2WriteAction,
) -> Result<(), Stage2DomainError> {
    match action {
        ResourceStage2WriteAction::UpsertFields { fields } => {
            let mut field_ids = BTreeSet::new();
            for field in fields {
                if !field_ids.insert(field.field_id.as_str()) {
                    return Err(Stage2DomainError::validation(
                        "one tool call cannot repeat a field",
                    ));
                }
                let contract = binding.allowed_fields.get(&field.field_id).ok_or_else(|| {
                    Stage2DomainError::forbidden(format!(
                        "run cannot write field {}",
                        field.field_id
                    ))
                })?;
                match field.status {
                    ResourceStage2CandidateStatus::Missing => {
                        return Err(Stage2DomainError::validation(
                            "model writes cannot submit a missing field",
                        ));
                    }
                    ResourceStage2CandidateStatus::Present => {
                        validate_stage2_field_values(contract, &field.values)?;
                        if contract.evidence_requirement
                            == ResourceIndexPipelineEvidenceRequirement::Required
                            && field.source_refs.is_empty()
                        {
                            return Err(Stage2DomainError::validation(format!(
                                "field {} requires evidence references",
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
            }
        }
        ResourceStage2WriteAction::UpsertVerifications { verifications } => {
            let mut field_ids = BTreeSet::new();
            for verification in verifications {
                if !binding.allowed_fields.contains_key(&verification.field_id) {
                    return Err(Stage2DomainError::forbidden(format!(
                        "run cannot verify field {}",
                        verification.field_id
                    )));
                }
                if !field_ids.insert(verification.field_id.as_str())
                    || verification.status == ResourceStage2VerificationStatus::Pending
                    || verification.note.trim().is_empty()
                {
                    return Err(Stage2DomainError::validation(
                        "verification needs one final status and note per field",
                    ));
                }
            }
        }
        ResourceStage2WriteAction::FinalizeStep
        | ResourceStage2WriteAction::FinalizeVerification
        | ResourceStage2WriteAction::AppendArtifact { .. }
        | ResourceStage2WriteAction::ApplyCatalogOps { .. }
        | ResourceStage2WriteAction::ApplyPipelineOps { .. } => {}
    }
    Ok(())
}

fn validate_finalize(
    binding: &Stage2ToolBinding,
    pending: &[ResourceStage2PendingField],
) -> Result<(), Stage2DomainError> {
    let fields = pending
        .iter()
        .map(|field| (field.field_id.as_str(), field))
        .collect::<BTreeMap<_, _>>();
    for (field_id, contract) in &binding.allowed_fields {
        let field = fields.get(field_id.as_str()).ok_or_else(|| {
            Stage2DomainError::validation(format!("field {field_id} has not been written"))
        })?;
        if field.field_contract != *contract {
            return Err(Stage2DomainError::conflict(format!(
                "field {field_id} no longer matches the frozen manifest"
            )));
        }
        field
            .validate()
            .map_err(|error| Stage2DomainError::validation(error.to_string()))?;
        match binding.trusted.mode {
            ResourceStage2ToolBindingMode::Information => {
                if field.candidate_writer_run_id.as_deref() != Some(binding.trusted.run_id.as_str())
                    || field.candidate_status == ResourceStage2CandidateStatus::Missing
                {
                    return Err(Stage2DomainError::validation(format!(
                        "field {field_id} was not completed by the active writer"
                    )));
                }
                validate_candidate_status(contract, field)?;
            }
            ResourceStage2ToolBindingMode::Verification => {
                if field.verification_writer_run_id.as_deref()
                    != Some(binding.trusted.run_id.as_str())
                    || field.verification_status == ResourceStage2VerificationStatus::Pending
                {
                    return Err(Stage2DomainError::validation(format!(
                        "field {field_id} has no final verification from the active writer"
                    )));
                }
                validate_verification_matrix(contract, field)?;
            }
            ResourceStage2ToolBindingMode::PipelineAuthoring => {
                return Err(Stage2DomainError::invalid_state(
                    "authoring actions do not use session finalization",
                ));
            }
        }
    }
    Ok(())
}

fn validate_candidate_status(
    contract: &ResourceIndexPipelineFieldContract,
    field: &ResourceStage2PendingField,
) -> Result<(), Stage2DomainError> {
    match field.candidate_status {
        ResourceStage2CandidateStatus::Present => {
            if field.candidate_values.is_empty() {
                return Err(Stage2DomainError::validation(format!(
                    "present field {} has no value",
                    field.field_id
                )));
            }
            validate_stage2_field_values(contract, &field.candidate_values)?;
        }
        ResourceStage2CandidateStatus::Unknown => {
            if contract.unknown_policy == ResourceIndexPipelineUnknownPolicy::Forbidden
                || !field.candidate_values.is_empty()
            {
                return Err(Stage2DomainError::validation(format!(
                    "field {} cannot use an empty unknown result",
                    field.field_id
                )));
            }
        }
        ResourceStage2CandidateStatus::NotApplicable => {
            if !field.candidate_values.is_empty() {
                return Err(Stage2DomainError::validation(format!(
                    "field {} not-applicable result must be empty",
                    field.field_id
                )));
            }
        }
        ResourceStage2CandidateStatus::Missing => {
            return Err(Stage2DomainError::validation(format!(
                "field {} is still missing",
                field.field_id
            )));
        }
    }
    if contract.evidence_requirement == ResourceIndexPipelineEvidenceRequirement::Required
        && field.candidate_status == ResourceStage2CandidateStatus::Present
        && field.candidate_source_refs.is_empty()
    {
        return Err(Stage2DomainError::validation(format!(
            "field {} requires evidence references",
            field.field_id
        )));
    }
    Ok(())
}

fn validate_verification_matrix(
    contract: &ResourceIndexPipelineFieldContract,
    field: &ResourceStage2PendingField,
) -> Result<(), Stage2DomainError> {
    let valid = match field.verification_status {
        ResourceStage2VerificationStatus::Pending => false,
        ResourceStage2VerificationStatus::AllowedUnknown => {
            field.candidate_status == ResourceStage2CandidateStatus::Unknown
                && contract.unknown_policy != ResourceIndexPipelineUnknownPolicy::Forbidden
        }
        ResourceStage2VerificationStatus::Passed => matches!(
            field.candidate_status,
            ResourceStage2CandidateStatus::Present | ResourceStage2CandidateStatus::NotApplicable
        ),
        ResourceStage2VerificationStatus::NeedsModification => {
            field.candidate_status != ResourceStage2CandidateStatus::Missing
        }
    };
    if !valid {
        return Err(Stage2DomainError::validation(format!(
            "field {} has an invalid candidate and verification status combination",
            field.field_id
        )));
    }
    Ok(())
}

impl Stage2ToolStore for PostgresResourceIdentityStore {
    fn assert_binding_current(
        &self,
        trusted: &ResourceStage2ToolTrustedContext,
    ) -> Result<(), Stage2DomainError> {
        validate_postgres_trusted_shape(trusted)?;
        assert_not_expired(trusted, current_unix_ms()?)?;
        match trusted.mode {
            ResourceStage2ToolBindingMode::Information
            | ResourceStage2ToolBindingMode::Verification => {
                let session_id = trusted_session_id(trusted)?;
                let mut client = self.client().map_err(|_| postgres_tool_error())?;
                query_session_tool_authority(&mut **client, trusted, session_id)?;
            }
            ResourceStage2ToolBindingMode::PipelineAuthoring => {
                let kind = trusted_aggregate_kind(trusted)?;
                let aggregate = self
                    .load_stage2_aggregate(&trusted.owner_id, kind)
                    .map_err(storage_tool_error)?
                    .ok_or_else(|| {
                        Stage2DomainError::not_found("Stage 2 authoring aggregate is missing")
                    })?;
                if aggregate.aggregate_id.to_string()
                    != trusted.authoring_target_id.as_deref().unwrap_or_default()
                    || Some(aggregate.generation) != trusted.generation
                {
                    return Err(Stage2DomainError::forbidden(
                        "Stage 2 authoring binding is stale",
                    ));
                }
                validate_live_authoring_binding(
                    aggregate.active_authoring_binding.as_ref(),
                    trusted,
                    aggregate.revision,
                    current_unix_ms()?,
                )?;
            }
        }
        Ok(())
    }

    fn current_revision(
        &self,
        trusted: &ResourceStage2ToolTrustedContext,
    ) -> Result<u64, Stage2DomainError> {
        validate_postgres_trusted_shape(trusted)?;
        assert_not_expired(trusted, current_unix_ms()?)?;
        match trusted.mode {
            ResourceStage2ToolBindingMode::Information
            | ResourceStage2ToolBindingMode::Verification => {
                load_session_tool_revision(self, trusted, trusted_session_id(trusted)?)
            }
            ResourceStage2ToolBindingMode::PipelineAuthoring => {
                let kind = trusted_aggregate_kind(trusted)?;
                let aggregate = self
                    .load_stage2_aggregate(&trusted.owner_id, kind)
                    .map_err(storage_tool_error)?
                    .ok_or_else(|| {
                        Stage2DomainError::not_found("Stage 2 authoring aggregate is missing")
                    })?;
                if aggregate.aggregate_id.to_string()
                    != trusted.authoring_target_id.as_deref().unwrap_or_default()
                    || Some(aggregate.generation) != trusted.generation
                {
                    return Err(Stage2DomainError::forbidden(
                        "Stage 2 authoring binding is stale",
                    ));
                }
                validate_live_authoring_binding(
                    aggregate.active_authoring_binding.as_ref(),
                    trusted,
                    aggregate.revision,
                    current_unix_ms()?,
                )?;
                Ok(aggregate.revision)
            }
        }
    }

    fn read_action(
        &self,
        trusted: &ResourceStage2ToolTrustedContext,
        base_revision: u64,
        action: &ResourceStage2ReadAction,
    ) -> Result<ResourceStage2ToolPage, Stage2DomainError> {
        if base_revision == 0 {
            return Err(Stage2DomainError::validation(
                "base revision must be positive",
            ));
        }
        self.assert_binding_current(trusted)?;
        if !postgres_read_action_allowed(trusted, action) {
            return Err(Stage2DomainError::forbidden(
                "read action is outside the bound lane",
            ));
        }
        match trusted.mode {
            ResourceStage2ToolBindingMode::Information
            | ResourceStage2ToolBindingMode::Verification => {
                let session_id = trusted_session_id(trusted)?;
                let session = self
                    .load_stage2_session(&trusted.owner_id, session_id)
                    .map_err(storage_tool_error)?
                    .ok_or_else(|| Stage2DomainError::not_found("Stage 2 session is missing"))?;
                let tool_revision = load_session_tool_revision(self, trusted, session_id)?;
                if tool_revision != base_revision {
                    return Err(Stage2DomainError::conflict("Stage 2 tool revision changed"));
                }
                let entries = match action {
                    ResourceStage2ReadAction::ReadContext => {
                        vec![stage2_session_read_context_entry(session)?]
                    }
                    ResourceStage2ReadAction::ReadFieldContractPage { cursor, page_size } => {
                        let contracts = load_frozen_field_contracts(self, trusted, session_id)?
                            .into_values()
                            .map(|field| {
                                serde_json::to_value(field).map_err(|_| postgres_tool_error())
                            })
                            .collect::<Result<Vec<_>, _>>()?;
                        ensure_session_tool_revision(self, trusted, session_id, base_revision)?;
                        return paged_tool_result(contracts, cursor, *page_size, tool_revision);
                    }
                    ResourceStage2ReadAction::ReadVisibleCandidatePage { cursor, page_size } => {
                        let (pipeline, nodes) =
                            load_frozen_pipeline_and_nodes(self, trusted, session_id)?;
                        let visible_field_ids = visible_candidate_field_ids(
                            &pipeline,
                            &nodes,
                            trusted.node_id.as_deref().unwrap_or_default(),
                        )?;
                        let pending = self
                            .load_stage2_pending_fields(session_id)
                            .map_err(storage_tool_error)?
                            .into_iter()
                            .filter(|field| visible_field_ids.contains(&field.field_id))
                            .map(|field| {
                                serde_json::to_value(field).map_err(|_| postgres_tool_error())
                            })
                            .collect::<Result<Vec<_>, _>>()?;
                        ensure_session_tool_revision(self, trusted, session_id, base_revision)?;
                        return paged_tool_result(pending, cursor, *page_size, tool_revision);
                    }
                    ResourceStage2ReadAction::ReadLockedCandidatePage { cursor, page_size } => {
                        let pending = self
                            .load_stage2_pending_fields(session_id)
                            .map_err(storage_tool_error)?
                            .into_iter()
                            .map(|field| {
                                serde_json::to_value(field).map_err(|_| postgres_tool_error())
                            })
                            .collect::<Result<Vec<_>, _>>()?;
                        ensure_session_tool_revision(self, trusted, session_id, base_revision)?;
                        return paged_tool_result(pending, cursor, *page_size, tool_revision);
                    }
                    ResourceStage2ReadAction::ReadArtifactRef { artifact_ref } => {
                        let artifact =
                            load_stage2_artifact(self, trusted, session_id, artifact_ref)?;
                        ensure_session_tool_revision(self, trusted, session_id, base_revision)?;
                        vec![artifact]
                    }
                    ResourceStage2ReadAction::ReadCatalogDraft { .. }
                    | ResourceStage2ReadAction::ReadPipelineDraft { .. }
                    | ResourceStage2ReadAction::ReadValidationPage { .. } => {
                        return Err(Stage2DomainError::forbidden(
                            "session binding cannot read authoring drafts",
                        ));
                    }
                };
                ensure_session_tool_revision(self, trusted, session_id, base_revision)?;
                Ok(ResourceStage2ToolPage {
                    next_cursor: None,
                    entries,
                    revision: tool_revision,
                })
            }
            ResourceStage2ToolBindingMode::PipelineAuthoring => {
                let kind = trusted_aggregate_kind(trusted)?;
                let aggregate = self
                    .load_stage2_aggregate(&trusted.owner_id, kind)
                    .map_err(storage_tool_error)?
                    .ok_or_else(|| Stage2DomainError::not_found("Stage 2 aggregate is missing"))?;
                if aggregate.revision != base_revision
                    || aggregate.aggregate_id.to_string()
                        != trusted.authoring_target_id.as_deref().unwrap_or_default()
                    || Some(aggregate.generation) != trusted.generation
                {
                    return Err(Stage2DomainError::conflict(
                        "Stage 2 aggregate revision changed",
                    ));
                }
                validate_live_authoring_binding(
                    aggregate.active_authoring_binding.as_ref(),
                    trusted,
                    base_revision,
                    current_unix_ms()?,
                )?;
                let payload = match aggregate.payload {
                    Stage2AggregatePayload::ClassificationCatalog(payload) => {
                        serde_json::to_value(payload).map_err(|_| postgres_tool_error())?
                    }
                    Stage2AggregatePayload::PipelineCatalog(payload) => {
                        serde_json::to_value(payload).map_err(|_| postgres_tool_error())?
                    }
                };
                let (cursor, page_size) = authoring_page(action)?;
                paged_tool_result(vec![payload], cursor, page_size, aggregate.revision)
            }
        }
    }

    fn pending_fields(
        &self,
        trusted: &ResourceStage2ToolTrustedContext,
    ) -> Result<Vec<ResourceStage2PendingField>, Stage2DomainError> {
        self.assert_binding_current(trusted)?;
        self.load_stage2_pending_fields(trusted_session_id(trusted)?)
            .map_err(storage_tool_error)
    }

    fn write_action(
        &mut self,
        trusted: &ResourceStage2ToolTrustedContext,
        base_revision: u64,
        action: &ResourceStage2WriteAction,
        execution_authority: Option<&Stage2ExecutionAuthority>,
    ) -> Result<ResourceStage2ToolWriteReceipt, Stage2DomainError> {
        if base_revision == 0 {
            return Err(Stage2DomainError::validation(
                "base revision must be positive",
            ));
        }
        self.assert_binding_current(trusted)?;
        match trusted.mode {
            ResourceStage2ToolBindingMode::Information
            | ResourceStage2ToolBindingMode::Verification => {
                apply_session_tool_write(self, trusted, base_revision, action, execution_authority)
            }
            ResourceStage2ToolBindingMode::PipelineAuthoring => {
                if execution_authority.is_some() {
                    return Err(Stage2DomainError::forbidden(
                        "session execution authority cannot mutate an authoring aggregate",
                    ));
                }
                apply_authoring_tool_write(self, trusted, base_revision, action)
            }
        }
    }
}

fn stage2_session_read_context_entry(
    session: yichen_contracts::ResourceStage2Session,
) -> Result<Value, Stage2DomainError> {
    session.validate().map_err(|_| postgres_tool_error())?;
    serde_json::to_value(session).map_err(|_| postgres_tool_error())
}

fn apply_session_tool_write(
    store: &PostgresResourceIdentityStore,
    trusted: &ResourceStage2ToolTrustedContext,
    base_revision: u64,
    action: &ResourceStage2WriteAction,
    execution_authority: Option<&Stage2ExecutionAuthority>,
) -> Result<ResourceStage2ToolWriteReceipt, Stage2DomainError> {
    let session_id = trusted_session_id(trusted)?;
    if execution_authority.is_some_and(|authority| {
        authority.owner_id != trusted.owner_id
            || authority.session_id != session_id
            || authority.worker_id.is_empty()
            || authority.execution_token.is_empty()
            || authority.execution_epoch == 0
    }) {
        return Err(Stage2DomainError::forbidden(
            "Stage 2 tool execution authority does not match the bound session",
        ));
    }
    let lane_allowed = match trusted.mode {
        ResourceStage2ToolBindingMode::Information => matches!(
            action,
            ResourceStage2WriteAction::UpsertFields { .. }
                | ResourceStage2WriteAction::AppendArtifact { .. }
                | ResourceStage2WriteAction::FinalizeStep
        ),
        ResourceStage2ToolBindingMode::Verification => matches!(
            action,
            ResourceStage2WriteAction::UpsertVerifications { .. }
                | ResourceStage2WriteAction::FinalizeVerification
        ),
        ResourceStage2ToolBindingMode::PipelineAuthoring => false,
    };
    if !lane_allowed {
        return Err(Stage2DomainError::forbidden(
            "tool action is outside the bound lane",
        ));
    }
    let mut client = store.client().map_err(|_| postgres_tool_error())?;
    let mut transaction = client.transaction().map_err(|_| postgres_tool_error())?;
    let authority = query_session_tool_authority(&mut transaction, trusted, session_id)?;
    if authority.tool_revision != base_revision {
        return Err(Stage2DomainError::conflict("Stage 2 tool revision changed"));
    }
    if authority.current_node_finalized(trusted) {
        return Err(Stage2DomainError::conflict(
            "Stage 2 tool run is already finalized and cannot write again",
        ));
    }
    let mut artifact_ref = None;
    match action {
        ResourceStage2WriteAction::UpsertFields { fields } => {
            if fields.is_empty() || fields.len() > 64 {
                return Err(Stage2DomainError::validation(
                    "field batch is outside the supported range",
                ));
            }
            let contracts = query_frozen_field_contracts(&mut transaction, trusted, &authority)?;
            let mut seen = BTreeSet::new();
            for field in fields {
                if !seen.insert(field.field_id.as_str()) {
                    return Err(Stage2DomainError::validation("field batch repeats an ID"));
                }
                let contract = contracts.get(&field.field_id).ok_or_else(|| {
                    Stage2DomainError::forbidden("field is outside the frozen pipeline manifest")
                })?;
                match field.status {
                    ResourceStage2CandidateStatus::Present => {
                        validate_stage2_field_values(contract, &field.values)?;
                    }
                    ResourceStage2CandidateStatus::Unknown
                        if contract.unknown_policy
                            == ResourceIndexPipelineUnknownPolicy::Forbidden =>
                    {
                        return Err(Stage2DomainError::validation(
                            "field contract forbids unknown",
                        ));
                    }
                    ResourceStage2CandidateStatus::Unknown
                    | ResourceStage2CandidateStatus::NotApplicable
                        if !field.values.is_empty() =>
                    {
                        return Err(Stage2DomainError::validation(
                            "empty field status cannot carry values",
                        ));
                    }
                    ResourceStage2CandidateStatus::Missing => {
                        return Err(Stage2DomainError::validation(
                            "model writes cannot submit missing",
                        ));
                    }
                    _ => {}
                }
                if contract.evidence_requirement
                    == ResourceIndexPipelineEvidenceRequirement::Required
                    && field.status == ResourceStage2CandidateStatus::Present
                    && field.source_refs.is_empty()
                {
                    return Err(Stage2DomainError::validation(
                        "field requires evidence references",
                    ));
                }
                validate_bound_artifact_refs(
                    &mut transaction,
                    session_id,
                    &trusted.run_id,
                    &field.source_refs,
                )?;
                let contract_json =
                    serde_json::to_value(contract).map_err(|_| postgres_tool_error())?;
                let values = Value::Array(field.values.clone());
                let source_refs =
                    serde_json::to_value(&field.source_refs).map_err(|_| postgres_tool_error())?;
                transaction
                    .execute(
                        "INSERT INTO yichen_resource.resource_stage2_pending_fields(
                        session_id, field_id, field_contract, candidate_status,
                        candidate_values, candidate_source_refs, candidate_writer_run_id,
                        revision, updated_at_unix_ms
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7, 1,
                        (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint)
                     ON CONFLICT (session_id, field_id) DO UPDATE SET
                        field_contract = EXCLUDED.field_contract,
                        candidate_status = EXCLUDED.candidate_status,
                        candidate_values = EXCLUDED.candidate_values,
                        candidate_source_refs = EXCLUDED.candidate_source_refs,
                        candidate_writer_run_id = EXCLUDED.candidate_writer_run_id,
                        revision = yichen_resource.resource_stage2_pending_fields.revision + 1,
                        updated_at_unix_ms = EXCLUDED.updated_at_unix_ms",
                        &[
                            &db_i64(session_id)?,
                            &field.field_id,
                            &contract_json,
                            &candidate_status_text(field.status),
                            &values,
                            &source_refs,
                            &trusted.run_id,
                        ],
                    )
                    .map_err(|_| postgres_tool_error())?;
            }
        }
        ResourceStage2WriteAction::UpsertVerifications { verifications } => {
            if verifications.is_empty() || verifications.len() > 64 {
                return Err(Stage2DomainError::validation(
                    "verification batch is outside the supported range",
                ));
            }
            let mut seen = BTreeSet::new();
            for verification in verifications {
                if !seen.insert(verification.field_id.as_str()) {
                    return Err(Stage2DomainError::validation(
                        "verification batch repeats an ID",
                    ));
                }
                if verification.status == ResourceStage2VerificationStatus::Pending
                    || verification.note.trim().is_empty()
                {
                    return Err(Stage2DomainError::validation(
                        "verification requires a final status and note",
                    ));
                }
                let changed = transaction
                    .execute(
                        "UPDATE yichen_resource.resource_stage2_pending_fields
                     SET verification_status = $3, verification_note = $4,
                         verification_writer_run_id = $5, revision = revision + 1,
                         updated_at_unix_ms = (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
                     WHERE session_id = $1 AND field_id = $2
                       AND candidate_status <> 'missing'",
                        &[
                            &db_i64(session_id)?,
                            &verification.field_id,
                            &verification_status_text(verification.status),
                            &verification.note,
                            &trusted.run_id,
                        ],
                    )
                    .map_err(|_| postgres_tool_error())?;
                if changed != 1 {
                    return Err(Stage2DomainError::conflict(
                        "verification target is missing",
                    ));
                }
            }
        }
        ResourceStage2WriteAction::FinalizeStep
        | ResourceStage2WriteAction::FinalizeVerification => {
            validate_postgres_finalize(&mut transaction, trusted, &authority, session_id)?;
        }
        ResourceStage2WriteAction::AppendArtifact { artifact } => {
            let encoded = serde_json::to_vec(&artifact.content)
                .map_err(|_| Stage2DomainError::validation("artifact content is invalid"))?;
            if artifact.media_type.trim().is_empty()
                || artifact.media_type.len() > 256
                || encoded.len() > RESOURCE_INDEX_ARTIFACT_MAX_BODY_BYTES
            {
                return Err(Stage2DomainError::validation(
                    "artifact media type or content size is invalid",
                ));
            }
            let row = transaction
                .query_one(
                    "INSERT INTO yichen_resource.resource_stage2_pending_artifacts(
                    session_id, writer_run_id, media_type, content, created_at_unix_ms
                 ) VALUES ($1, $2, $3, $4,
                    (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint)
                 RETURNING artifact_id",
                    &[
                        &db_i64(session_id)?,
                        &trusted.run_id,
                        &artifact.media_type,
                        &artifact.content,
                    ],
                )
                .map_err(|_| postgres_tool_error())?;
            artifact_ref = Some(db_u64(row.get(0))?.to_string());
        }
        ResourceStage2WriteAction::ApplyCatalogOps { .. }
        | ResourceStage2WriteAction::ApplyPipelineOps { .. } => {
            return Err(Stage2DomainError::forbidden(
                "session binding cannot write authoring aggregates",
            ));
        }
    }
    let finalize_requested = matches!(
        action,
        ResourceStage2WriteAction::FinalizeStep | ResourceStage2WriteAction::FinalizeVerification
    );
    let row = if finalize_requested {
        let mut nodes = authority.nodes.clone();
        persist_finalize_fence_in_nodes(&mut nodes, trusted)?;
        let nodes = serde_json::to_value(nodes).map_err(|_| postgres_tool_error())?;
        match execution_authority {
            Some(execution_authority) => transaction.query_one(
                COMMIT_CLAIMED_STAGE2_TOOL_FINALIZE_SQL,
                &[
                    &db_i64(session_id)?,
                    &trusted.owner_id,
                    &db_i64(base_revision)?,
                    &nodes,
                    &db_i64(trusted.expires_at_unix_ms)?,
                    &execution_authority.worker_id,
                    &execution_authority.execution_token,
                    &db_i64(execution_authority.execution_epoch)?,
                ],
            ),
            None => transaction.query_one(
                "UPDATE yichen_resource.resource_stage2_sessions
                 SET tool_revision = tool_revision + 1, nodes = $4, revision = revision + 1,
                     updated_at_unix_ms = (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
                 WHERE session_id = $1 AND owner_id = $2 AND tool_revision = $3
                   AND (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint < $5
                 RETURNING tool_revision",
                &[
                    &db_i64(session_id)?,
                    &trusted.owner_id,
                    &db_i64(base_revision)?,
                    &nodes,
                    &db_i64(trusted.expires_at_unix_ms)?,
                ],
            ),
        }
    } else {
        match execution_authority {
            Some(execution_authority) => transaction.query_one(
                COMMIT_CLAIMED_STAGE2_TOOL_WRITE_SQL,
                &[
                    &db_i64(session_id)?,
                    &trusted.owner_id,
                    &db_i64(base_revision)?,
                    &db_i64(trusted.expires_at_unix_ms)?,
                    &execution_authority.worker_id,
                    &execution_authority.execution_token,
                    &db_i64(execution_authority.execution_epoch)?,
                ],
            ),
            None => transaction.query_one(
                "UPDATE yichen_resource.resource_stage2_sessions
                 SET tool_revision = tool_revision + 1,
                     updated_at_unix_ms = (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
                 WHERE session_id = $1 AND owner_id = $2 AND tool_revision = $3
                   AND (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint < $4
                 RETURNING tool_revision",
                &[
                    &db_i64(session_id)?,
                    &trusted.owner_id,
                    &db_i64(base_revision)?,
                    &db_i64(trusted.expires_at_unix_ms)?,
                ],
            ),
        }
    }
    .map_err(|_| Stage2DomainError::conflict("Stage 2 tool revision changed"))?;
    let revision = db_u64(row.get(0))?;
    transaction.commit().map_err(|_| postgres_tool_error())?;
    Ok(ResourceStage2ToolWriteReceipt {
        revision,
        finalized: finalize_requested,
        artifact_ref,
    })
}

fn validate_bound_artifact_refs(
    transaction: &mut postgres::Transaction<'_>,
    session_id: u64,
    writer_run_id: &str,
    source_refs: &[String],
) -> Result<(), Stage2DomainError> {
    for reference in source_refs {
        let artifact_id = reference
            .parse::<u64>()
            .ok()
            .filter(|value| *value > 0 && value.to_string() == reference.as_str())
            .ok_or_else(|| {
                Stage2DomainError::validation("source reference is not a canonical artifact ID")
            })?;
        let exists = transaction
            .query_opt(
                "SELECT 1
                 FROM yichen_resource.resource_stage2_pending_artifacts
                 WHERE artifact_id = $1 AND session_id = $2 AND writer_run_id = $3",
                &[&db_i64(artifact_id)?, &db_i64(session_id)?, &writer_run_id],
            )
            .map_err(|_| postgres_tool_error())?
            .is_some();
        if !exists {
            return Err(Stage2DomainError::forbidden(
                "source reference is outside the active Stage 2 writer",
            ));
        }
    }
    Ok(())
}

fn apply_authoring_tool_write(
    store: &PostgresResourceIdentityStore,
    trusted: &ResourceStage2ToolTrustedContext,
    base_revision: u64,
    action: &ResourceStage2WriteAction,
) -> Result<ResourceStage2ToolWriteReceipt, Stage2DomainError> {
    let kind = trusted_aggregate_kind(trusted)?;
    let operations = match action {
        ResourceStage2WriteAction::ApplyCatalogOps { operations }
            if kind == Stage2AggregateKind::ClassificationCatalog =>
        {
            operations
        }
        ResourceStage2WriteAction::ApplyPipelineOps { operations }
            if kind == Stage2AggregateKind::PipelineCatalog =>
        {
            operations
        }
        _ => {
            return Err(Stage2DomainError::forbidden(
                "authoring action target mismatch",
            ));
        }
    };
    let payload = replacement_aggregate_payload(operations)?;
    let generation = trusted
        .generation
        .ok_or_else(|| Stage2DomainError::forbidden("generation is missing"))?;
    validate_replacement_generation(kind, payload, generation)?;
    let now_unix_ms = current_unix_ms()?;
    let current = store
        .load_stage2_aggregate(&trusted.owner_id, kind)
        .map_err(storage_tool_error)?
        .ok_or_else(|| Stage2DomainError::not_found("Stage 2 authoring aggregate is missing"))?;
    if current.revision != base_revision
        || current.aggregate_id.to_string()
            != trusted.authoring_target_id.as_deref().unwrap_or_default()
        || current.generation != generation
    {
        return Err(Stage2DomainError::conflict(
            "Stage 2 authoring target changed",
        ));
    }
    let binding = current
        .active_authoring_binding
        .ok_or_else(|| Stage2DomainError::forbidden("Stage 2 authoring binding is not active"))?;
    validate_live_authoring_binding(Some(&binding), trusted, base_revision, now_unix_ms)?;
    let aggregate = store
        .put_stage2_aggregate(
            &trusted.owner_id,
            kind,
            base_revision,
            generation,
            payload,
            Some(&binding),
            now_unix_ms,
        )
        .map_err(storage_tool_error)?;
    if aggregate.aggregate_id.to_string()
        != trusted.authoring_target_id.as_deref().unwrap_or_default()
    {
        return Err(Stage2DomainError::forbidden("authoring target changed"));
    }
    Ok(ResourceStage2ToolWriteReceipt {
        revision: aggregate.revision,
        finalized: false,
        artifact_ref: None,
    })
}

fn validate_live_authoring_binding(
    binding: Option<&ResourceStage2AuthoringBinding>,
    trusted: &ResourceStage2ToolTrustedContext,
    expected_revision: u64,
    now_unix_ms: u64,
) -> Result<(), Stage2DomainError> {
    let binding = binding
        .ok_or_else(|| Stage2DomainError::forbidden("Stage 2 authoring binding is not active"))?;
    if binding.run_id != trusted.run_id
        || binding.target_id != trusted.authoring_target_id.as_deref().unwrap_or_default()
        || binding.expected_revision != expected_revision
        || binding.expires_at_unix_ms != trusted.expires_at_unix_ms
        || binding.expires_at_unix_ms <= now_unix_ms
    {
        return Err(Stage2DomainError::forbidden(
            "Stage 2 authoring binding is stale or expired",
        ));
    }
    Ok(())
}

#[derive(Debug)]
struct SessionToolAuthority {
    tool_revision: u64,
    pipeline_id: String,
    pipeline_version: u64,
    output_schema_manifest_sha256: String,
    stage1_fact_context: ResourceStage2Stage1FactContext,
    nodes: Vec<ResourceStage2NodeState>,
}

impl SessionToolAuthority {
    fn current_node_finalized(&self, trusted: &ResourceStage2ToolTrustedContext) -> bool {
        self.nodes.iter().any(|node| {
            node.node_id == trusted.node_id.as_deref().unwrap_or_default()
                && node.status == ResourceStage2NodeStatus::Running
                && node.writer_run_id.as_deref() == Some(trusted.run_id.as_str())
                && node.finalized
        })
    }
}

fn persist_finalize_fence_in_nodes(
    nodes: &mut [ResourceStage2NodeState],
    trusted: &ResourceStage2ToolTrustedContext,
) -> Result<(), Stage2DomainError> {
    let node = nodes
        .iter_mut()
        .find(|node| {
            node.node_id == trusted.node_id.as_deref().unwrap_or_default()
                && node.status == ResourceStage2NodeStatus::Running
                && node.writer_run_id.as_deref() == Some(trusted.run_id.as_str())
        })
        .ok_or_else(|| Stage2DomainError::forbidden("Stage 2 tool run is stale"))?;
    if node.finalized {
        return Err(Stage2DomainError::conflict(
            "Stage 2 tool run is already finalized",
        ));
    }
    node.finalized = true;
    node.revision = node
        .revision
        .checked_add(1)
        .ok_or_else(|| Stage2DomainError::conflict("Stage 2 node revision overflow"))?;
    Ok(())
}

fn query_session_tool_authority<C: GenericClient>(
    client: &mut C,
    trusted: &ResourceStage2ToolTrustedContext,
    session_id: u64,
) -> Result<SessionToolAuthority, Stage2DomainError> {
    let row = client
        .query_opt(
            "SELECT generation, state, nodes, tool_revision, pipeline_id, pipeline_version,
                output_schema_manifest_sha256, stage1_fact_context
         FROM yichen_resource.resource_stage2_sessions
         WHERE session_id = $1 AND owner_id = $2 FOR UPDATE",
            &[&db_i64(session_id)?, &trusted.owner_id],
        )
        .map_err(|_| postgres_tool_error())?
        .ok_or_else(|| Stage2DomainError::not_found("Stage 2 session is missing"))?;
    let generation = db_u64(row.get(0))?;
    let state: String = row.get(1);
    let nodes: Vec<yichen_contracts::ResourceStage2NodeState> =
        serde_json::from_value(row.get(2)).map_err(|_| postgres_tool_error())?;
    let node_id = trusted
        .node_id
        .as_deref()
        .ok_or_else(|| Stage2DomainError::forbidden("node binding is missing"))?;
    let current = nodes.iter().any(|node| {
        node.node_id == node_id
            && node.status == ResourceStage2NodeStatus::Running
            && node.writer_run_id.as_deref() == Some(trusted.run_id.as_str())
            // An uncertain submit marker revokes the write capability before
            // cancellation/reconciliation, even though the run remains active.
            && node.error_code.is_none()
    });
    if Some(generation) != trusted.generation
        || !matches!(state.as_str(), "running" | "paused")
        || !current
    {
        return Err(Stage2DomainError::forbidden(
            "Stage 2 session binding is stale",
        ));
    }
    Ok(SessionToolAuthority {
        tool_revision: db_u64(row.get(3))?,
        pipeline_id: row.get(4),
        pipeline_version: db_u64(row.get(5))?,
        output_schema_manifest_sha256: row.get(6),
        stage1_fact_context: serde_json::from_value(row.get(7))
            .map_err(|_| postgres_tool_error())?,
        nodes,
    })
}

fn query_frozen_pipeline<C: GenericClient>(
    client: &mut C,
    trusted: &ResourceStage2ToolTrustedContext,
    authority: &SessionToolAuthority,
) -> Result<ResourceStage2PipelineVersion, Stage2DomainError> {
    let row = client
        .query_opt(
            "SELECT payload FROM yichen_resource.resource_stage2_aggregates
         WHERE owner_id = $1 AND aggregate_kind = 'pipeline_catalog'",
            &[&trusted.owner_id],
        )
        .map_err(|_| postgres_tool_error())?
        .ok_or_else(|| Stage2DomainError::not_found("pipeline catalog is missing"))?;
    let catalog: ResourceStage2PipelineCatalogAggregate =
        serde_json::from_value(row.get(0)).map_err(|_| postgres_tool_error())?;
    let pipeline = catalog
        .pipelines
        .iter()
        .find(|entry| entry.pipeline_id == authority.pipeline_id)
        .and_then(|entry| {
            entry
                .versions
                .iter()
                .find(|version| version.version == authority.pipeline_version)
        })
        .ok_or_else(|| Stage2DomainError::not_found("frozen pipeline version is missing"))?;
    if pipeline.output_schema_manifest_sha256 == authority.output_schema_manifest_sha256 {
        return Ok(pipeline.clone());
    }
    let effective = materialize_stage2_pipeline_for_stage1(
        pipeline,
        &ResourceIndexClassificationDefinition {
            classification_id: authority
                .stage1_fact_context
                .resolved_classification
                .classification_id
                .clone(),
            display_name: authority
                .stage1_fact_context
                .resolved_classification
                .display_name
                .clone(),
            explanation: authority
                .stage1_fact_context
                .resolved_classification
                .explanation
                .clone(),
        },
    )?;
    if effective.output_schema_manifest_sha256 != authority.output_schema_manifest_sha256 {
        return Err(Stage2DomainError::conflict(
            "pipeline manifest no longer matches the frozen session",
        ));
    }
    Ok(effective)
}

fn query_frozen_field_contracts<C: GenericClient>(
    client: &mut C,
    trusted: &ResourceStage2ToolTrustedContext,
    authority: &SessionToolAuthority,
) -> Result<BTreeMap<String, ResourceIndexPipelineFieldContract>, Stage2DomainError> {
    let pipeline = query_frozen_pipeline(client, trusted, authority)?;
    let allowed_ids = match trusted.mode {
        ResourceStage2ToolBindingMode::Information => pipeline
            .nodes
            .iter()
            .find(|node| node.node_id == trusted.node_id.as_deref().unwrap_or_default())
            .filter(|node| {
                matches!(
                    &node.config,
                    ResourceStage2PipelineNodeConfig::PromptStep { .. }
                )
            })
            .map(|node| {
                node.output_field_ids
                    .iter()
                    .map(String::as_str)
                    .collect::<BTreeSet<_>>()
            })
            .ok_or_else(|| Stage2DomainError::forbidden("bound information node is invalid"))?,
        ResourceStage2ToolBindingMode::Verification => pipeline
            .output_manifest
            .field_definitions
            .iter()
            .map(|field| field.field_id.as_str())
            .collect(),
        ResourceStage2ToolBindingMode::PipelineAuthoring => {
            return Err(Stage2DomainError::forbidden(
                "authoring has no session fields",
            ));
        }
    };
    Ok(pipeline
        .output_manifest
        .field_definitions
        .iter()
        .filter(|field| allowed_ids.contains(field.field_id.as_str()))
        .cloned()
        .map(|field| (field.field_id.clone(), field))
        .collect())
}

fn validate_postgres_finalize<C: GenericClient>(
    client: &mut C,
    trusted: &ResourceStage2ToolTrustedContext,
    authority: &SessionToolAuthority,
    session_id: u64,
) -> Result<(), Stage2DomainError> {
    let contracts = query_frozen_field_contracts(client, trusted, authority)?;
    if contracts.is_empty() {
        return Err(Stage2DomainError::validation(
            "the bound node has no fields to finalize",
        ));
    }
    let field_ids = contracts.keys().cloned().collect::<Vec<_>>();
    let rows = client
        .query(
            "SELECT field_id, field_contract, candidate_status, candidate_values,
                    candidate_source_refs, candidate_writer_run_id,
                    verification_status, verification_note, verification_writer_run_id,
                    human_draft_values, human_draft_reason, human_draft_revision, revision
             FROM yichen_resource.resource_stage2_pending_fields
             WHERE session_id = $1 AND field_id = ANY($2)",
            &[&db_i64(session_id)?, &field_ids],
        )
        .map_err(|_| postgres_tool_error())?;
    let mut fields = BTreeMap::new();
    for row in rows {
        let candidate_values = row.get::<_, Value>(3);
        let human_values = row.get::<_, Option<Value>>(9);
        let field = ResourceStage2PendingField {
            session_id: session_id.to_string(),
            field_id: row.get(0),
            field_contract: serde_json::from_value(row.get(1))
                .map_err(|_| postgres_tool_error())?,
            candidate_status: parse_candidate_status(row.get::<_, String>(2).as_str())?,
            candidate_values: candidate_values
                .as_array()
                .cloned()
                .ok_or_else(postgres_tool_error)?,
            candidate_source_refs: serde_json::from_value(row.get(4))
                .map_err(|_| postgres_tool_error())?,
            candidate_writer_run_id: row.get(5),
            verification_status: parse_verification_status(row.get::<_, String>(6).as_str())?,
            verification_note: row.get(7),
            verification_writer_run_id: row.get(8),
            human_draft_values: human_values
                .map(|value| value.as_array().cloned().ok_or_else(postgres_tool_error))
                .transpose()?,
            human_draft_reason: row.get(10),
            human_draft_revision: u64::try_from(row.get::<_, i64>(11))
                .map_err(|_| postgres_tool_error())?,
            revision: db_u64(row.get(12))?,
        };
        field
            .validate()
            .map_err(|error| Stage2DomainError::validation(error.to_string()))?;
        fields.insert(field.field_id.clone(), field);
    }
    for (field_id, contract) in &contracts {
        let field = fields.get(field_id).ok_or_else(|| {
            Stage2DomainError::validation(format!("field {field_id} has not been written"))
        })?;
        if &field.field_contract != contract {
            return Err(Stage2DomainError::conflict(format!(
                "field {field_id} no longer matches the frozen manifest"
            )));
        }
        validate_candidate_status(contract, field)?;
        match trusted.mode {
            ResourceStage2ToolBindingMode::Information => {
                if field.candidate_writer_run_id.as_deref() != Some(trusted.run_id.as_str()) {
                    return Err(Stage2DomainError::validation(format!(
                        "field {field_id} was not completed by the active writer"
                    )));
                }
            }
            ResourceStage2ToolBindingMode::Verification => {
                if field.verification_writer_run_id.as_deref() != Some(trusted.run_id.as_str())
                    || field.verification_status == ResourceStage2VerificationStatus::Pending
                {
                    return Err(Stage2DomainError::validation(format!(
                        "field {field_id} has no final verification from the active writer"
                    )));
                }
                validate_verification_matrix(contract, field)?;
            }
            ResourceStage2ToolBindingMode::PipelineAuthoring => {
                return Err(Stage2DomainError::invalid_state(
                    "authoring actions do not finalize session fields",
                ));
            }
        }
    }
    Ok(())
}

fn load_frozen_field_contracts(
    store: &PostgresResourceIdentityStore,
    trusted: &ResourceStage2ToolTrustedContext,
    session_id: u64,
) -> Result<BTreeMap<String, ResourceIndexPipelineFieldContract>, Stage2DomainError> {
    let mut client = store.client().map_err(|_| postgres_tool_error())?;
    let authority = query_session_tool_authority(&mut **client, trusted, session_id)?;
    query_frozen_field_contracts(&mut **client, trusted, &authority)
}

fn load_frozen_pipeline_and_nodes(
    store: &PostgresResourceIdentityStore,
    trusted: &ResourceStage2ToolTrustedContext,
    session_id: u64,
) -> Result<(ResourceStage2PipelineVersion, Vec<ResourceStage2NodeState>), Stage2DomainError> {
    let mut client = store.client().map_err(|_| postgres_tool_error())?;
    let authority = query_session_tool_authority(&mut **client, trusted, session_id)?;
    let pipeline = query_frozen_pipeline(&mut **client, trusted, &authority)?;
    Ok((pipeline, authority.nodes))
}

fn visible_candidate_field_ids(
    pipeline: &ResourceStage2PipelineVersion,
    session_nodes: &[ResourceStage2NodeState],
    current_node_id: &str,
) -> Result<BTreeSet<String>, Stage2DomainError> {
    if !pipeline
        .nodes
        .iter()
        .any(|node| node.node_id == current_node_id)
    {
        return Err(Stage2DomainError::not_found(
            "bound pipeline node is missing",
        ));
    }
    let mut ancestors = BTreeSet::new();
    let mut frontier = vec![current_node_id.to_owned()];
    while let Some(target) = frontier.pop() {
        for edge in pipeline.edges.iter().filter(|edge| edge.to_node == target) {
            if ancestors.insert(edge.from_node.clone()) {
                frontier.push(edge.from_node.clone());
            }
        }
    }
    let completed = session_nodes
        .iter()
        .filter(|node| {
            ancestors.contains(&node.node_id)
                && node.finalized
                && matches!(
                    node.status,
                    ResourceStage2NodeStatus::Succeeded | ResourceStage2NodeStatus::Skipped
                )
        })
        .map(|node| node.node_id.as_str())
        .collect::<BTreeSet<_>>();
    Ok(pipeline
        .nodes
        .iter()
        .filter(|node| completed.contains(node.node_id.as_str()))
        .flat_map(|node| node.output_field_ids.iter().cloned())
        .collect())
}

fn load_session_tool_revision(
    store: &PostgresResourceIdentityStore,
    trusted: &ResourceStage2ToolTrustedContext,
    session_id: u64,
) -> Result<u64, Stage2DomainError> {
    let mut client = store.client().map_err(|_| postgres_tool_error())?;
    Ok(query_session_tool_authority(&mut **client, trusted, session_id)?.tool_revision)
}

fn load_stage2_artifact(
    store: &PostgresResourceIdentityStore,
    trusted: &ResourceStage2ToolTrustedContext,
    session_id: u64,
    artifact_ref: &str,
) -> Result<Value, Stage2DomainError> {
    let artifact_id = artifact_ref
        .parse::<u64>()
        .ok()
        .filter(|value| *value > 0 && value.to_string() == artifact_ref)
        .ok_or_else(|| Stage2DomainError::validation("artifact reference is invalid"))?;
    let mut client = store.client().map_err(|_| postgres_tool_error())?;
    let row = client
        .query_opt(
            "SELECT writer_run_id, media_type, content, revision
         FROM yichen_resource.resource_stage2_pending_artifacts
         WHERE artifact_id = $1 AND session_id = $2",
            &[&db_i64(artifact_id)?, &db_i64(session_id)?],
        )
        .map_err(|_| postgres_tool_error())?
        .ok_or_else(|| Stage2DomainError::not_found("Stage 2 artifact is missing"))?;
    let writer_run_id = row.get::<_, String>(0);
    let media_type = row.get::<_, String>(1);
    let content = row.get::<_, Value>(2);
    let revision = db_u64(row.get(3))?;
    drop(client);
    let visible = match trusted.mode {
        ResourceStage2ToolBindingMode::Information if writer_run_id == trusted.run_id => true,
        ResourceStage2ToolBindingMode::Information => {
            let (pipeline, nodes) = load_frozen_pipeline_and_nodes(store, trusted, session_id)?;
            let visible_fields = visible_candidate_field_ids(
                &pipeline,
                &nodes,
                trusted.node_id.as_deref().unwrap_or_default(),
            )?;
            store
                .load_stage2_pending_fields(session_id)
                .map_err(storage_tool_error)?
                .into_iter()
                .any(|field| {
                    visible_fields.contains(&field.field_id)
                        && field.candidate_writer_run_id.as_deref() == Some(writer_run_id.as_str())
                        && field
                            .candidate_source_refs
                            .iter()
                            .any(|reference| reference == artifact_ref)
                })
        }
        ResourceStage2ToolBindingMode::Verification => store
            .load_stage2_pending_fields(session_id)
            .map_err(storage_tool_error)?
            .into_iter()
            .any(|field| {
                field.candidate_writer_run_id.as_deref() == Some(writer_run_id.as_str())
                    && field
                        .candidate_source_refs
                        .iter()
                        .any(|reference| reference == artifact_ref)
            }),
        ResourceStage2ToolBindingMode::PipelineAuthoring => false,
    };
    if !visible {
        return Err(Stage2DomainError::forbidden(
            "Stage 2 artifact is outside the bound run or visible candidate set",
        ));
    }
    Ok(serde_json::json!({
        "artifact_ref": artifact_ref,
        "media_type": media_type,
        "content": content,
        "revision": revision,
    }))
}

fn ensure_session_tool_revision(
    store: &PostgresResourceIdentityStore,
    trusted: &ResourceStage2ToolTrustedContext,
    session_id: u64,
    expected_revision: u64,
) -> Result<(), Stage2DomainError> {
    if load_session_tool_revision(store, trusted, session_id)? != expected_revision {
        return Err(Stage2DomainError::conflict("Stage 2 tool revision changed"));
    }
    Ok(())
}

fn trusted_session_id(
    trusted: &ResourceStage2ToolTrustedContext,
) -> Result<u64, Stage2DomainError> {
    let value = trusted
        .session_id
        .as_deref()
        .ok_or_else(|| Stage2DomainError::forbidden("session binding is missing"))?;
    let parsed = value
        .parse::<u64>()
        .ok()
        .filter(|parsed| *parsed > 0 && parsed.to_string() == value)
        .ok_or_else(|| Stage2DomainError::forbidden("session ID is not canonical"))?;
    Ok(parsed)
}

fn validate_postgres_trusted_shape(
    trusted: &ResourceStage2ToolTrustedContext,
) -> Result<(), Stage2DomainError> {
    if trusted.owner_id.is_empty()
        || trusted.run_id.is_empty()
        || !trusted.owner_id.is_ascii()
        || !trusted.run_id.is_ascii()
        || trusted.owner_id.chars().any(char::is_whitespace)
        || trusted.run_id.chars().any(char::is_whitespace)
    {
        return Err(Stage2DomainError::forbidden(
            "trusted tool identity is invalid",
        ));
    }
    let valid = match trusted.mode {
        ResourceStage2ToolBindingMode::Information
        | ResourceStage2ToolBindingMode::Verification => {
            trusted.session_id.is_some()
                && trusted.node_id.is_some()
                && trusted.generation.is_some()
                && trusted.authoring_target.is_none()
                && trusted.authoring_target_id.is_none()
        }
        ResourceStage2ToolBindingMode::PipelineAuthoring => {
            trusted.session_id.is_none()
                && trusted.node_id.is_none()
                && trusted.generation.is_some()
                && trusted.authoring_target.is_some()
                && trusted.authoring_target_id.is_some()
        }
    };
    if !valid {
        return Err(Stage2DomainError::forbidden(
            "trusted tool target is invalid",
        ));
    }
    Ok(())
}

fn trusted_aggregate_kind(
    trusted: &ResourceStage2ToolTrustedContext,
) -> Result<Stage2AggregateKind, Stage2DomainError> {
    match trusted.authoring_target {
        Some(ResourceStage2AuthoringTargetKind::ClassificationCatalog) => {
            Ok(Stage2AggregateKind::ClassificationCatalog)
        }
        Some(ResourceStage2AuthoringTargetKind::PipelineCatalog) => {
            Ok(Stage2AggregateKind::PipelineCatalog)
        }
        None => Err(Stage2DomainError::forbidden("authoring target is missing")),
    }
}

fn postgres_read_action_allowed(
    trusted: &ResourceStage2ToolTrustedContext,
    action: &ResourceStage2ReadAction,
) -> bool {
    match trusted.mode {
        ResourceStage2ToolBindingMode::Information => matches!(
            action,
            ResourceStage2ReadAction::ReadContext
                | ResourceStage2ReadAction::ReadFieldContractPage { .. }
                | ResourceStage2ReadAction::ReadVisibleCandidatePage { .. }
                | ResourceStage2ReadAction::ReadArtifactRef { .. }
        ),
        ResourceStage2ToolBindingMode::Verification => matches!(
            action,
            ResourceStage2ReadAction::ReadContext
                | ResourceStage2ReadAction::ReadFieldContractPage { .. }
                | ResourceStage2ReadAction::ReadLockedCandidatePage { .. }
                | ResourceStage2ReadAction::ReadArtifactRef { .. }
        ),
        ResourceStage2ToolBindingMode::PipelineAuthoring => match trusted.authoring_target {
            Some(ResourceStage2AuthoringTargetKind::ClassificationCatalog) => matches!(
                action,
                ResourceStage2ReadAction::ReadCatalogDraft { .. }
                    | ResourceStage2ReadAction::ReadValidationPage { .. }
            ),
            Some(ResourceStage2AuthoringTargetKind::PipelineCatalog) => matches!(
                action,
                ResourceStage2ReadAction::ReadPipelineDraft { .. }
                    | ResourceStage2ReadAction::ReadValidationPage { .. }
            ),
            None => false,
        },
    }
}

fn authoring_page(
    action: &ResourceStage2ReadAction,
) -> Result<(&Option<String>, u16), Stage2DomainError> {
    match action {
        ResourceStage2ReadAction::ReadCatalogDraft { cursor, page_size }
        | ResourceStage2ReadAction::ReadPipelineDraft { cursor, page_size }
        | ResourceStage2ReadAction::ReadValidationPage { cursor, page_size } => {
            Ok((cursor, *page_size))
        }
        _ => Err(Stage2DomainError::forbidden(
            "authoring binding cannot read session data",
        )),
    }
}

fn paged_tool_result(
    entries: Vec<Value>,
    cursor: &Option<String>,
    page_size: u16,
    revision: u64,
) -> Result<ResourceStage2ToolPage, Stage2DomainError> {
    if page_size == 0 || page_size > 100 || cursor.as_ref().is_some_and(|cursor| cursor.len() > 512)
    {
        return Err(Stage2DomainError::validation(
            "page request is outside the supported range",
        ));
    }
    let offset = match cursor {
        None => 0,
        Some(value) => value
            .parse::<usize>()
            .ok()
            .filter(|offset| offset.to_string().as_str() == value.as_str())
            .ok_or_else(|| Stage2DomainError::validation("page cursor is invalid"))?,
    };
    if offset > entries.len() {
        return Err(Stage2DomainError::validation(
            "page cursor is outside the result",
        ));
    }
    let end = offset
        .saturating_add(usize::from(page_size))
        .min(entries.len());
    Ok(ResourceStage2ToolPage {
        next_cursor: (end < entries.len()).then(|| end.to_string()),
        entries: entries[offset..end].to_vec(),
        revision,
    })
}

fn replacement_aggregate_payload(
    operations: &[ResourceStage2AuthoringOperation],
) -> Result<&Value, Stage2DomainError> {
    if operations.len() != 1 {
        return Err(Stage2DomainError::validation(
            "authoring requires one replace_aggregate operation",
        ));
    }
    match &operations[0] {
        ResourceStage2AuthoringOperation::ReplaceAggregate { payload } if payload.is_object() => {
            Ok(payload)
        }
        ResourceStage2AuthoringOperation::ReplaceAggregate { .. } => Err(
            Stage2DomainError::validation("authoring replacement payload is required"),
        ),
    }
}

fn validate_replacement_generation(
    kind: Stage2AggregateKind,
    payload: &Value,
    generation: u64,
) -> Result<(), Stage2DomainError> {
    let payload_generation = match kind {
        Stage2AggregateKind::ClassificationCatalog => serde_json::from_value::<
            yichen_contracts::ResourceStage2ClassificationCatalogAggregate,
        >(payload.clone())
        .map(|payload| payload.generation),
        Stage2AggregateKind::PipelineCatalog => {
            serde_json::from_value::<ResourceStage2PipelineCatalogAggregate>(payload.clone())
                .map(|payload| payload.generation)
        }
    }
    .map_err(|_| Stage2DomainError::validation("replacement aggregate payload is invalid"))?;
    if payload_generation != generation {
        return Err(Stage2DomainError::conflict(
            "replacement aggregate generation does not match the binding",
        ));
    }
    Ok(())
}

fn candidate_status_text(status: ResourceStage2CandidateStatus) -> &'static str {
    match status {
        ResourceStage2CandidateStatus::Missing => "missing",
        ResourceStage2CandidateStatus::Present => "present",
        ResourceStage2CandidateStatus::Unknown => "unknown",
        ResourceStage2CandidateStatus::NotApplicable => "not_applicable",
    }
}

fn parse_candidate_status(
    status: &str,
) -> Result<ResourceStage2CandidateStatus, Stage2DomainError> {
    match status {
        "missing" => Ok(ResourceStage2CandidateStatus::Missing),
        "present" => Ok(ResourceStage2CandidateStatus::Present),
        "unknown" => Ok(ResourceStage2CandidateStatus::Unknown),
        "not_applicable" => Ok(ResourceStage2CandidateStatus::NotApplicable),
        _ => Err(postgres_tool_error()),
    }
}

fn verification_status_text(status: ResourceStage2VerificationStatus) -> &'static str {
    match status {
        ResourceStage2VerificationStatus::Pending => "pending",
        ResourceStage2VerificationStatus::Passed => "passed",
        ResourceStage2VerificationStatus::NeedsModification => "needs_modification",
        ResourceStage2VerificationStatus::AllowedUnknown => "allowed_unknown",
    }
}

fn parse_verification_status(
    status: &str,
) -> Result<ResourceStage2VerificationStatus, Stage2DomainError> {
    match status {
        "pending" => Ok(ResourceStage2VerificationStatus::Pending),
        "passed" => Ok(ResourceStage2VerificationStatus::Passed),
        "needs_modification" => Ok(ResourceStage2VerificationStatus::NeedsModification),
        "allowed_unknown" => Ok(ResourceStage2VerificationStatus::AllowedUnknown),
        _ => Err(postgres_tool_error()),
    }
}

fn db_i64(value: u64) -> Result<i64, Stage2DomainError> {
    i64::try_from(value).map_err(|_| Stage2DomainError::validation("numeric value is too large"))
}

fn db_u64(value: i64) -> Result<u64, Stage2DomainError> {
    u64::try_from(value)
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(postgres_tool_error)
}

fn current_unix_ms() -> Result<u64, Stage2DomainError> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| postgres_tool_error())?
        .as_millis();
    u64::try_from(millis).map_err(|_| postgres_tool_error())
}

fn storage_tool_error(error: Stage2StorageError) -> Stage2DomainError {
    match error.kind() {
        Stage2StorageErrorKind::ReviewPending | Stage2StorageErrorKind::RevisionConflict => {
            Stage2DomainError::conflict(error.to_string())
        }
        Stage2StorageErrorKind::NotFound | Stage2StorageErrorKind::SourceNotVerified => {
            Stage2DomainError::not_found(error.to_string())
        }
        Stage2StorageErrorKind::InvalidInput => Stage2DomainError::validation(error.to_string()),
        Stage2StorageErrorKind::StorageUnavailable => {
            Stage2DomainError::new(Stage2DomainErrorKind::Storage, error.to_string())
        }
        Stage2StorageErrorKind::StorageIntegrity => {
            Stage2DomainError::new(Stage2DomainErrorKind::StorageIntegrity, error.to_string())
        }
    }
}

fn postgres_tool_error() -> Stage2DomainError {
    Stage2DomainError::new(
        Stage2DomainErrorKind::Storage,
        "Stage 2 PostgreSQL tool store failed",
    )
}

fn assert_not_expired(
    trusted: &ResourceStage2ToolTrustedContext,
    now_unix_ms: u64,
) -> Result<(), Stage2DomainError> {
    if trusted.expires_at_unix_ms <= now_unix_ms {
        return Err(Stage2DomainError::new(
            Stage2DomainErrorKind::Expired,
            "trusted Stage 2 tool binding has expired",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage2::{
        RESOURCE_STAGE1_PUBLICATION_STAGE_ID, RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        Stage2RunOutcome, mark_stage2_node_started, prepare_stage2_session, reconcile_stage2_run,
        resolve_stage2_pipeline, seed_stage2_catalogs, start_stage2_session,
    };
    use yichen_contracts::{ResourceStage2FieldWrite, ResourceStage2Stage1SourceRef};

    #[derive(Default)]
    struct MemoryStore {
        current: bool,
        current_revision: u64,
        pending: Vec<ResourceStage2PendingField>,
        writes: usize,
    }

    impl Stage2ToolStore for MemoryStore {
        fn assert_binding_current(
            &self,
            _trusted: &ResourceStage2ToolTrustedContext,
        ) -> Result<(), Stage2DomainError> {
            if self.current {
                Ok(())
            } else {
                Err(Stage2DomainError::forbidden("stale binding"))
            }
        }

        fn current_revision(
            &self,
            _trusted: &ResourceStage2ToolTrustedContext,
        ) -> Result<u64, Stage2DomainError> {
            if self.current {
                Ok(self.current_revision)
            } else {
                Err(Stage2DomainError::forbidden("stale binding"))
            }
        }

        fn read_action(
            &self,
            _trusted: &ResourceStage2ToolTrustedContext,
            _base_revision: u64,
            _action: &ResourceStage2ReadAction,
        ) -> Result<ResourceStage2ToolPage, Stage2DomainError> {
            Ok(ResourceStage2ToolPage {
                next_cursor: None,
                entries: Vec::new(),
                revision: 1,
            })
        }

        fn pending_fields(
            &self,
            _trusted: &ResourceStage2ToolTrustedContext,
        ) -> Result<Vec<ResourceStage2PendingField>, Stage2DomainError> {
            Ok(self.pending.clone())
        }

        fn write_action(
            &mut self,
            _trusted: &ResourceStage2ToolTrustedContext,
            expected_revision: u64,
            action: &ResourceStage2WriteAction,
            _execution_authority: Option<&Stage2ExecutionAuthority>,
        ) -> Result<ResourceStage2ToolWriteReceipt, Stage2DomainError> {
            self.writes += 1;
            Ok(ResourceStage2ToolWriteReceipt {
                revision: expected_revision + 1,
                finalized: matches!(
                    action,
                    ResourceStage2WriteAction::FinalizeStep
                        | ResourceStage2WriteAction::FinalizeVerification
                ),
                artifact_ref: None,
            })
        }
    }

    fn information_binding() -> (
        Stage2ToolBinding,
        ResourceIndexPipelineFieldContract,
        yichen_contracts::ResourceStage2Session,
    ) {
        let (classifications, pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        let resolved = resolve_stage2_pipeline(
            &classifications,
            &pipelines,
            RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        )
        .expect("resolve");
        let mut session = prepare_stage2_session(
            "session-1",
            "owner-1",
            1,
            "item-1",
            ResourceStage2Stage1SourceRef {
                record_id: "record-1".to_owned(),
                publication_revision: 1,
                data_revision: 1,
                index_revision: 1,
                stage_id: RESOURCE_STAGE1_PUBLICATION_STAGE_ID.to_owned(),
                schema_manifest_sha256: "a".repeat(64),
            },
            crate::stage2::test_stage2_fact_context(&resolved),
            &resolved,
        )
        .expect("prepare");
        start_stage2_session(&mut session, &resolved.pipeline).expect("start");
        mark_stage2_node_started(&mut session, &resolved.pipeline, "input", "run-input")
            .expect("start input");
        reconcile_stage2_run(
            &mut session,
            "input",
            "run-input",
            Stage2RunOutcome::Succeeded {
                tool_finalized: true,
            },
        )
        .expect("finish input");
        for node_id in ["resource-definition", "encyclopedia"] {
            let run_id = format!("run-{node_id}");
            mark_stage2_node_started(&mut session, &resolved.pipeline, node_id, &run_id)
                .expect("start predecessor");
            reconcile_stage2_run(
                &mut session,
                node_id,
                &run_id,
                Stage2RunOutcome::Succeeded {
                    tool_finalized: true,
                },
            )
            .expect("finish predecessor");
        }
        mark_stage2_node_started(&mut session, &resolved.pipeline, "tags", "run-tags")
            .expect("start tags");
        let binding = Stage2ToolBinding::for_session(
            ResourceStage2ToolTrustedContext {
                owner_id: "owner-1".to_owned(),
                run_id: "run-tags".to_owned(),
                mode: ResourceStage2ToolBindingMode::Information,
                session_id: Some("session-1".to_owned()),
                node_id: Some("tags".to_owned()),
                authoring_target: None,
                authoring_target_id: None,
                generation: Some(session.generation),
                expires_at_unix_ms: 10_000,
            },
            &session,
            &resolved.pipeline,
            1,
        )
        .expect("binding");
        let field_id = resolved
            .pipeline
            .nodes
            .iter()
            .find(|node| node.node_id == "tags")
            .and_then(|node| node.output_field_ids.first())
            .expect("tags field");
        let contract = resolved
            .pipeline
            .output_manifest
            .field_definitions
            .iter()
            .find(|field| field.field_id == *field_id)
            .cloned()
            .expect("bound field contract");
        (binding, contract, session)
    }

    #[test]
    fn host_reads_the_dedicated_tool_revision_before_writing() {
        let (binding, _, _) = information_binding();
        let service = Stage2ToolService::new(MemoryStore {
            current: true,
            current_revision: 7,
            ..MemoryStore::default()
        });

        assert_eq!(
            service
                .current_revision(&binding, 2)
                .expect("current tool revision"),
            7
        );
        assert_eq!(service.store().writes, 0);
    }

    #[test]
    fn malformed_store_pages_and_receipts_are_storage_integrity() {
        let page_error = validate_stage2_tool_page(ResourceStage2ToolPage {
            next_cursor: None,
            entries: Vec::new(),
            revision: 0,
        })
        .expect_err("zero page revision must be rejected");
        assert_eq!(page_error.kind(), Stage2DomainErrorKind::StorageIntegrity);

        let cases = [
            (
                ResourceStage2WriteAction::UpsertFields { fields: Vec::new() },
                ResourceStage2ToolWriteReceipt {
                    revision: 0,
                    finalized: false,
                    artifact_ref: None,
                },
            ),
            (
                ResourceStage2WriteAction::FinalizeStep,
                ResourceStage2ToolWriteReceipt {
                    revision: 1,
                    finalized: false,
                    artifact_ref: None,
                },
            ),
            (
                ResourceStage2WriteAction::AppendArtifact {
                    artifact: yichen_contracts::ResourceStage2ArtifactWrite {
                        media_type: "application/json".to_owned(),
                        content: serde_json::json!({}),
                    },
                },
                ResourceStage2ToolWriteReceipt {
                    revision: 1,
                    finalized: false,
                    artifact_ref: None,
                },
            ),
        ];
        for (action, receipt) in cases {
            let error = validate_stage2_tool_write_receipt(&action, receipt)
                .expect_err("malformed receipt must be rejected");
            assert_eq!(error.kind(), Stage2DomainErrorKind::StorageIntegrity);
        }
    }

    #[test]
    fn model_write_cannot_escape_bound_node_fields() {
        let (binding, _, _) = information_binding();
        let mut service = Stage2ToolService::new(MemoryStore {
            current: true,
            ..MemoryStore::default()
        });
        let error = service
            .write(
                &binding,
                &ResourceStage2WriteRequest {
                    base_revision: 1,
                    action: ResourceStage2WriteAction::UpsertFields {
                        fields: vec![ResourceStage2FieldWrite {
                            field_id: "reading_review".to_owned(),
                            status: ResourceStage2CandidateStatus::Present,
                            values: vec![serde_json::json!("not allowed")],
                            source_refs: Vec::new(),
                        }],
                    },
                },
                2,
            )
            .expect_err("field escape");
        assert_eq!(error.kind(), Stage2DomainErrorKind::Forbidden);
        assert_eq!(service.store().writes, 0);
    }

    #[test]
    fn explicit_unknown_status_respects_the_field_policy() {
        let (binding, contract, _) = information_binding();
        assert_eq!(
            contract.unknown_policy,
            ResourceIndexPipelineUnknownPolicy::Forbidden
        );
        let mut service = Stage2ToolService::new(MemoryStore {
            current: true,
            ..MemoryStore::default()
        });
        let error = service
            .write(
                &binding,
                &ResourceStage2WriteRequest {
                    base_revision: 1,
                    action: ResourceStage2WriteAction::UpsertFields {
                        fields: vec![ResourceStage2FieldWrite {
                            field_id: contract.field_id,
                            status: ResourceStage2CandidateStatus::Unknown,
                            values: Vec::new(),
                            source_refs: Vec::new(),
                        }],
                    },
                },
                2,
            )
            .expect_err("unknown forbidden by field contract");
        assert_eq!(error.kind(), Stage2DomainErrorKind::Validation);
        assert_eq!(service.store().writes, 0);
    }

    #[test]
    fn finalize_requires_exact_writer_candidate() {
        let (binding, contract, _) = information_binding();
        let pending = ResourceStage2PendingField {
            session_id: "session-1".to_owned(),
            field_id: contract.field_id.clone(),
            field_contract: contract,
            candidate_status: ResourceStage2CandidateStatus::Present,
            candidate_values: vec![serde_json::json!("short review")],
            candidate_source_refs: Vec::new(),
            candidate_writer_run_id: Some("another-run".to_owned()),
            verification_status: ResourceStage2VerificationStatus::Pending,
            verification_note: String::new(),
            verification_writer_run_id: None,
            human_draft_values: None,
            human_draft_reason: None,
            human_draft_revision: 0,
            revision: 1,
        };
        let mut service = Stage2ToolService::new(MemoryStore {
            current: true,
            current_revision: 1,
            pending: vec![pending],
            writes: 0,
        });
        assert!(
            service
                .write(
                    &binding,
                    &ResourceStage2WriteRequest {
                        base_revision: 1,
                        action: ResourceStage2WriteAction::FinalizeStep,
                    },
                    2,
                )
                .is_err()
        );
        assert_eq!(service.store().writes, 0);
    }

    #[test]
    fn expired_or_live_rejected_binding_never_reaches_storage() {
        let (mut binding, _, _) = information_binding();
        binding.trusted.expires_at_unix_ms = 2;
        let service = Stage2ToolService::new(MemoryStore {
            current: true,
            ..MemoryStore::default()
        });
        assert_eq!(
            service
                .read(
                    &binding,
                    &ResourceStage2ReadRequest {
                        base_revision: 1,
                        action: ResourceStage2ReadAction::ReadContext,
                    },
                    2,
                )
                .expect_err("expired")
                .kind(),
            Stage2DomainErrorKind::Expired
        );
    }

    #[test]
    fn read_context_entry_exposes_the_exact_frozen_stage1_fact_context() {
        let (classifications, pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        let resolved = resolve_stage2_pipeline(
            &classifications,
            &pipelines,
            RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        )
        .expect("resolve");
        let session = prepare_stage2_session(
            "session-context",
            "owner-1",
            1,
            "item-1",
            ResourceStage2Stage1SourceRef {
                record_id: "record-1".to_owned(),
                publication_revision: 1,
                data_revision: 1,
                index_revision: 1,
                stage_id: RESOURCE_STAGE1_PUBLICATION_STAGE_ID.to_owned(),
                schema_manifest_sha256: "a".repeat(64),
            },
            crate::stage2::test_stage2_fact_context(&resolved),
            &resolved,
        )
        .expect("prepare");
        let expected = session.stage1_fact_context.clone();
        let entry = stage2_session_read_context_entry(session).expect("read context entry");
        let exposed: yichen_contracts::ResourceStage2Session =
            serde_json::from_value(entry).expect("typed session context");
        assert_eq!(exposed.stage1_fact_context, expected);
        exposed
            .stage1_fact_context
            .validate()
            .expect("digest-bound facts");
    }

    #[test]
    fn finalize_sets_one_durable_fence_and_rejects_a_second_write() {
        let (binding, _, _) = information_binding();
        let trusted = binding.trusted_context();
        let mut nodes = vec![ResourceStage2NodeState {
            node_id: trusted.node_id.clone().expect("node ID"),
            status: ResourceStage2NodeStatus::Running,
            finalized: false,
            writer_run_id: Some(trusted.run_id.clone()),
            attempt_count: 1,
            error_code: None,
            revision: 1,
        }];
        persist_finalize_fence_in_nodes(&mut nodes, trusted).expect("first finalize");
        assert!(nodes[0].finalized);
        assert_eq!(nodes[0].revision, 2);
        assert_eq!(
            persist_finalize_fence_in_nodes(&mut nodes, trusted)
                .expect_err("fence cannot be reopened")
                .kind(),
            Stage2DomainErrorKind::Conflict
        );
    }

    #[test]
    fn information_visibility_contains_only_completed_ancestor_fields() {
        let (_, pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        let pipeline = &pipelines.pipelines[0].versions[0];
        let completed = |node_id: &str| ResourceStage2NodeState {
            node_id: node_id.to_owned(),
            status: ResourceStage2NodeStatus::Succeeded,
            finalized: true,
            writer_run_id: Some(format!("run-{node_id}")),
            attempt_count: 1,
            error_code: None,
            revision: 2,
        };
        let nodes = vec![
            completed("input"),
            completed("resource-definition"),
            completed("tags"),
            ResourceStage2NodeState {
                node_id: "encyclopedia".to_owned(),
                status: ResourceStage2NodeStatus::Running,
                finalized: false,
                writer_run_id: Some("run-encyclopedia".to_owned()),
                attempt_count: 1,
                error_code: None,
                revision: 1,
            },
        ];
        let fields =
            visible_candidate_field_ids(pipeline, &nodes, "encyclopedia").expect("visible fields");
        assert_eq!(fields, BTreeSet::from(["resource_definition".to_owned()]));
        assert!(!fields.contains("tags"));
        assert!(!fields.contains("encyclopedia"));
    }

    #[test]
    fn verification_lane_cannot_read_authoring_validation_pages() {
        let trusted = ResourceStage2ToolTrustedContext {
            owner_id: "owner-1".to_owned(),
            run_id: "run-1".to_owned(),
            mode: ResourceStage2ToolBindingMode::Verification,
            session_id: Some("1".to_owned()),
            node_id: Some("verify".to_owned()),
            authoring_target: None,
            authoring_target_id: None,
            generation: Some(1),
            expires_at_unix_ms: 10_000,
        };
        assert!(!postgres_read_action_allowed(
            &trusted,
            &ResourceStage2ReadAction::ReadValidationPage {
                cursor: None,
                page_size: 20,
            },
        ));
    }

    #[test]
    fn postgres_identity_store_is_the_production_stage2_tool_store() {
        fn assert_store<T: Stage2ToolStore>() {}
        assert_store::<PostgresResourceIdentityStore>();
    }

    #[test]
    fn claimed_tool_writes_reject_an_expired_lease_even_when_revision_is_unchanged() {
        for sql in [
            COMMIT_CLAIMED_STAGE2_TOOL_WRITE_SQL,
            COMMIT_CLAIMED_STAGE2_TOOL_FINALIZE_SQL,
        ] {
            for required in [
                "execution_worker_id",
                "execution_token",
                "execution_epoch",
                "execution_lease_expires_at_unix_ms",
                "clock_timestamp()",
                "tool_revision",
            ] {
                assert!(sql.contains(required));
            }
        }
    }

    #[test]
    fn authoring_protocol_accepts_only_one_explicit_aggregate_replacement() {
        let payload = serde_json::json!({"catalog_id": "catalog-1"});
        let operations = vec![ResourceStage2AuthoringOperation::ReplaceAggregate {
            payload: payload.clone(),
        }];
        assert_eq!(
            replacement_aggregate_payload(&operations).expect("valid"),
            &payload
        );
        assert!(replacement_aggregate_payload(&[]).is_err());
        assert!(
            replacement_aggregate_payload(&[ResourceStage2AuthoringOperation::ReplaceAggregate {
                payload: Value::Null
            }])
            .is_err()
        );
    }

    #[test]
    fn authoring_binding_requires_exact_run_revision_target_and_expiry() {
        let trusted = ResourceStage2ToolTrustedContext {
            owner_id: "owner-1".to_owned(),
            run_id: "run-7".to_owned(),
            mode: ResourceStage2ToolBindingMode::PipelineAuthoring,
            session_id: None,
            node_id: None,
            authoring_target: Some(ResourceStage2AuthoringTargetKind::PipelineCatalog),
            authoring_target_id: Some("12".to_owned()),
            generation: Some(3),
            expires_at_unix_ms: 9_000,
        };
        let binding = ResourceStage2AuthoringBinding {
            binding_id: "41".to_owned(),
            run_id: "run-7".to_owned(),
            target_id: "12".to_owned(),
            expected_revision: 5,
            expires_at_unix_ms: 9_000,
        };
        assert!(validate_live_authoring_binding(Some(&binding), &trusted, 5, 8_000).is_ok());
        assert!(validate_live_authoring_binding(Some(&binding), &trusted, 6, 8_000).is_err());
        assert!(validate_live_authoring_binding(Some(&binding), &trusted, 5, 9_000).is_err());
        assert!(validate_live_authoring_binding(None, &trusted, 5, 8_000).is_err());
    }

    #[test]
    fn numeric_cursor_is_bounded_and_revision_is_preserved() {
        let page = paged_tool_result(
            vec![
                serde_json::json!(1),
                serde_json::json!(2),
                serde_json::json!(3),
            ],
            &Some("1".to_owned()),
            1,
            9,
        )
        .expect("page");
        assert_eq!(page.entries, vec![serde_json::json!(2)]);
        assert_eq!(page.next_cursor.as_deref(), Some("2"));
        assert_eq!(page.revision, 9);
        assert!(paged_tool_result(Vec::new(), &Some("01".to_owned()), 1, 1).is_err());
    }

    #[test]
    fn postgres_store_rechecks_read_lane_and_authoring_target() {
        let session = ResourceStage2ToolTrustedContext {
            owner_id: "owner-1".to_owned(),
            run_id: "run-1".to_owned(),
            mode: ResourceStage2ToolBindingMode::Information,
            session_id: Some("1".to_owned()),
            node_id: Some("node-1".to_owned()),
            authoring_target: None,
            authoring_target_id: None,
            generation: Some(1),
            expires_at_unix_ms: u64::MAX,
        };
        assert!(postgres_read_action_allowed(
            &session,
            &ResourceStage2ReadAction::ReadContext,
        ));
        assert!(!postgres_read_action_allowed(
            &session,
            &ResourceStage2ReadAction::ReadPipelineDraft {
                cursor: None,
                page_size: 10,
            },
        ));
    }
}
