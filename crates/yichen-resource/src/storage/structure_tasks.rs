//! Resource-owned delivery state for the structure Task port. No model result
//! text is resource data, and no private host capability is persisted here.

use super::*;

pub const RESOURCE_STRUCTURE_TASK_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS yichen_resource.resource_structure_tasks (
    owner_id text NOT NULL,
    workspace_id text NOT NULL,
    external_task_ref text PRIMARY KEY,
    binding_id text NOT NULL UNIQUE,
    session_id text NOT NULL,
    submission jsonb NOT NULL CHECK (jsonb_typeof(submission) = 'object'),
    submit_started boolean NOT NULL DEFAULT false,
    execution_ref text UNIQUE,
    terminal_report jsonb,
    processing_disposition text CHECK (processing_disposition IN ('accepted', 'dropped')),
    acknowledged boolean NOT NULL DEFAULT false,
    created_at_unix_ms bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL
);
CREATE INDEX IF NOT EXISTS resource_structure_tasks_delivery
ON yichen_resource.resource_structure_tasks(owner_id, acknowledged, updated_at_unix_ms);
CREATE UNIQUE INDEX IF NOT EXISTS resource_structure_tasks_one_per_session
ON yichen_resource.resource_structure_tasks(owner_id, session_id);
"#;

#[derive(Clone, Debug)]
pub struct ResourceStructureTaskRecord {
    pub owner_id: String,
    pub workspace_id: String,
    pub external_task_ref: String,
    pub binding_id: String,
    pub session_id: String,
    pub submission: Value,
    pub submit_started: bool,
    pub execution_ref: Option<String>,
    pub terminal_report: Option<Value>,
    pub processing_disposition: Option<String>,
    pub acknowledged: bool,
}

/// Read-only evidence for the caller of a single-package structure batch.
/// Prompts, materials and the report body are not part of this projection.
#[derive(Clone, Debug)]
pub struct ResourceStructureRunReceipt {
    pub status: ResourceManagerIndexRunStatus,
    pub diagnostic_code: Option<String>,
    pub execution_ref: Option<String>,
    pub published: bool,
    pub acknowledged: bool,
}

/// Furthest boundary proved by the resource owner's persisted structure ledger.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceStructureTaskPhase {
    BeforePreparation,
    Prepared,
    SubmittedBeforeDispatch,
    DispatchStartedAcceptanceUnknown,
    AcceptedAwaitingTerminalReport,
    TerminalReportRecorded,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ResourceStructureTaskDiagnostic {
    pub phase: ResourceStructureTaskPhase,
    /// Local confirmation of ACK; false does not exclude a lost ACK response.
    pub ack_recorded: Option<bool>,
    pub publication_recorded: Option<bool>,
}

impl ResourceStructureTaskDiagnostic {
    const UNKNOWN: Self = Self {
        phase: ResourceStructureTaskPhase::Unknown,
        ack_recorded: None,
        publication_recorded: None,
    };
}

pub(super) fn stage1_parent_runtime_diagnostic_sql() -> String {
    // Keep the original selected-parent lookup. At most two structure matches
    // are needed to reject ambiguity, not pick a sibling or a newer generation.
    format!(
        r#"
SELECT b.runtime_session_id, r.entry_id, r.status AS parent_run_status,
       r.attempt_count, r.worker_id, r.lease_expires_at_unix_ms,
       r.updated_at_unix_ms AS parent_run_updated_at_unix_ms,
       r.claim_source_snapshot::text AS parent_claim_source_snapshot,
       COALESCE(({WORKBENCH_STRUCTURE_BATCH_SQL_PREDICATE}), false) AS workbench_structure,
       d.*,
       CASE WHEN d.structure_session_id IS NOT NULL AND r.claim_source_snapshot IS NULL
            THEN b.payload::text END AS structure_history_batch,
       CASE WHEN d.structure_session_id IS NOT NULL AND r.claim_source_snapshot IS NULL
            THEN r.payload::text END AS structure_history_run
FROM yichen_resource.index_batches b
JOIN yichen_resource.index_runs r ON r.batch_id = b.batch_id
LEFT JOIN LATERAL (
    SELECT h.resource_id AS structure_head_resource_id,
           s.session_id AS structure_session_id, s.status AS structure_session_status,
           s.engine_id = $5 AS structure_session_engine_matches,
           s.generation AS structure_generation, s.created_at_unix_ms AS structure_created_at,
           s.root_binding_sha256 AS structure_root_binding,
           s.source_fence_sha256 AS structure_source_fence,
           EXISTS (SELECT 1 FROM yichen_resource.resource_stage1_run_bindings existing
                   WHERE existing.session_id = s.session_id) AS structure_has_binding,
           t.session_id IS NOT NULL AS structure_has_task,
           bound.state AS structure_binding_state,
           CASE WHEN bound.binding_id IS NOT NULL THEN t.submit_started END AS structure_submit_started,
           bound.binding_id IS NOT NULL AND t.execution_ref IS NOT NULL AS structure_execution_bound,
           bound.binding_id IS NOT NULL AND t.terminal_report IS NOT NULL AS structure_report_recorded,
           bound.binding_id IS NOT NULL AND t.processing_disposition IS NOT NULL AS structure_disposition_recorded,
           bound.binding_id IS NOT NULL AND COALESCE(t.acknowledged, false) AS structure_ack_recorded
    FROM yichen_resource.resource_stage1_admission_heads h
    LEFT JOIN yichen_resource.resource_stage1_sessions s
      ON s.owner_id = h.owner_id AND s.batch_id = h.batch_id AND s.resource_id = h.resource_id
         AND ((r.claim_source_snapshot->>'entry_id' = r.entry_id
               AND r.claim_source_snapshot->>'resource_id' = s.resource_id::text
               AND r.claim_source_snapshot->>'claimed_record_revision' = s.generation::text)
              OR (r.claim_source_snapshot IS NULL AND r.status IN (3, 4, 5)))
    LEFT JOIN yichen_resource.resource_structure_tasks t
      ON t.owner_id = s.owner_id AND t.session_id = s.session_id
    LEFT JOIN yichen_resource.resource_stage1_run_bindings bound
      ON bound.binding_id = t.binding_id AND bound.session_id = s.session_id
         AND bound.public_run_id = t.external_task_ref AND bound.stage = 'boundary'
         AND t.workspace_id = $4
    WHERE ({WORKBENCH_STRUCTURE_BATCH_SQL_PREDICATE})
      AND h.owner_id = b.owner_id AND h.entry_id = r.entry_id
      AND h.batch_id = b.batch_id AND h.run_id = r.run_id
    LIMIT 2
) d ON true
WHERE b.owner_id = $1 AND b.batch_id = $2 AND r.run_id = $3
"#
    )
}

pub(super) fn structure_task_diagnostic_from_parent(
    rows: &[postgres::Row],
    owner_id: &str,
    batch_id: &str,
    run_id: &str,
    claim: Option<&ResourceManagerIndexClaimSource>,
    parent_status: ResourceManagerIndexRunStatus,
) -> ResourceStructureTaskDiagnostic {
    use ResourceStructureTaskPhase::*;
    let unknown = ResourceStructureTaskDiagnostic::UNKNOWN;
    let [row] = rows else { return unknown };
    let Some(resource_id) = row.get::<_, Option<i64>>("structure_head_resource_id") else {
        return unknown;
    };
    if claim.is_some_and(|source| db_id(source.resource_id).ok() != Some(resource_id)) {
        return unknown;
    }
    let fresh = matches!(
        parent_status,
        ResourceManagerIndexRunStatus::Queued | ResourceManagerIndexRunStatus::WaitingForChannel
    ) && row.get::<_, i32>("attempt_count") == 0;
    let Some(session_status) = row.get::<_, Option<String>>("structure_session_status") else {
        return if stage1_admission_head_is_occupied(parent_status) && (claim.is_some() || fresh) {
            ResourceStructureTaskDiagnostic { phase: BeforePreparation, ..unknown }
        } else {
            unknown
        };
    };
    if !row.get::<_, bool>("structure_session_engine_matches")
        || claim.is_none()
            && !has_matching_structure_history_root(row, owner_id, batch_id, run_id, parent_status)
    {
        return unknown;
    }

    let publication_recorded = Some(session_status == "published");
    let Some(binding_state) = row.get::<_, Option<String>>("structure_binding_state") else {
        return if !row.get::<_, bool>("structure_has_binding")
            && !row.get::<_, bool>("structure_has_task")
            && stage1_admission_head_is_occupied(parent_status)
            && matches!(session_status.as_str(), "queued" | "running" | "paused")
        {
            ResourceStructureTaskDiagnostic { phase: BeforePreparation, ..unknown }
        } else {
            unknown
        };
    };
    let Some(submit_started) = row.get::<_, Option<bool>>("structure_submit_started") else {
        return unknown;
    };
    let execution_bound = row.get::<_, bool>("structure_execution_bound");
    let report_recorded = row.get::<_, bool>("structure_report_recorded");
    let disposition_recorded = row.get::<_, bool>("structure_disposition_recorded");
    let ack_recorded = row.get::<_, bool>("structure_ack_recorded");
    if execution_bound && !submit_started
        || report_recorded && !execution_bound
        || disposition_recorded && !report_recorded
        || ack_recorded && !disposition_recorded
    {
        return unknown;
    }
    let phase = match (binding_state.as_str(), submit_started, execution_bound, report_recorded) {
        ("prepared", false, false, false) => Prepared,
        ("submitted", false, false, false) => SubmittedBeforeDispatch,
        ("prepared" | "superseded", ..) => return unknown,
        (_, true, false, false) => DispatchStartedAcceptanceUnknown,
        (_, true, true, false) => AcceptedAwaitingTerminalReport,
        (_, true, true, true) => TerminalReportRecorded,
        _ => return unknown,
    };
    ResourceStructureTaskDiagnostic {
        phase,
        ack_recorded: report_recorded.then_some(ack_recorded),
        publication_recorded,
    }
}

fn has_matching_structure_history_root(
    row: &postgres::Row,
    owner: &str,
    batch_id: &str,
    run_id: &str,
    parent_status: ResourceManagerIndexRunStatus,
) -> bool {
    let check = || -> Option<bool> {
        let batch_payload = row.get::<_, Option<String>>("structure_history_batch")?;
        let run_payload = row.get::<_, Option<String>>("structure_history_run")?;
        let batch = parse_index_batch_payload(&batch_payload).ok()?;
        let run = parse_index_run_payload(&run_payload).ok()?;
        if batch.batch_id != batch_id
            || run.batch_id != batch_id
            || run.run_id != run_id
            || run.status != parent_status
            || run.entry_id != row.get::<_, String>("entry_id")
        {
            return Some(false);
        }
        let expected = crate::stage1_direct::build_resource_structure_session(
            crate::stage1_direct::ResourceStructureSessionBuildInput {
                owner,
                batch: &batch,
                run: &run,
                resource_id: u64::try_from(row.get::<_, Option<i64>>("structure_head_resource_id")?).ok()?,
                generation: u64::try_from(row.get::<_, Option<i64>>("structure_generation")?).ok()?,
                session_id: row.get::<_, Option<String>>("structure_session_id")?,
                source_fence_sha256: row.get::<_, Option<String>>("structure_source_fence")?,
                now: u64::try_from(row.get::<_, Option<i64>>("structure_created_at")?).ok()?,
            },
        ).ok()?;
        Some(row.get::<_, Option<String>>("structure_root_binding").as_deref() == Some(expected.root_binding_sha256.as_str()))
    };
    check() == Some(true)
}

fn task_from_row(row: &postgres::Row) -> ResourceStructureTaskRecord {
    ResourceStructureTaskRecord {
        owner_id: row.get("owner_id"),
        workspace_id: row.get("workspace_id"),
        external_task_ref: row.get("external_task_ref"),
        binding_id: row.get("binding_id"),
        session_id: row.get("session_id"),
        submission: row.get("submission"),
        submit_started: row.get("submit_started"),
        execution_ref: row.get("execution_ref"),
        terminal_report: row.get("terminal_report"),
        processing_disposition: row.get("processing_disposition"),
        acknowledged: row.get("acknowledged"),
    }
}

impl PostgresResourceIdentityStore {
    /// Atomically creates the Stage 1 boundary binding and its one durable
    /// Workbench Task submission. Neither row may exist without the other.
    pub fn create_resource_structure_task(
        &self,
        lookup: Stage1DirectSessionIndexRunLookup<'_>,
        binding: &ResourceStage1RunBinding,
        workspace_id: &str,
        submission: &Value,
        now: u64,
    ) -> Result<(), ResourceIdentityError> {
        if workspace_id.is_empty()
            || submission.get("external_task_ref").and_then(Value::as_str)
                != Some(&binding.public_run_id)
            || submission.get("operation").and_then(Value::as_str) != Some("llm.task.submit")
            || binding.stage != ResourceStage1RunBindingStage::Boundary
            || binding.state != ResourceStage1RunBindingState::Prepared
        {
            return Err(identity_error(ResourceIdentityErrorKind::InvalidRecord));
        }
        let mut client = self.client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| identity_error(ResourceIdentityErrorKind::StorageUnavailable))?;
        let runtime = load_stage1_direct_runtime_snapshot_in_transaction(
            &self.catalog_projection_cache,
            &mut tx,
            &lookup,
        )?
        .ok_or_else(|| identity_error(ResourceIdentityErrorKind::RevisionConflict))?;
        if runtime.session.session_id != binding.session_id
            || !runtime.parent_accepts_new_work
            || runtime.resolved_route.is_some()
        {
            return Err(identity_error(ResourceIdentityErrorKind::RevisionConflict));
        }
        if runtime.bindings.iter().any(|existing| {
            existing.stage == ResourceStage1RunBindingStage::Boundary
                || existing.binding_id == binding.binding_id
                || existing.public_run_id == binding.public_run_id
        }) {
            return Err(identity_error(ResourceIdentityErrorKind::BindingConflict));
        }
        insert_stage1_binding_in_transaction(&mut tx, binding)?;
        let now = i64::try_from(now)
            .map_err(|_| identity_error(ResourceIdentityErrorKind::InvalidRecord))?;
        tx.execute("INSERT INTO yichen_resource.resource_structure_tasks
            (owner_id,workspace_id,external_task_ref,binding_id,session_id,submission,created_at_unix_ms,updated_at_unix_ms)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$7)",
            &[&lookup.owner_id,&workspace_id,&binding.public_run_id,&binding.binding_id,&binding.session_id,&submission,&now])
            .map_err(|_| identity_error(ResourceIdentityErrorKind::StorageUnavailable))?;
        tx.commit()
            .map_err(|_| identity_error(ResourceIdentityErrorKind::StorageUnavailable))
    }

    pub fn load_resource_structure_task(
        &self,
        owner_id: &str,
        external_ref: &str,
    ) -> Result<Option<ResourceStructureTaskRecord>, ResourceIdentityError> {
        self.client()?.query_opt("SELECT * FROM yichen_resource.resource_structure_tasks WHERE owner_id=$1 AND external_task_ref=$2",
            &[&owner_id,&external_ref]).map(|row| row.as_ref().map(task_from_row))
            .map_err(|_| identity_error(ResourceIdentityErrorKind::StorageUnavailable))
    }

    pub fn load_resource_structure_task_for_session(
        &self,
        owner_id: &str,
        session_id: &str,
    ) -> Result<Option<ResourceStructureTaskRecord>, ResourceIdentityError> {
        validate_owner_id(owner_id)?;
        validate_ledger_id(session_id)?;
        self.client()?.query_opt(
            "SELECT * FROM yichen_resource.resource_structure_tasks WHERE owner_id=$1 AND session_id=$2",
            &[&owner_id,&session_id],
        ).map(|row| row.as_ref().map(task_from_row))
            .map_err(|_| identity_error(ResourceIdentityErrorKind::StorageUnavailable))
    }

    /// Correlates the same owner, workspace, resource and original admission
    /// even after the terminal parent has dropped its transient claim snapshot.
    pub fn read_single_resource_structure_receipt(
        &self,
        owner: &str,
        workspace: &str,
        batch_id: &str,
        run_id: &str,
        entry_id: &str,
        resource_id: u64,
    ) -> Result<Option<ResourceStructureRunReceipt>, ResourceIdentityError> {
        validate_owner_id(owner)?;
        validate_ledger_id(workspace)?;
        validate_ledger_id(batch_id)?;
        validate_ledger_id(run_id)?;
        validate_ledger_id(entry_id)?;
        let resource_id = db_id(resource_id)?;
        // A single resource batch has one parent run. Never choose an
        // arbitrary generation or borrow a task from a different workspace
        // if the durable records cannot establish a unique binding.
        let row = self.client()?.query_opt(
            &format!(
                "SELECT r.status, COALESCE(r.error_code, r.last_feedback_code) AS diagnostic_code,
                        t.execution_ref,
                        COALESCE(t.execution_ref IS NOT NULL AND s.status = 'published', false) AS published,
                        COALESCE(t.acknowledged, false) AS acknowledged
                 FROM yichen_resource.index_batches b
                 JOIN yichen_resource.index_runs r
                   ON r.batch_id=b.batch_id AND r.run_id=$4 AND r.entry_id=$5
                 LEFT JOIN yichen_resource.resource_stage1_sessions s
                   ON s.owner_id=b.owner_id AND s.batch_id=b.batch_id AND s.resource_id=$6
                 LEFT JOIN yichen_resource.resource_structure_tasks t
                   ON t.owner_id=s.owner_id AND t.session_id=s.session_id AND t.workspace_id=$2
                 WHERE b.owner_id=$1 AND b.batch_id=$3 AND b.resource_count=1
                   AND ({WORKBENCH_STRUCTURE_BATCH_SQL_PREDICATE})"
            ),
            &[&owner, &workspace, &batch_id, &run_id, &entry_id, &resource_id],
        ).map_err(|_| identity_error(ResourceIdentityErrorKind::StorageUnavailable))?;
        row.map(|row| {
            let status = parse_index_run_status(row.get("status"))?;
            Ok(ResourceStructureRunReceipt {
                status,
                diagnostic_code: if status == ResourceManagerIndexRunStatus::Completed {
                    None
                } else {
                    row.get("diagnostic_code")
                },
                execution_ref: row.get("execution_ref"),
                published: row.get("published"),
                acknowledged: row.get("acknowledged"),
            })
        }).transpose()
    }

    pub fn bind_resource_structure_task_execution(
        &self,
        owner_id: &str,
        external_ref: &str,
        execution_ref: &str,
        now: u64,
    ) -> Result<(), ResourceIdentityError> {
        if !execution_ref.strip_prefix("task:").is_some_and(|digest| {
            digest.len() == 64
                && digest
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        }) {
            return Err(identity_error(ResourceIdentityErrorKind::InvalidRecord));
        }
        let count = self.client()?.execute("UPDATE yichen_resource.resource_structure_tasks SET execution_ref=$3,updated_at_unix_ms=GREATEST(updated_at_unix_ms,$4)
            WHERE owner_id=$1 AND external_task_ref=$2 AND submit_started AND (execution_ref IS NULL OR execution_ref=$3)",
            &[&owner_id,&external_ref,&execution_ref,&(now as i64)])
            .map_err(|_| identity_error(ResourceIdentityErrorKind::StorageUnavailable))?;
        if count != 1 {
            return Err(identity_error(ResourceIdentityErrorKind::BindingConflict));
        }
        Ok(())
    }

    /// Crosses the local dispatch boundary exactly once with the standby route
    /// lease. Parent control and the current claim are locked until both the
    /// binding and the Task marker advance or neither does.
    pub fn begin_resource_structure_task_dispatch(
        &self,
        lookup: Stage1DirectSessionIndexRunLookup<'_>,
        workspace_id: &str,
        context: &ResourceStage1ToolContext,
        now: u64,
    ) -> Result<(), ResourceIdentityError> {
        validate_stage1_direct_session_index_run_lookup(&lookup)?;
        validate_ledger_id(workspace_id)?;
        context
            .validate()
            .map_err(|_| identity_error(ResourceIdentityErrorKind::InvalidRecord))?;
        if lookup.expected_worker_id.is_none()
            || context.owner_id != lookup.owner_id
            || context.generation != lookup.generation
            || context.stage != ResourceStage1RunBindingStage::Boundary
            || context.target_id != RESOURCE_STAGE1_DIRECT_BOUNDARY_TARGET_ID
            || context.expires_at_unix_ms <= now
        {
            return Err(identity_error(ResourceIdentityErrorKind::InvalidRecord));
        }
        let now_db = db_time(now)?;
        let mut client = self.client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| identity_error(ResourceIdentityErrorKind::StorageUnavailable))?;
        let runtime = load_stage1_direct_runtime_snapshot_in_transaction(
            &self.catalog_projection_cache,
            &mut tx,
            &lookup,
        )?
        .ok_or_else(|| identity_error(ResourceIdentityErrorKind::RevisionConflict))?;
        if !runtime.parent_accepts_new_work
            || runtime.session.status != ResourceStage1SessionStatus::Running
        {
            return Err(identity_error(ResourceIdentityErrorKind::RevisionConflict));
        }
        let binding = runtime
            .bindings
            .iter()
            .find(|binding| binding.binding_id == context.binding_id)
            .ok_or_else(|| identity_error(ResourceIdentityErrorKind::BindingConflict))?;
        if runtime.resolved_route.is_some()
            || runtime.session.stage != ResourceStage1SessionStage::Boundary
            || runtime.session.session_id != context.session_id
            || runtime.session.source_fence_sha256 != context.source_fence_sha256
            || binding.session_id != context.session_id
            || binding.public_run_id != context.public_run_id
            || binding.stage != context.stage
            || binding.target_id != context.target_id
            || binding.state != ResourceStage1RunBindingState::Prepared
            || binding.updated_at_unix_ms > now
            || binding.expires_at_unix_ms != context.expires_at_unix_ms
            || binding.private_token_sha256 != stage1_private_token_sha256(&context.private_token)
        {
            return Err(identity_error(ResourceIdentityErrorKind::BindingConflict));
        }
        let mut lifecycle = Stage1BindingLifecycle::new(binding.clone())
            .map_err(|_| identity_error(ResourceIdentityErrorKind::InvalidRecord))?;
        lifecycle
            .apply(ResourceStage1RunBindingState::Prepared, now, Stage1BindingCommand::Submit)
            .map_err(|_| identity_error(ResourceIdentityErrorKind::InvalidRecord))?;
        if compare_and_swap_stage1_run_binding_in_transaction(
            &mut tx,
            &lifecycle.into_snapshot(),
            ResourceStage1RunBindingState::Prepared,
        )? != 1
        {
            return Err(identity_error(ResourceIdentityErrorKind::RevisionConflict));
        }
        let count = tx.execute(
            "UPDATE yichen_resource.resource_structure_tasks
             SET submit_started=true, updated_at_unix_ms=GREATEST(updated_at_unix_ms,$6)
             WHERE owner_id=$1 AND workspace_id=$2 AND session_id=$3 AND binding_id=$4
               AND external_task_ref=$5 AND NOT submit_started AND execution_ref IS NULL",
            &[&lookup.owner_id, &workspace_id, &context.session_id, &context.binding_id,
              &context.public_run_id, &now_db],
        ).map_err(|_| identity_error(ResourceIdentityErrorKind::StorageUnavailable))?;
        if count != 1 {
            return Err(identity_error(ResourceIdentityErrorKind::BindingConflict));
        }
        tx.commit()
            .map_err(|_| identity_error(ResourceIdentityErrorKind::StorageUnavailable))
    }

    /// Prepare or renew an exact process-local host lease under the current
    /// parent claim. A Prepared Task remains unable to record acceptance.
    pub fn acquire_resource_structure_task_context(
        &self,
        lookup: Stage1DirectSessionIndexRunLookup<'_>,
        binding_id: &str,
        private_token: &str,
        now: u64,
        lease_expires_at_unix_ms: u64,
    ) -> Result<ResourceStage1ToolContext, ResourceIdentityError> {
        if lease_expires_at_unix_ms <= now {
            return Err(identity_error(ResourceIdentityErrorKind::InvalidRecord));
        }
        let mut client = self.client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| identity_error(ResourceIdentityErrorKind::StorageUnavailable))?;
        let runtime = load_stage1_direct_runtime_snapshot_in_transaction(
            &self.catalog_projection_cache,
            &mut tx,
            &lookup,
        )?
        .ok_or_else(|| identity_error(ResourceIdentityErrorKind::RevisionConflict))?;
        let binding = runtime
            .bindings
            .iter()
            .find(|b| b.binding_id == binding_id)
            .ok_or_else(|| identity_error(ResourceIdentityErrorKind::BindingConflict))?;
        if !runtime.parent_accepts_new_work
            || runtime.session.status == ResourceStage1SessionStatus::Paused
        {
            return Err(identity_error(ResourceIdentityErrorKind::RevisionConflict));
        }
        if runtime.resolved_route.is_some()
            || binding.stage != ResourceStage1RunBindingStage::Boundary
            || runtime.session.stage != ResourceStage1SessionStage::Boundary
            || runtime.session.status != ResourceStage1SessionStatus::Running
        {
            return Err(identity_error(ResourceIdentityErrorKind::BindingConflict));
        }
        let private_token_sha256 = stage1_private_token_sha256(private_token);
        let lease_expires_at_db = i64::try_from(lease_expires_at_unix_ms)
            .map_err(|_| identity_error(ResourceIdentityErrorKind::InvalidRecord))?;
        let now_db = i64::try_from(now)
            .map_err(|_| identity_error(ResourceIdentityErrorKind::InvalidRecord))?;
        let count = tx.execute("UPDATE yichen_resource.resource_stage1_run_bindings b
            SET private_token_sha256=$3,expires_at_unix_ms=$5,updated_at_unix_ms=GREATEST(updated_at_unix_ms,$6)
            WHERE b.binding_id=$1 AND b.session_id=$2 AND EXISTS
            (SELECT 1 FROM yichen_resource.resource_structure_tasks t
             WHERE t.binding_id=b.binding_id AND t.owner_id=$4 AND t.session_id=b.session_id
               AND t.external_task_ref=b.public_run_id
               AND ((b.state='prepared' AND NOT t.submit_started)
                    OR (b.state IN ('submitted','running','agent_finalized') AND t.submit_started)))",
            &[&binding_id,&runtime.session.session_id,&private_token_sha256,&lookup.owner_id,
                &lease_expires_at_db,&now_db])
            .map_err(|_| identity_error(ResourceIdentityErrorKind::StorageUnavailable))?;
        if count != 1 {
            return Err(identity_error(ResourceIdentityErrorKind::BindingConflict));
        }
        let context = ResourceStage1ToolContext {
            owner_id: lookup.owner_id.to_owned(),
            session_id: binding.session_id.clone(),
            generation: runtime.session.generation,
            binding_id: binding.binding_id.clone(),
            public_run_id: binding.public_run_id.clone(),
            target_id: binding.target_id.clone(),
            stage: binding.stage,
            private_token: private_token.to_owned(),
            source_fence_sha256: runtime.session.source_fence_sha256,
            idempotency_key: format!("structure-tool-{}", binding.binding_id),
            expires_at_unix_ms: lease_expires_at_unix_ms,
        };
        context
            .validate()
            .map_err(|_| identity_error(ResourceIdentityErrorKind::InvalidRecord))?;
        tx.commit()
            .map_err(|_| identity_error(ResourceIdentityErrorKind::StorageUnavailable))?;
        Ok(context)
    }

    pub fn record_resource_structure_terminal_report(
        &self,
        owner: &str,
        external: &str,
        report: &Value,
        now: u64,
    ) -> Result<(), ResourceIdentityError> {
        let execution = report
            .get("execution_ref")
            .and_then(Value::as_str)
            .ok_or_else(|| identity_error(ResourceIdentityErrorKind::InvalidRecord))?;
        if report.get("external_task_ref").and_then(Value::as_str) != Some(external) {
            return Err(identity_error(ResourceIdentityErrorKind::BindingConflict));
        }
        let count = self.client()?.execute("UPDATE yichen_resource.resource_structure_tasks SET terminal_report=$4,updated_at_unix_ms=GREATEST(updated_at_unix_ms,$5)
            WHERE owner_id=$1 AND external_task_ref=$2 AND execution_ref=$3 AND (terminal_report IS NULL OR terminal_report=$4)",
            &[&owner,&external,&execution,&report,&(now as i64)])
            .map_err(|_| identity_error(ResourceIdentityErrorKind::StorageUnavailable))?;
        if count != 1 {
            return Err(identity_error(ResourceIdentityErrorKind::BindingConflict));
        }
        Ok(())
    }

    pub fn settle_resource_structure_report(
        &self,
        owner: &str,
        external: &str,
        disposition: &str,
        acknowledged: bool,
        now: u64,
    ) -> Result<(), ResourceIdentityError> {
        if !matches!(disposition, "accepted" | "dropped") {
            return Err(identity_error(ResourceIdentityErrorKind::InvalidRecord));
        }
        let count = self
            .client()?
            .execute(
                "UPDATE yichen_resource.resource_structure_tasks SET processing_disposition=$3,
            acknowledged=acknowledged OR $4,updated_at_unix_ms=GREATEST(updated_at_unix_ms,$5)
            WHERE owner_id=$1 AND external_task_ref=$2 AND terminal_report IS NOT NULL
            AND (processing_disposition IS NULL OR processing_disposition=$3)",
                &[
                    &owner,
                    &external,
                    &disposition,
                    &acknowledged,
                    &(now as i64),
                ],
            )
            .map_err(|_| identity_error(ResourceIdentityErrorKind::StorageUnavailable))?;
        if count != 1 {
            return Err(identity_error(ResourceIdentityErrorKind::BindingConflict));
        }
        Ok(())
    }

    pub fn pending_resource_structure_reports(
        &self,
        owner: &str,
        observed_refs: &[String],
    ) -> Result<Vec<ResourceStructureTaskRecord>, ResourceIdentityError> {
        self.client()?.query("SELECT t.* FROM yichen_resource.resource_structure_tasks t
            LEFT JOIN yichen_resource.resource_stage1_sessions s ON s.session_id=t.session_id
            WHERE t.owner_id=$1 AND NOT t.acknowledged
            AND t.external_task_ref=ANY($2)
            AND (t.processing_disposition IS NOT NULL OR s.session_id IS NULL OR s.status IN ('published','failed','cancelled','source_changed'))
            ORDER BY t.updated_at_unix_ms,t.external_task_ref LIMIT 4", &[&owner,&observed_refs])
            .map(|rows| rows.iter().map(task_from_row).collect())
            .map_err(|_| identity_error(ResourceIdentityErrorKind::StorageUnavailable))
    }

    pub fn resource_structure_task_published(
        &self,
        owner: &str,
        external: &str,
    ) -> Result<bool, ResourceIdentityError> {
        self.client()?
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM yichen_resource.resource_structure_tasks t
            JOIN yichen_resource.resource_stage1_sessions s ON s.session_id=t.session_id
            WHERE t.owner_id=$1 AND t.external_task_ref=$2 AND s.status='published')",
                &[&owner, &external],
            )
            .map(|row| row.get(0))
            .map_err(|_| identity_error(ResourceIdentityErrorKind::StorageUnavailable))
    }
}
