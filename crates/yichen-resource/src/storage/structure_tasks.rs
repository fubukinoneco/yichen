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
        if runtime.session.session_id != binding.session_id || !runtime.parent_accepts_new_work {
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
            WHERE owner_id=$1 AND external_task_ref=$2 AND (execution_ref IS NULL OR execution_ref=$3)",
            &[&owner_id,&external_ref,&execution_ref,&(now as i64)])
            .map_err(|_| identity_error(ResourceIdentityErrorKind::StorageUnavailable))?;
        if count != 1 {
            return Err(identity_error(ResourceIdentityErrorKind::BindingConflict));
        }
        Ok(())
    }

    /// Records the dispatch boundary under the original parent claim before
    /// crossing into Workbench. This persistent bit is evidence only, not
    /// authority to send again after the original worker is gone.
    pub fn mark_resource_structure_task_submit_started(
        &self,
        lookup: Stage1DirectSessionIndexRunLookup<'_>,
        external_ref: &str,
        now: u64,
    ) -> Result<(), ResourceIdentityError> {
        let mut client = self.client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| identity_error(ResourceIdentityErrorKind::StorageUnavailable))?;
        let runtime = load_stage1_direct_runtime_snapshot_in_transaction(
            &self.catalog_projection_cache,
            &mut tx,
            &lookup,
        )?
        .filter(|runtime| runtime.parent_accepts_new_work)
        .ok_or_else(|| identity_error(ResourceIdentityErrorKind::RevisionConflict))?;
        if !runtime.bindings.iter().any(|binding| {
            binding.public_run_id == external_ref
                && binding.stage == ResourceStage1RunBindingStage::Boundary
                && binding.state == ResourceStage1RunBindingState::Submitted
        }) {
            return Err(identity_error(ResourceIdentityErrorKind::BindingConflict));
        }
        let now = i64::try_from(now)
            .map_err(|_| identity_error(ResourceIdentityErrorKind::InvalidRecord))?;
        let count = tx.execute(
            "UPDATE yichen_resource.resource_structure_tasks SET submit_started=true,updated_at_unix_ms=GREATEST(updated_at_unix_ms,$3)
             WHERE owner_id=$1 AND external_task_ref=$2 AND session_id=$4 AND NOT submit_started",
            &[&lookup.owner_id,&external_ref,&now,&runtime.session.session_id],
        ).map_err(|_| identity_error(ResourceIdentityErrorKind::StorageUnavailable))?;
        if count != 1 {
            return Err(identity_error(ResourceIdentityErrorKind::BindingConflict));
        }
        tx.commit()
            .map_err(|_| identity_error(ResourceIdentityErrorKind::StorageUnavailable))
    }

    /// A process-local host lease can be reacquired only through the current
    /// parent claim. Rotating its digest fences handlers from the old worker.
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
            || binding.stage != ResourceStage1RunBindingStage::Boundary
            || is_stage1_terminal_session_status(runtime.session.status)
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
            (SELECT 1 FROM yichen_resource.resource_structure_tasks t WHERE t.binding_id=b.binding_id AND t.owner_id=$4)",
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
