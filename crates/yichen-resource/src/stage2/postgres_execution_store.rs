use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use postgres::Transaction;
use serde_json::{Value, json};
use yichen_contracts::{
    ResourceIndexPipelineFieldContract, ResourceStage2CandidateStatus,
    ResourceStage2PipelineCatalogAggregate, ResourceStage2PipelineNodeConfig,
    ResourceStage2PipelineVersion, ResourceStage2Session, ResourceStage2SessionState,
    ResourceStage2Stage1SourceRef,
};

use crate::stage2_review::{Stage2ReviewError, Stage2ReviewErrorKind};
use crate::stage2_storage::{
    Stage2AggregateKind, Stage2AggregatePayload, Stage2ExecutionAuthority, Stage2StorageError,
    Stage2StorageErrorKind, parse_full_session,
};
use crate::storage::PostgresResourceIdentityStore;

use super::execution_service::{
    bound_writer_run_id, plain_writer_run_id, stage2_internal_node_outcome,
};
use super::internal_operation::validate_internal_fields;
use super::{
    Stage2CleanupCounts, Stage2DomainError, Stage2DomainErrorKind, Stage2ExecutionStore,
    Stage2InternalNodeResult, Stage2ReviewCommitPort, Stage2RunWriteStore,
    materialize_stage2_pipeline_for_stage1, reconcile_stage2_run, validate_stage2_session_snapshot,
};

const LOAD_SESSION_FOR_UPDATE_SQL: &str = "SELECT resource_id, item_id, source_record_id,
            source_publication_revision, source_data_revision,
            source_index_revision, source_stage_id,
            source_schema_manifest_sha256, classification_catalog_version,
            classification_id, pipeline_id, pipeline_version,
            output_schema_manifest_sha256, generation, revision, state, nodes,
            stage1_fact_context
     FROM yichen_resource.resource_stage2_sessions
     WHERE session_id = $1 AND owner_id = $2 FOR UPDATE";

const UPSERT_INTERNAL_FIELD_SQL: &str =
    "INSERT INTO yichen_resource.resource_stage2_pending_fields(
        session_id, field_id, field_contract, candidate_status,
        candidate_values, candidate_source_refs, candidate_writer_run_id,
        revision, updated_at_unix_ms
     ) VALUES ($1, $2, $3, $4, $5, $6, $7, 1, $8)
     ON CONFLICT (session_id, field_id) DO UPDATE SET
        field_contract = EXCLUDED.field_contract,
        candidate_status = EXCLUDED.candidate_status,
        candidate_values = EXCLUDED.candidate_values,
        candidate_source_refs = EXCLUDED.candidate_source_refs,
        candidate_writer_run_id = EXCLUDED.candidate_writer_run_id,
        revision = yichen_resource.resource_stage2_pending_fields.revision + 1,
        updated_at_unix_ms = EXCLUDED.updated_at_unix_ms
     WHERE yichen_resource.resource_stage2_pending_fields.candidate_writer_run_id IS NULL
        OR yichen_resource.resource_stage2_pending_fields.candidate_writer_run_id = EXCLUDED.candidate_writer_run_id";

const INSERT_INTERNAL_AUDIT_SQL: &str =
    "INSERT INTO yichen_resource.resource_stage2_pending_artifacts(
        session_id, writer_run_id, media_type, content, created_at_unix_ms
     ) VALUES ($1, $2, 'application/vnd.yichen.stage2-internal-node-result+json', $3, $4)";

const COMMIT_INTERNAL_SESSION_SQL: &str = "UPDATE yichen_resource.resource_stage2_sessions
     SET state = $5, nodes = $6, revision = $7, updated_at_unix_ms = $8
     WHERE session_id = $1 AND owner_id = $2 AND revision = $3 AND state = $4";

const COMMIT_CLAIMED_INTERNAL_SESSION_SQL: &str = "UPDATE yichen_resource.resource_stage2_sessions
     SET state = $5, nodes = $6, revision = $7, updated_at_unix_ms = $8
     WHERE session_id = $1 AND owner_id = $2 AND revision = $3 AND state = $4
       AND execution_worker_id = $9 AND execution_token = $10
       AND execution_epoch = $11
       AND execution_lease_expires_at_unix_ms >=
           (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint";

/// Owner-scoped PostgreSQL adapter for the Stage 2 execution coordinator.
/// Desktop/Workbench ports remain outside this type; this adapter only owns the
/// Stage 2 process rows already defined by the resource-index module.
#[derive(Clone)]
pub struct PostgresStage2ExecutionStore {
    storage: PostgresResourceIdentityStore,
    owner_id: String,
    execution_authority: Option<Stage2ExecutionAuthority>,
}

impl PostgresStage2ExecutionStore {
    pub fn new(
        storage: PostgresResourceIdentityStore,
        owner_id: impl Into<String>,
    ) -> Result<Self, Stage2DomainError> {
        let owner_id = owner_id.into();
        if owner_id.is_empty()
            || owner_id.len() > 128
            || !owner_id.is_ascii()
            || owner_id.chars().any(char::is_whitespace)
        {
            return Err(Stage2DomainError::new(
                Stage2DomainErrorKind::Validation,
                "Stage 2 execution owner ID must be bounded ASCII without whitespace",
            ));
        }
        Ok(Self {
            storage,
            owner_id,
            execution_authority: None,
        })
    }

    pub fn new_claimed(
        storage: PostgresResourceIdentityStore,
        authority: Stage2ExecutionAuthority,
    ) -> Result<Self, Stage2DomainError> {
        let mut store = Self::new(storage, authority.owner_id.clone())?;
        if authority.session_id == 0
            || authority.execution_epoch == 0
            || authority.worker_id.is_empty()
            || authority.execution_token.is_empty()
        {
            return Err(Stage2DomainError::new(
                Stage2DomainErrorKind::Validation,
                "Stage 2 execution authority is invalid",
            ));
        }
        store.execution_authority = Some(authority);
        Ok(store)
    }

    #[must_use]
    pub fn owner_id(&self) -> &str {
        &self.owner_id
    }

    #[must_use]
    pub fn storage(&self) -> &PostgresResourceIdentityStore {
        &self.storage
    }

    fn ensure_owned_session(
        &self,
        session: &ResourceStage2Session,
    ) -> Result<u64, Stage2DomainError> {
        session
            .validate()
            .map_err(|_| domain(Stage2DomainErrorKind::Validation, "invalid Stage 2 session"))?;
        if session.owner_id != self.owner_id {
            return Err(domain(
                Stage2DomainErrorKind::Forbidden,
                "Stage 2 session belongs to another owner",
            ));
        }
        let session_id = parse_session_id(&session.session_id)?;
        if self
            .execution_authority
            .as_ref()
            .is_some_and(|authority| authority.session_id != session_id)
        {
            return Err(domain(
                Stage2DomainErrorKind::Conflict,
                "Stage 2 execution authority belongs to another session",
            ));
        }
        Ok(session_id)
    }

    fn load_owned_session(
        &self,
        session_id: &str,
    ) -> Result<ResourceStage2Session, Stage2DomainError> {
        let session_id = parse_session_id(session_id)?;
        self.storage
            .load_stage2_session(&self.owner_id, session_id)
            .map_err(map_storage_error)?
            .ok_or_else(|| {
                domain(
                    Stage2DomainErrorKind::NotFound,
                    "Stage 2 session is missing",
                )
            })
    }
}

impl Stage2ReviewCommitPort for PostgresStage2ExecutionStore {
    fn commit_ready_for_review(
        &mut self,
        expected_session_revision: u64,
        next_session: &ResourceStage2Session,
        observed_current_source: &ResourceStage2Stage1SourceRef,
    ) -> Result<(), Stage2DomainError> {
        self.ensure_owned_session(next_session)?;
        let now_unix_ms = current_unix_ms()?;
        match self.execution_authority.as_ref() {
            Some(authority) => self.storage.mark_stage2_ready_for_review_claimed(
                authority,
                expected_session_revision,
                next_session,
                observed_current_source,
                now_unix_ms,
            ),
            None => self.storage.mark_stage2_ready_for_review(
                &self.owner_id,
                expected_session_revision,
                next_session,
                observed_current_source,
                now_unix_ms,
            ),
        }
        .map_err(map_review_error)?;
        Ok(())
    }
}

impl Stage2RunWriteStore for PostgresStage2ExecutionStore {
    fn clear_exact_run_writes(
        &mut self,
        session_id: &str,
        writer_run_id: &str,
    ) -> Result<Stage2CleanupCounts, Stage2DomainError> {
        let session = self.load_owned_session(session_id)?;
        let parsed_session_id = self.ensure_owned_session(&session)?;
        match self.execution_authority.as_ref() {
            Some(authority) => self.storage.clear_stage2_run_writes_claimed(
                authority,
                writer_run_id,
                current_unix_ms()?,
            ),
            None => self
                .storage
                .clear_stage2_run_writes(parsed_session_id, writer_run_id),
        }
        .map_err(map_storage_error)
    }
}

impl Stage2ExecutionStore for PostgresStage2ExecutionStore {
    fn load_session(
        &mut self,
        session_id: &str,
    ) -> Result<ResourceStage2Session, Stage2DomainError> {
        self.load_owned_session(session_id)
    }

    fn load_frozen_pipeline(
        &mut self,
        session: &ResourceStage2Session,
    ) -> Result<ResourceStage2PipelineVersion, Stage2DomainError> {
        self.ensure_owned_session(session)?;
        let aggregate = self
            .storage
            .load_stage2_aggregate(&self.owner_id, Stage2AggregateKind::PipelineCatalog)
            .map_err(map_storage_error)?
            .ok_or_else(|| {
                domain(
                    Stage2DomainErrorKind::NotFound,
                    "Stage 2 pipeline catalog is missing",
                )
            })?;
        let Stage2AggregatePayload::PipelineCatalog(catalog) = aggregate.payload else {
            return Err(domain(
                Stage2DomainErrorKind::StorageIntegrity,
                "Stage 2 pipeline catalog row has the wrong payload kind",
            ));
        };
        select_frozen_pipeline(&catalog, session)
    }

    fn load_additional_prompt(&mut self) -> Result<String, Stage2DomainError> {
        let aggregate = self
            .storage
            .load_stage2_aggregate(&self.owner_id, Stage2AggregateKind::PipelineCatalog)
            .map_err(map_storage_error)?
            .ok_or_else(|| {
                domain(
                    Stage2DomainErrorKind::NotFound,
                    "Stage 2 pipeline catalog is missing",
                )
            })?;
        let Stage2AggregatePayload::PipelineCatalog(catalog) = aggregate.payload else {
            return Err(domain(
                Stage2DomainErrorKind::StorageIntegrity,
                "Stage 2 pipeline catalog row has the wrong payload kind",
            ));
        };
        Ok(catalog.additional_prompt)
    }

    fn allocate_writer_run_id(
        &mut self,
        session: &ResourceStage2Session,
        node_id: &str,
    ) -> Result<String, Stage2DomainError> {
        self.ensure_owned_session(session)?;
        plain_writer_run_id(session, node_id)
    }

    fn compare_and_swap_session(
        &mut self,
        expected_session_revision: u64,
        next_session: &ResourceStage2Session,
    ) -> Result<(), Stage2DomainError> {
        let session_id = self.ensure_owned_session(next_session)?;
        let expected_next_revision = expected_session_revision.checked_add(1).ok_or_else(|| {
            domain(
                Stage2DomainErrorKind::Conflict,
                "Stage 2 session revision overflow",
            )
        })?;
        if next_session.revision != expected_next_revision {
            return Err(domain(
                Stage2DomainErrorKind::Conflict,
                "Stage 2 session CAS requires exactly one revision step",
            ));
        }
        let current = self.load_owned_session(&next_session.session_id)?;
        if current.revision != expected_session_revision
            || !same_frozen_session_identity(&current, next_session)
        {
            return Err(domain(
                Stage2DomainErrorKind::Conflict,
                "Stage 2 session CAS lost its frozen identity or revision",
            ));
        }
        let pipeline = self.load_frozen_pipeline(&current)?;
        validate_stage2_session_snapshot(&current, &pipeline)?;
        validate_stage2_session_snapshot(next_session, &pipeline)?;
        let now_unix_ms = current_unix_ms()?;
        let record = match self.execution_authority.as_ref() {
            Some(authority) => self.storage.compare_and_swap_claimed_stage2_session(
                authority,
                expected_session_revision,
                current.state,
                next_session.state,
                &next_session.nodes,
                now_unix_ms,
            ),
            None => self.storage.compare_and_swap_stage2_session(
                &self.owner_id,
                session_id,
                expected_session_revision,
                current.state,
                next_session.state,
                &next_session.nodes,
                now_unix_ms,
            ),
        }
        .map_err(map_storage_error)?;
        if record.revision != next_session.revision || record.state != next_session.state {
            return Err(domain(
                Stage2DomainErrorKind::StorageIntegrity,
                "Stage 2 session CAS returned an unexpected snapshot",
            ));
        }
        Ok(())
    }

    fn commit_internal_node(
        &mut self,
        expected_session_revision: u64,
        next_session: &ResourceStage2Session,
        node_id: &str,
        writer_run_id: &str,
        result: &Stage2InternalNodeResult,
    ) -> Result<(), Stage2DomainError> {
        let session_id = self.ensure_owned_session(next_session)?;
        if writer_run_id.is_empty()
            || writer_run_id.len() > super::RESOURCE_STAGE2_MAX_WRITER_RUN_ID_BYTES
            || !writer_run_id.is_ascii()
            || writer_run_id.chars().any(char::is_whitespace)
        {
            return Err(domain(
                Stage2DomainErrorKind::Validation,
                "invalid Stage 2 internal writer run ID",
            ));
        }
        let now_unix_ms = current_unix_ms()?;
        let mut client = self.storage.client().map_err(|_| {
            domain(
                Stage2DomainErrorKind::Storage,
                "Stage 2 PostgreSQL client is unavailable",
            )
        })?;
        let mut transaction = client.transaction().map_err(|_| {
            domain(
                Stage2DomainErrorKind::Storage,
                "cannot begin Stage 2 internal-node transaction",
            )
        })?;
        let row = transaction
            .query_opt(
                LOAD_SESSION_FOR_UPDATE_SQL,
                &[&to_i64(session_id)?, &self.owner_id],
            )
            .map_err(|_| storage_failure("cannot lock Stage 2 session"))?
            .ok_or_else(|| {
                domain(
                    Stage2DomainErrorKind::NotFound,
                    "Stage 2 session is missing",
                )
            })?;
        let stored_session =
            parse_full_session(&self.owner_id, session_id, &row).map_err(map_storage_error)?;
        let pipeline =
            load_frozen_pipeline_in_transaction(&mut transaction, &self.owner_id, &stored_session)?;
        validate_stage2_session_snapshot(&stored_session, &pipeline)?;
        validate_stage2_session_snapshot(next_session, &pipeline)?;
        if stored_session.revision != expected_session_revision
            || !same_frozen_session_identity(&stored_session, next_session)
        {
            return Err(domain(
                Stage2DomainErrorKind::Conflict,
                "Stage 2 internal-node commit lost its session CAS",
            ));
        }
        let pipeline_node = pipeline
            .nodes
            .iter()
            .find(|node| node.node_id == node_id)
            .ok_or_else(|| domain(Stage2DomainErrorKind::NotFound, "Stage 2 node is missing"))?;
        if !matches!(
            &pipeline_node.config,
            ResourceStage2PipelineNodeConfig::FixedInput
                | ResourceStage2PipelineNodeConfig::InternalScript { .. }
                | ResourceStage2PipelineNodeConfig::PolicyGate { .. }
        ) {
            return Err(domain(
                Stage2DomainErrorKind::Forbidden,
                "only a frozen internal node can use the internal commit lane",
            ));
        }
        let contracts = pipeline
            .output_manifest
            .field_definitions
            .iter()
            .map(|contract| (contract.field_id.clone(), contract.clone()))
            .collect::<BTreeMap<_, _>>();
        validate_internal_fields(pipeline_node, &contracts, &result.fields)?;
        validate_internal_audit(pipeline_node, result)?;

        let expected_writer = bound_writer_run_id(&stored_session, node_id)?;
        if expected_writer != writer_run_id {
            return Err(domain(
                Stage2DomainErrorKind::Conflict,
                "Stage 2 internal writer does not match session, generation, node and attempt",
            ));
        }
        let mut derived_session = stored_session.clone();
        reconcile_stage2_run(
            &mut derived_session,
            node_id,
            writer_run_id,
            stage2_internal_node_outcome(pipeline_node, result),
        )?;
        if derived_session != *next_session {
            return Err(domain(
                Stage2DomainErrorKind::Conflict,
                "Stage 2 internal-node session snapshot is not the derived transition",
            ));
        }

        for field in &result.fields {
            let contract = contracts.get(&field.field_id).ok_or_else(|| {
                domain(
                    Stage2DomainErrorKind::Forbidden,
                    "Stage 2 internal field is outside the frozen manifest",
                )
            })?;
            write_internal_field(
                &mut transaction,
                session_id,
                writer_run_id,
                contract,
                field,
                now_unix_ms,
            )?;
        }
        if result.policy_gate_approved.is_some() || !result.note.is_empty() {
            let audit = json!({
                "node_id": node_id,
                "policy_gate_approved": result.policy_gate_approved,
                "note": &result.note,
            });
            transaction
                .execute(
                    INSERT_INTERNAL_AUDIT_SQL,
                    &[
                        &to_i64(session_id)?,
                        &writer_run_id,
                        &audit,
                        &to_i64(now_unix_ms)?,
                    ],
                )
                .map_err(|_| storage_failure("cannot persist Stage 2 internal audit"))?;
        }
        let nodes = serde_json::to_value(&next_session.nodes).map_err(|_| {
            domain(
                Stage2DomainErrorKind::Validation,
                "cannot encode Stage 2 internal-node snapshot",
            )
        })?;
        let changed = match self.execution_authority.as_ref() {
            Some(authority) => transaction.execute(
                COMMIT_CLAIMED_INTERNAL_SESSION_SQL,
                &[
                    &to_i64(session_id)?,
                    &self.owner_id,
                    &to_i64(expected_session_revision)?,
                    &session_state(stored_session.state),
                    &session_state(next_session.state),
                    &nodes,
                    &to_i64(next_session.revision)?,
                    &to_i64(now_unix_ms)?,
                    &authority.worker_id,
                    &authority.execution_token,
                    &to_i64(authority.execution_epoch)?,
                ],
            ),
            None => transaction.execute(
                COMMIT_INTERNAL_SESSION_SQL,
                &[
                    &to_i64(session_id)?,
                    &self.owner_id,
                    &to_i64(expected_session_revision)?,
                    &session_state(stored_session.state),
                    &session_state(next_session.state),
                    &nodes,
                    &to_i64(next_session.revision)?,
                    &to_i64(now_unix_ms)?,
                ],
            ),
        }
        .map_err(|_| storage_failure("cannot persist Stage 2 internal-node snapshot"))?;
        if changed != 1 {
            return Err(domain(
                Stage2DomainErrorKind::Conflict,
                "Stage 2 internal-node session CAS was lost",
            ));
        }
        transaction
            .commit()
            .map_err(|_| storage_failure("cannot commit Stage 2 internal-node transaction"))?;
        Ok(())
    }
}

fn select_frozen_pipeline(
    catalog: &ResourceStage2PipelineCatalogAggregate,
    session: &ResourceStage2Session,
) -> Result<ResourceStage2PipelineVersion, Stage2DomainError> {
    catalog.validate().map_err(|_| {
        domain(
            Stage2DomainErrorKind::StorageIntegrity,
            "Stage 2 pipeline catalog failed validation",
        )
    })?;
    let pipeline = catalog
        .pipelines
        .iter()
        .find(|entry| entry.pipeline_id == session.pipeline_id)
        .and_then(|entry| {
            entry
                .versions
                .iter()
                .find(|version| version.version == session.pipeline_version)
        })
        .cloned()
        .ok_or_else(|| {
            domain(
                Stage2DomainErrorKind::NotFound,
                "frozen Stage 2 pipeline version is missing",
            )
        })?;
    pipeline.validate().map_err(|_| {
        domain(
            Stage2DomainErrorKind::StorageIntegrity,
            "frozen Stage 2 pipeline failed validation",
        )
    })?;
    if pipeline.output_schema_manifest_sha256 == session.output_schema_manifest_sha256 {
        return Ok(pipeline);
    }
    let effective = materialize_stage2_pipeline_for_stage1(
        &pipeline,
        &yichen_contracts::ResourceIndexClassificationDefinition {
            classification_id: session
                .stage1_fact_context
                .resolved_classification
                .classification_id
                .clone(),
            display_name: session
                .stage1_fact_context
                .resolved_classification
                .display_name
                .clone(),
            explanation: session
                .stage1_fact_context
                .resolved_classification
                .explanation
                .clone(),
        },
    )?;
    if effective.output_schema_manifest_sha256 != session.output_schema_manifest_sha256 {
        return Err(domain(
            Stage2DomainErrorKind::StorageIntegrity,
            "frozen Stage 2 pipeline manifest no longer matches the session",
        ));
    }
    Ok(effective)
}

fn load_frozen_pipeline_in_transaction(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
    session: &ResourceStage2Session,
) -> Result<ResourceStage2PipelineVersion, Stage2DomainError> {
    let row = transaction
        .query_opt(
            "SELECT payload
             FROM yichen_resource.resource_stage2_aggregates
             WHERE owner_id = $1 AND aggregate_kind = 'pipeline_catalog'
             FOR SHARE",
            &[&owner_id],
        )
        .map_err(|_| storage_failure("cannot load frozen Stage 2 pipeline"))?
        .ok_or_else(|| {
            domain(
                Stage2DomainErrorKind::NotFound,
                "Stage 2 pipeline catalog is missing",
            )
        })?;
    let catalog: ResourceStage2PipelineCatalogAggregate = serde_json::from_value(row.get(0))
        .map_err(|_| {
            domain(
                Stage2DomainErrorKind::StorageIntegrity,
                "Stage 2 pipeline catalog payload is invalid",
            )
        })?;
    select_frozen_pipeline(&catalog, session)
}

fn validate_internal_audit(
    node: &yichen_contracts::ResourceStage2PipelineNode,
    result: &Stage2InternalNodeResult,
) -> Result<(), Stage2DomainError> {
    if matches!(
        &node.config,
        ResourceStage2PipelineNodeConfig::PolicyGate { .. }
    ) {
        if result.policy_gate_approved.is_none() || result.note.trim().is_empty() {
            return Err(domain(
                Stage2DomainErrorKind::Validation,
                "policy-gate result requires a decision and audit note",
            ));
        }
    } else if result.policy_gate_approved.is_some() {
        return Err(domain(
            Stage2DomainErrorKind::Validation,
            "only a policy gate can persist a policy decision",
        ));
    }
    if result.note.len() > 16_384 || result.note.chars().any(char::is_control) {
        return Err(domain(
            Stage2DomainErrorKind::Validation,
            "Stage 2 internal audit note is invalid",
        ));
    }
    Ok(())
}

fn write_internal_field(
    transaction: &mut Transaction<'_>,
    session_id: u64,
    writer_run_id: &str,
    contract: &ResourceIndexPipelineFieldContract,
    field: &yichen_contracts::ResourceStage2FieldWrite,
    now_unix_ms: u64,
) -> Result<(), Stage2DomainError> {
    let contract = serde_json::to_value(contract).map_err(|_| {
        domain(
            Stage2DomainErrorKind::Validation,
            "cannot encode frozen Stage 2 field contract",
        )
    })?;
    let values = Value::Array(field.values.clone());
    let source_refs = serde_json::to_value(&field.source_refs).map_err(|_| {
        domain(
            Stage2DomainErrorKind::Validation,
            "cannot encode Stage 2 source references",
        )
    })?;
    let changed = transaction
        .execute(
            UPSERT_INTERNAL_FIELD_SQL,
            &[
                &to_i64(session_id)?,
                &field.field_id,
                &contract,
                &candidate_status(field.status),
                &values,
                &source_refs,
                &writer_run_id,
                &to_i64(now_unix_ms)?,
            ],
        )
        .map_err(|_| storage_failure("cannot persist Stage 2 internal field"))?;
    if changed != 1 {
        return Err(domain(
            Stage2DomainErrorKind::Conflict,
            "Stage 2 internal field belongs to another writer",
        ));
    }
    Ok(())
}

fn same_frozen_session_identity(
    current: &ResourceStage2Session,
    next: &ResourceStage2Session,
) -> bool {
    current.session_id == next.session_id
        && current.owner_id == next.owner_id
        && current.resource_id == next.resource_id
        && current.item_id == next.item_id
        && current.source == next.source
        && current.source_schema_manifest_sha256 == next.source_schema_manifest_sha256
        && current.stage1_fact_context == next.stage1_fact_context
        && current.classification_catalog_version == next.classification_catalog_version
        && current.classification_id == next.classification_id
        && current.pipeline_id == next.pipeline_id
        && current.pipeline_version == next.pipeline_version
        && current.output_schema_manifest_sha256 == next.output_schema_manifest_sha256
        && current.generation == next.generation
}

fn parse_session_id(value: &str) -> Result<u64, Stage2DomainError> {
    value
        .parse::<u64>()
        .ok()
        .filter(|parsed| *parsed > 0 && parsed.to_string() == value)
        .ok_or_else(|| {
            domain(
                Stage2DomainErrorKind::Validation,
                "persistent Stage 2 session ID must be a canonical positive decimal",
            )
        })
}

fn current_unix_ms() -> Result<u64, Stage2DomainError> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| storage_failure("system clock is before Unix epoch"))?
        .as_millis();
    u64::try_from(millis)
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| storage_failure("system clock does not fit Stage 2 timestamp"))
}

fn to_i64(value: u64) -> Result<i64, Stage2DomainError> {
    i64::try_from(value).map_err(|_| {
        domain(
            Stage2DomainErrorKind::Validation,
            "Stage 2 numeric value exceeds PostgreSQL bigint",
        )
    })
}

const fn candidate_status(status: ResourceStage2CandidateStatus) -> &'static str {
    match status {
        ResourceStage2CandidateStatus::Missing => "missing",
        ResourceStage2CandidateStatus::Present => "present",
        ResourceStage2CandidateStatus::Unknown => "unknown",
        ResourceStage2CandidateStatus::NotApplicable => "not_applicable",
    }
}

const fn session_state(state: ResourceStage2SessionState) -> &'static str {
    match state {
        ResourceStage2SessionState::Prepared => "prepared",
        ResourceStage2SessionState::Running => "running",
        ResourceStage2SessionState::Paused => "paused",
        ResourceStage2SessionState::Cancelling => "cancelling",
        ResourceStage2SessionState::ReadyForReview => "ready_for_review",
        ResourceStage2SessionState::Failed => "failed",
        ResourceStage2SessionState::Cancelled => "cancelled",
        ResourceStage2SessionState::Frozen => "frozen",
    }
}

fn map_storage_error(error: Stage2StorageError) -> Stage2DomainError {
    let kind = match error.kind() {
        Stage2StorageErrorKind::InvalidInput => Stage2DomainErrorKind::Validation,
        Stage2StorageErrorKind::NotFound => Stage2DomainErrorKind::NotFound,
        Stage2StorageErrorKind::ReviewPending | Stage2StorageErrorKind::RevisionConflict => {
            Stage2DomainErrorKind::Conflict
        }
        Stage2StorageErrorKind::SourceNotVerified => Stage2DomainErrorKind::Forbidden,
        Stage2StorageErrorKind::StorageUnavailable => Stage2DomainErrorKind::Storage,
        Stage2StorageErrorKind::StorageIntegrity => Stage2DomainErrorKind::StorageIntegrity,
    };
    domain(kind, error.to_string())
}

fn map_review_error(error: Stage2ReviewError) -> Stage2DomainError {
    let kind = match error.kind() {
        Stage2ReviewErrorKind::InvalidInput => Stage2DomainErrorKind::Validation,
        Stage2ReviewErrorKind::NotFound => Stage2DomainErrorKind::NotFound,
        Stage2ReviewErrorKind::RevisionConflict => Stage2DomainErrorKind::Conflict,
        Stage2ReviewErrorKind::StateConflict => Stage2DomainErrorKind::StorageIntegrity,
        Stage2ReviewErrorKind::StorageUnavailable => Stage2DomainErrorKind::Storage,
        Stage2ReviewErrorKind::StorageIntegrity => Stage2DomainErrorKind::StorageIntegrity,
    };
    domain(kind, error.to_string())
}

fn storage_failure(message: impl Into<String>) -> Stage2DomainError {
    domain(Stage2DomainErrorKind::Storage, message)
}

fn domain(kind: Stage2DomainErrorKind, message: impl Into<String>) -> Stage2DomainError {
    Stage2DomainError::new(kind, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage2::{
        RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID, prepare_stage2_session,
        resolve_stage2_pipeline, seed_stage2_catalogs,
    };
    use yichen_contracts::ResourceStage2Stage1SourceRef;

    fn fixture() -> (
        ResourceStage2Session,
        ResourceStage2PipelineCatalogAggregate,
    ) {
        let (classifications, pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        let resolved = resolve_stage2_pipeline(
            &classifications,
            &pipelines,
            RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        )
        .expect("resolve pipeline");
        let session = prepare_stage2_session(
            "17",
            "owner-1",
            21,
            "22",
            ResourceStage2Stage1SourceRef {
                record_id: "record-1".to_owned(),
                publication_revision: 1,
                data_revision: 1,
                index_revision: 1,
                stage_id: "resource.index.stage1".to_owned(),
                schema_manifest_sha256: "a".repeat(64),
            },
            crate::stage2::test_stage2_fact_context(&resolved),
            &resolved,
        )
        .expect("prepare session");
        (session, pipelines)
    }

    #[test]
    fn postgres_adapter_implements_both_execution_ports() {
        fn assert_ports<T: Stage2ExecutionStore + Stage2ReviewCommitPort>() {}
        assert_ports::<PostgresStage2ExecutionStore>();
    }

    #[test]
    fn writer_id_is_plain_frozen_identity_without_hash_or_identity_table() {
        let (mut session, _) = fixture();
        let node_id = session.nodes[0].node_id.clone();
        let first = plain_writer_run_id(&session, &node_id).expect("writer ID");
        assert_eq!(first, "stage2-s17-g1-n1-a1");
        session.nodes[0].attempt_count = 3;
        let retry = plain_writer_run_id(&session, &node_id).expect("retry writer ID");
        assert_eq!(retry, "stage2-s17-g1-n1-a4");
        assert!(retry.len() <= super::super::RESOURCE_STAGE2_MAX_WRITER_RUN_ID_BYTES);
    }

    #[test]
    fn frozen_pipeline_lookup_selects_exact_published_version_and_manifest() {
        let (session, catalog) = fixture();
        let pipeline = select_frozen_pipeline(&catalog, &session).expect("frozen pipeline");
        assert_eq!(pipeline.version, session.pipeline_version);
        assert_eq!(
            pipeline.output_schema_manifest_sha256,
            session.output_schema_manifest_sha256
        );
        let mut wrong = session;
        wrong.pipeline_version = u64::MAX;
        assert_eq!(
            select_frozen_pipeline(&catalog, &wrong)
                .expect_err("unpublished version must fail")
                .kind(),
            Stage2DomainErrorKind::NotFound
        );
    }

    #[test]
    fn persistent_manifest_drift_is_storage_integrity_not_a_retryable_conflict() {
        let (mut session, catalog) = fixture();
        session.output_schema_manifest_sha256 = "b".repeat(64);
        assert_eq!(
            select_frozen_pipeline(&catalog, &session)
                .expect_err("persisted manifest drift must be quarantined")
                .kind(),
            Stage2DomainErrorKind::StorageIntegrity
        );
    }

    #[test]
    fn frozen_pipeline_rematerializes_the_session_stage1_definition() {
        let (mut session, catalog) = fixture();
        session
            .stage1_fact_context
            .resolved_classification
            .display_name = "发布时的新名称".to_owned();
        session
            .stage1_fact_context
            .resolved_classification
            .explanation = "发布时冻结的新说明。".to_owned();
        session.stage1_fact_context.context_sha256 = "0".repeat(64);
        session.stage1_fact_context.context_sha256 =
            yichen_contracts::resource_stage2_stage1_fact_context_sha256(
                &session.stage1_fact_context,
            )
            .expect("fact context digest");
        let stored = &catalog.pipelines[0].versions[0];
        let effective = materialize_stage2_pipeline_for_stage1(
            stored,
            &yichen_contracts::ResourceIndexClassificationDefinition {
                classification_id: session.classification_id.clone(),
                display_name: "发布时的新名称".to_owned(),
                explanation: "发布时冻结的新说明。".to_owned(),
            },
        )
        .expect("effective manifest");
        session.output_schema_manifest_sha256 = effective.output_schema_manifest_sha256.clone();

        let loaded = select_frozen_pipeline(&catalog, &session).expect("rematerialized pipeline");
        assert_eq!(loaded, effective);
        assert_ne!(
            loaded.output_schema_manifest_sha256,
            stored.output_schema_manifest_sha256
        );
    }

    #[test]
    fn internal_commit_sql_keeps_fields_audit_and_session_under_one_transaction_port() {
        assert!(LOAD_SESSION_FOR_UPDATE_SQL.contains("FOR UPDATE"));
        assert!(UPSERT_INTERNAL_FIELD_SQL.contains("resource_stage2_pending_fields"));
        assert!(UPSERT_INTERNAL_FIELD_SQL.contains("candidate_writer_run_id IS NULL"));
        assert!(INSERT_INTERNAL_AUDIT_SQL.contains("resource_stage2_pending_artifacts"));
        assert!(COMMIT_INTERNAL_SESSION_SQL.contains("revision = $3"));
        assert!(COMMIT_INTERNAL_SESSION_SQL.contains("state = $4"));
        assert!(!COMMIT_INTERNAL_SESSION_SQL.contains("ready_for_review"));
        for required in [
            "revision = $3",
            "execution_worker_id = $9",
            "execution_token = $10",
            "execution_epoch = $11",
            "clock_timestamp()",
        ] {
            assert!(COMMIT_CLAIMED_INTERNAL_SESSION_SQL.contains(required));
        }
    }

    #[test]
    fn frozen_identity_rejects_generation_or_source_drift() {
        let (session, _) = fixture();
        let mut changed = session.clone();
        changed.generation += 1;
        assert!(!same_frozen_session_identity(&session, &changed));
        changed = session.clone();
        changed.source.index_revision += 1;
        assert!(!same_frozen_session_identity(&session, &changed));
    }
}
