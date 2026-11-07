//! Bounded, passive headers from the resource task owners. These read results
//! are not persisted projections and do not establish current publication.
use std::fmt;

use postgres::error::SqlState;
use postgres::types::{FromSqlOwned, ToSql};
use postgres::{Client, Row};
use yichen_contracts::{
    ResourceManagerIndexRunStatus, ResourceStage2PackageRunState, ResourceStage3SessionState,
    ResourceTaskStage, TaskProgress,
};

use crate::storage::PostgresResourceIdentityStore;

const MAX_PAGE: u16 = 200;
const OBSERVATION_BUDGET_SQL: &str =
    "SET LOCAL statement_timeout = '150ms'; SET LOCAL lock_timeout = '5ms';";

// Each source uses its original owner/resource index and bounds its headers
// before the UNION sort. The cursor and all three ORDER BY clauses use the
// same (resource, stage, generation, original task ref) ascending tuple.
const TASK_PAGE_SQL: &str = r#"
WITH headers AS (
    (SELECT h.owner_id, h.resource_id, 1::smallint AS stage_rank,
            'stage1-run:' || r.run_id AS task_ref,
            CASE r.status WHEN 0 THEN 'queued' WHEN 1 THEN 'running'
                WHEN 2 THEN 'waiting_for_channel' WHEN 3 THEN 'completed'
                WHEN 4 THEN 'failed' WHEN 5 THEN 'cancelled' END AS state,
            s.generation, COALESCE(s.generation, 0)::bigint AS sort_generation,
            h.revision, r.expected_revision, p.revision AS progress_revision,
            c.revision AS control_revision, s.state_revision AS session_revision,
            s.status AS session_status,
            COALESCE(CASE c.state WHEN 1 THEN 'pause_requested' WHEN 2 THEN 'paused'
                WHEN 3 THEN 'cancel_requested' WHEN 4 THEN 'cancelled'
                WHEN 5 THEN 'committing' END, p.current_stage_id, s.stage) AS phase,
            p.completed_steps::bigint AS completed_units, p.total_steps::bigint AS total_units,
            r.created_at_unix_ms,
            GREATEST(r.updated_at_unix_ms, h.updated_at_unix_ms, p.updated_at_unix_ms,
                c.updated_at_unix_ms, s.updated_at_unix_ms) AS updated_at_unix_ms
     FROM yichen_resource.resource_stage1_admission_heads h
     JOIN yichen_resource.index_runs r ON r.run_id = h.run_id
         AND r.batch_id = h.batch_id AND r.entry_id = h.entry_id
     JOIN yichen_resource.index_batches b ON b.batch_id = h.batch_id AND b.owner_id = h.owner_id
     LEFT JOIN yichen_resource.index_run_progress p ON p.run_id = h.run_id AND p.batch_id = h.batch_id
     LEFT JOIN yichen_resource.index_batch_controls c ON c.batch_id = h.batch_id
     LEFT JOIN yichen_resource.resource_stage1_sessions s ON s.owner_id = h.owner_id
         AND s.batch_id = h.batch_id AND s.resource_id = h.resource_id
         AND r.claim_source_snapshot->>'resource_id' = h.resource_id::text
         AND s.generation::text = r.claim_source_snapshot->>'claimed_record_revision'
     WHERE h.owner_id = $1 AND ($2::smallint IS NULL OR $2 = 1)
       AND ($3::bigint IS NULL OR h.resource_id = $3)
       AND ($4::bigint IS NULL OR
           (h.resource_id, 1::smallint, COALESCE(s.generation, 0), ('stage1-run:' || r.run_id) COLLATE "C")
           > ($4, $5::smallint, $6::bigint, $7::text COLLATE "C"))
       AND ($8::text IS NULL OR 'stage1-run:' || r.run_id = $8)
     ORDER BY h.resource_id, COALESCE(s.generation, 0), ('stage1-run:' || r.run_id) COLLATE "C"
     LIMIT $9)
    UNION ALL
    (SELECT p.owner_id, p.resource_id, 2::smallint AS stage_rank,
            'stage2-package:' || p.package_run_id::text AS task_ref, p.state,
            p.generation, p.generation AS sort_generation, p.revision,
            NULL::bigint AS expected_revision, NULL::bigint AS progress_revision,
            NULL::bigint AS control_revision, NULL::bigint AS session_revision,
            NULL::text AS session_status, NULL::text AS phase,
            NULL::bigint AS completed_units, NULL::bigint AS total_units,
            p.created_at_unix_ms, p.updated_at_unix_ms
     FROM yichen_resource.resource_stage2_package_runs p
     WHERE p.owner_id = $1 AND ($2::smallint IS NULL OR $2 = 2)
       AND ($3::bigint IS NULL OR p.resource_id = $3)
       AND ($4::bigint IS NULL OR
           (p.resource_id, 2::smallint, p.generation, ('stage2-package:' || p.package_run_id::text) COLLATE "C")
           > ($4, $5::smallint, $6::bigint, $7::text COLLATE "C"))
       AND ($8::text IS NULL OR 'stage2-package:' || p.package_run_id::text = $8)
     ORDER BY p.resource_id, p.generation, ('stage2-package:' || p.package_run_id::text) COLLATE "C"
     LIMIT $9)
    UNION ALL
    (SELECT s.owner_id, s.resource_id, 3::smallint AS stage_rank,
            'stage3-session:' || s.session_id AS task_ref, s.state,
            s.generation, s.generation AS sort_generation, s.revision,
            NULL::bigint AS expected_revision, NULL::bigint AS progress_revision,
            NULL::bigint AS control_revision, NULL::bigint AS session_revision,
            NULL::text AS session_status, NULL::text AS phase,
            NULL::bigint AS completed_units, NULL::bigint AS total_units,
            s.created_at_unix_ms, s.updated_at_unix_ms
     FROM yichen_resource.resource_stage3_sessions s
     WHERE s.owner_id = $1 AND ($2::smallint IS NULL OR $2 = 3)
       AND ($3::bigint IS NULL OR s.resource_id = $3)
       AND ($4::bigint IS NULL OR
           (s.resource_id, 3::smallint, s.generation, ('stage3-session:' || s.session_id) COLLATE "C")
           > ($4, $5::smallint, $6::bigint, $7::text COLLATE "C"))
       AND ($8::text IS NULL OR 'stage3-session:' || s.session_id = $8)
     ORDER BY s.resource_id, s.generation, ('stage3-session:' || s.session_id) COLLATE "C"
     LIMIT $9)
)
SELECT * FROM headers
ORDER BY resource_id, stage_rank, sort_generation, task_ref COLLATE "C"
LIMIT $9
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceTaskObservationError {
    InvalidRequest,
    Busy,
    NotReady,
    Unavailable,
    Integrity,
}

impl fmt::Display for ResourceTaskObservationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidRequest => "resource.task_observation.request_invalid",
            Self::Busy => "resource.task_observation.busy",
            Self::NotReady => "resource.task_observation.not_ready",
            Self::Unavailable => "resource.task_observation.unavailable",
            Self::Integrity => "resource.task_observation.integrity",
        })
    }
}

impl std::error::Error for ResourceTaskObservationError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceTaskObservationCursor {
    pub owner_id: String,
    pub stage_filter: Option<ResourceTaskStage>,
    pub resource_filter: Option<u64>,
    pub resource_id: u64,
    pub stage: ResourceTaskStage,
    /// Zero is only the ordering sentinel for a Stage 1 session not yet created.
    pub generation: u64,
    pub task_ref: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceTaskObservationRequest {
    pub owner_id: String,
    pub stage: Option<ResourceTaskStage>,
    pub resource_id: Option<u64>,
    /// Exact original task lookup requires both the resource and stage hints.
    pub task_ref: Option<String>,
    pub page_size: u16,
    pub after: Option<ResourceTaskObservationCursor>,
}

impl ResourceTaskObservationRequest {
    pub fn validate(&self) -> Result<(), ResourceTaskObservationError> {
        if !bounded_text(&self.owner_id, 128)
            || !(1..=MAX_PAGE).contains(&self.page_size)
            || self.resource_id.is_some_and(|id| !positive_database_id(id))
        {
            return Err(ResourceTaskObservationError::InvalidRequest);
        }
        if let Some(task_ref) = &self.task_ref {
            if self.resource_id.is_none()
                || self.after.is_some()
                || !self
                    .stage
                    .is_some_and(|stage| valid_task_ref(stage, task_ref))
            {
                return Err(ResourceTaskObservationError::InvalidRequest);
            }
        }
        if let Some(cursor) = &self.after {
            if cursor.owner_id != self.owner_id
                || cursor.stage_filter != self.stage
                || cursor.resource_filter != self.resource_id
                || !positive_database_id(cursor.resource_id)
                || cursor.generation > i64::MAX as u64
                || cursor.stage != ResourceTaskStage::Stage1 && cursor.generation == 0
                || self.stage.is_some_and(|stage| stage != cursor.stage)
                || self.resource_id.is_some_and(|id| id != cursor.resource_id)
                || !valid_task_ref(cursor.stage, &cursor.task_ref)
            {
                return Err(ResourceTaskObservationError::InvalidRequest);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceObservedTaskState {
    Stage1(ResourceManagerIndexRunStatus),
    Stage2(ResourceStage2PackageRunState),
    Stage3(ResourceStage3SessionState),
}

impl ResourceObservedTaskState {
    pub const fn stage(self) -> ResourceTaskStage {
        match self {
            Self::Stage1(_) => ResourceTaskStage::Stage1,
            Self::Stage2(_) => ResourceTaskStage::Stage2,
            Self::Stage3(_) => ResourceTaskStage::Stage3,
        }
    }

    pub const fn state_name(self) -> &'static str {
        match self {
            Self::Stage1(ResourceManagerIndexRunStatus::Queued) => "queued",
            Self::Stage1(ResourceManagerIndexRunStatus::Running) => "running",
            Self::Stage1(ResourceManagerIndexRunStatus::WaitingForChannel) => "waiting_for_channel",
            Self::Stage1(ResourceManagerIndexRunStatus::Completed) => "completed",
            Self::Stage1(ResourceManagerIndexRunStatus::Failed) => "failed",
            Self::Stage1(ResourceManagerIndexRunStatus::Cancelled) => "cancelled",
            Self::Stage2(ResourceStage2PackageRunState::Prepared) => "prepared",
            Self::Stage2(ResourceStage2PackageRunState::Running) => "running",
            Self::Stage2(ResourceStage2PackageRunState::Paused) => "paused",
            Self::Stage2(ResourceStage2PackageRunState::Cancelling) => "cancelling",
            Self::Stage2(ResourceStage2PackageRunState::Completed) => "completed",
            Self::Stage2(ResourceStage2PackageRunState::Failed) => "failed",
            Self::Stage2(ResourceStage2PackageRunState::Cancelled) => "cancelled",
            Self::Stage3(ResourceStage3SessionState::Queued) => "queued",
            Self::Stage3(ResourceStage3SessionState::Preflight) => "preflight",
            Self::Stage3(ResourceStage3SessionState::Reading) => "reading",
            Self::Stage3(ResourceStage3SessionState::Cleaning) => "cleaning",
            Self::Stage3(ResourceStage3SessionState::Structuring) => "structuring",
            Self::Stage3(ResourceStage3SessionState::Analyzing) => "analyzing",
            Self::Stage3(ResourceStage3SessionState::Validating) => "validating",
            Self::Stage3(ResourceStage3SessionState::ReadyForReview) => "ready_for_review",
            Self::Stage3(ResourceStage3SessionState::Unsupported) => "unsupported",
            Self::Stage3(ResourceStage3SessionState::Failed) => "failed",
            Self::Stage3(ResourceStage3SessionState::Cancelled) => "cancelled",
            Self::Stage3(ResourceStage3SessionState::Stale) => "stale",
            Self::Stage3(ResourceStage3SessionState::Completed) => "completed",
        }
    }

    /// Original execution completion is not proof of resource publication.
    pub const fn is_terminal(self) -> bool {
        match self {
            Self::Stage1(state) => matches!(
                state,
                ResourceManagerIndexRunStatus::Completed
                    | ResourceManagerIndexRunStatus::Failed
                    | ResourceManagerIndexRunStatus::Cancelled
            ),
            Self::Stage2(state) => matches!(
                state,
                ResourceStage2PackageRunState::Completed
                    | ResourceStage2PackageRunState::Failed
                    | ResourceStage2PackageRunState::Cancelled
            ),
            Self::Stage3(state) => state.is_terminal(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceObservedTask {
    pub owner_id: String,
    pub resource_id: u64,
    pub task_ref: String,
    pub state: ResourceObservedTaskState,
    /// A composite of the original owner revisions, never a timestamp CAS.
    pub revision: String,
    pub generation: Option<u64>,
    pub phase: Option<String>,
    pub progress: Option<TaskProgress>,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
}

impl ResourceObservedTask {
    pub fn validate(&self) -> Result<(), ResourceTaskObservationError> {
        if !bounded_text(&self.owner_id, 128)
            || !positive_database_id(self.resource_id)
            || !valid_task_ref(self.state.stage(), &self.task_ref)
            || !bounded_text(&self.revision, 256)
            || self
                .generation
                .is_some_and(|value| !positive_database_id(value))
            || self.state.stage() != ResourceTaskStage::Stage1 && self.generation.is_none()
            || self
                .phase
                .as_deref()
                .is_some_and(|phase| !bounded_text(phase, 128))
            || self.created_at_unix_ms == 0
            || self.updated_at_unix_ms < self.created_at_unix_ms
            || self
                .progress
                .as_ref()
                .is_some_and(|progress| progress.validate().is_err())
        {
            return Err(ResourceTaskObservationError::Integrity);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceTaskObservationPage {
    pub entries: Vec<ResourceObservedTask>,
    pub next_cursor: Option<ResourceTaskObservationCursor>,
}

impl PostgresResourceIdentityStore {
    /// Never activates storage, refreshes catalogs, appends projections or
    /// borrows the worker/heartbeat connection. Busy foreground work wins.
    pub fn observe_task_page(
        &self,
        request: &ResourceTaskObservationRequest,
    ) -> Result<ResourceTaskObservationPage, ResourceTaskObservationError> {
        request.validate()?;
        let mut client = self
            .try_client()
            .map_err(|_| ResourceTaskObservationError::Unavailable)?
            .ok_or(ResourceTaskObservationError::Busy)?;
        let stage = request.stage.map(stage_rank);
        let resource_id = request.resource_id.map(|value| value as i64);
        let cursor = request.after.as_ref();
        let after_resource = cursor.map(|value| value.resource_id as i64);
        let after_stage = cursor.map(|value| stage_rank(value.stage));
        let after_generation = cursor.map(|value| value.generation as i64);
        let after_task = cursor.map(|value| value.task_ref.as_str());
        let limit = i64::from(request.page_size) + 1;
        let rows = bounded_read(
            &mut client,
            TASK_PAGE_SQL,
            &[
                &request.owner_id,
                &stage,
                &resource_id,
                &after_resource,
                &after_stage,
                &after_generation,
                &after_task,
                &request.task_ref,
                &limit,
            ],
        )?;
        let entries = rows
            .iter()
            .map(parse_header)
            .collect::<Result<Vec<_>, _>>()?;
        finish_page(request, entries)
    }
}

fn bounded_read(
    client: &mut Client,
    sql: &str,
    parameters: &[&(dyn ToSql + Sync)],
) -> Result<Vec<Row>, ResourceTaskObservationError> {
    let mut transaction = client
        .build_transaction()
        .read_only(true)
        .start()
        .map_err(database_error)?;
    transaction
        .batch_execute(OBSERVATION_BUDGET_SQL)
        .map_err(database_error)?;
    let rows = transaction.query(sql, parameters).map_err(database_error)?;
    transaction.commit().map_err(database_error)?;
    Ok(rows)
}

fn finish_page(
    request: &ResourceTaskObservationRequest,
    mut entries: Vec<ResourceObservedTask>,
) -> Result<ResourceTaskObservationPage, ResourceTaskObservationError> {
    if entries.len() > usize::from(request.page_size) + 1 {
        return Err(ResourceTaskObservationError::Integrity);
    }
    for task in &entries {
        task.validate()?;
        if task.owner_id != request.owner_id
            || request
                .stage
                .is_some_and(|stage| task.state.stage() != stage)
            || request.resource_id.is_some_and(|id| task.resource_id != id)
            || request
                .task_ref
                .as_deref()
                .is_some_and(|id| task.task_ref != id)
            || request
                .after
                .as_ref()
                .is_some_and(|cursor| sort_key(task) <= cursor_key(cursor))
        {
            return Err(ResourceTaskObservationError::Integrity);
        }
    }
    if entries
        .windows(2)
        .any(|pair| sort_key(&pair[0]) >= sort_key(&pair[1]))
    {
        return Err(ResourceTaskObservationError::Integrity);
    }
    let has_more = entries.len() > usize::from(request.page_size);
    entries.truncate(usize::from(request.page_size));
    let next_cursor = if has_more {
        entries.last().map(|task| ResourceTaskObservationCursor {
            owner_id: request.owner_id.clone(),
            stage_filter: request.stage,
            resource_filter: request.resource_id,
            resource_id: task.resource_id,
            stage: task.state.stage(),
            generation: task.generation.unwrap_or(0),
            task_ref: task.task_ref.clone(),
        })
    } else {
        None
    };
    Ok(ResourceTaskObservationPage {
        entries,
        next_cursor,
    })
}

fn sort_key(task: &ResourceObservedTask) -> (u64, i16, u64, &str) {
    (
        task.resource_id,
        stage_rank(task.state.stage()),
        task.generation.unwrap_or(0),
        &task.task_ref,
    )
}

fn cursor_key(cursor: &ResourceTaskObservationCursor) -> (u64, i16, u64, &str) {
    (
        cursor.resource_id,
        stage_rank(cursor.stage),
        cursor.generation,
        &cursor.task_ref,
    )
}

fn parse_header(row: &Row) -> Result<ResourceObservedTask, ResourceTaskObservationError> {
    let stage: i16 = column(row, "stage_rank")?;
    let state: String = column(row, "state")?;
    let state = match stage {
        1 => ResourceObservedTaskState::Stage1(decode_state(state)?),
        2 => ResourceObservedTaskState::Stage2(decode_state(state)?),
        3 => ResourceObservedTaskState::Stage3(decode_state(state)?),
        _ => return Err(ResourceTaskObservationError::Integrity),
    };
    let generation = optional_id(row, "generation")?;
    let revision = positive_id(row, "revision")?;
    let revision = if stage == 1 {
        let expected = positive_id(row, "expected_revision")?;
        let progress = optional_id(row, "progress_revision")?;
        let control = optional_id(row, "control_revision")?;
        let session = optional_id(row, "session_revision")?;
        let session_status: Option<String> = column(row, "session_status")?;
        if let Some(status) = &session_status {
            let _: yichen_contracts::ResourceStage1SessionStatus = decode_state(status.clone())?;
        }
        format!(
            "head:{revision}:source:{expected}:progress:{}:control:{}:session:{}:generation:{}:state:{}:{}",
            optional_revision(progress),
            optional_revision(control),
            optional_revision(session),
            optional_revision(generation),
            state.state_name(),
            session_status.as_deref().unwrap_or("none")
        )
    } else {
        format!(
            "source:{revision}:generation:{}",
            optional_revision(generation)
        )
    };
    let completed = optional_nonnegative(row, "completed_units")?;
    let total = optional_id(row, "total_units")?;
    let progress = match (completed, total) {
        (Some(completed), Some(total)) => Some(
            TaskProgress::new(completed, Some(total), None)
                .map_err(|_| ResourceTaskObservationError::Integrity)?,
        ),
        (None, None) => None,
        _ => return Err(ResourceTaskObservationError::Integrity),
    };
    let task = ResourceObservedTask {
        owner_id: column(row, "owner_id")?,
        resource_id: positive_id(row, "resource_id")?,
        task_ref: column(row, "task_ref")?,
        state,
        revision,
        generation,
        phase: column(row, "phase")?,
        progress,
        created_at_unix_ms: positive_id(row, "created_at_unix_ms")?,
        updated_at_unix_ms: positive_id(row, "updated_at_unix_ms")?,
    };
    task.validate()?;
    Ok(task)
}

fn decode_state<T: serde::de::DeserializeOwned>(
    state: String,
) -> Result<T, ResourceTaskObservationError> {
    serde_json::from_value(serde_json::Value::String(state))
        .map_err(|_| ResourceTaskObservationError::Integrity)
}

fn column<T: FromSqlOwned>(row: &Row, name: &str) -> Result<T, ResourceTaskObservationError> {
    row.try_get(name)
        .map_err(|_| ResourceTaskObservationError::Integrity)
}

fn positive_id(row: &Row, name: &str) -> Result<u64, ResourceTaskObservationError> {
    let value: i64 = column(row, name)?;
    u64::try_from(value)
        .ok()
        .filter(|value| *value > 0)
        .ok_or(ResourceTaskObservationError::Integrity)
}

fn optional_id(row: &Row, name: &str) -> Result<Option<u64>, ResourceTaskObservationError> {
    optional_nonnegative(row, name)?
        .map(|value| {
            if value > 0 {
                Ok(value)
            } else {
                Err(ResourceTaskObservationError::Integrity)
            }
        })
        .transpose()
}

fn optional_nonnegative(
    row: &Row,
    name: &str,
) -> Result<Option<u64>, ResourceTaskObservationError> {
    let value: Option<i64> = column(row, name)?;
    value
        .map(|value| u64::try_from(value).map_err(|_| ResourceTaskObservationError::Integrity))
        .transpose()
}

fn optional_revision(value: Option<u64>) -> String {
    value
        .map(|value| value.to_string())
        .unwrap_or_else(|| "none".to_owned())
}

fn bounded_text(value: &str, bound: usize) -> bool {
    !value.trim().is_empty() && value.len() <= bound && !value.chars().any(char::is_control)
}

fn positive_database_id(value: u64) -> bool {
    value > 0 && value <= i64::MAX as u64
}

fn valid_task_ref(stage: ResourceTaskStage, value: &str) -> bool {
    let prefix = match stage {
        ResourceTaskStage::Stage1 => "stage1-run:",
        ResourceTaskStage::Stage2 => "stage2-package:",
        ResourceTaskStage::Stage3 => "stage3-session:",
    };
    let Some(source_id) = value.strip_prefix(prefix) else {
        return false;
    };
    if !bounded_text(source_id, 128) {
        return false;
    }
    stage != ResourceTaskStage::Stage2
        || source_id
            .parse::<u64>()
            .ok()
            .is_some_and(|id| positive_database_id(id) && source_id == id.to_string())
}

fn stage_rank(stage: ResourceTaskStage) -> i16 {
    match stage {
        ResourceTaskStage::Stage1 => 1,
        ResourceTaskStage::Stage2 => 2,
        ResourceTaskStage::Stage3 => 3,
    }
}

fn database_error(error: postgres::Error) -> ResourceTaskObservationError {
    match error.code() {
        Some(&SqlState::QUERY_CANCELED | &SqlState::LOCK_NOT_AVAILABLE) => {
            ResourceTaskObservationError::Busy
        }
        Some(
            &SqlState::UNDEFINED_TABLE
            | &SqlState::UNDEFINED_COLUMN
            | &SqlState::INVALID_SCHEMA_NAME,
        ) => ResourceTaskObservationError::NotReady,
        _ => ResourceTaskObservationError::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> ResourceTaskObservationRequest {
        ResourceTaskObservationRequest {
            owner_id: "original-owner".to_owned(),
            stage: None,
            resource_id: None,
            task_ref: None,
            page_size: 2,
            after: None,
        }
    }

    fn task(
        resource_id: u64,
        state: ResourceObservedTaskState,
        generation: Option<u64>,
        id: &str,
    ) -> ResourceObservedTask {
        ResourceObservedTask {
            owner_id: "original-owner".to_owned(),
            resource_id,
            task_ref: id.to_owned(),
            state,
            revision: "source:1".to_owned(),
            generation,
            phase: None,
            progress: None,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 2,
        }
    }

    #[test]
    fn resource_task_observation_cursor_matches_original_header_order_and_never_crosses_owner_or_filter()
     {
        let tasks = vec![
            task(
                7,
                ResourceObservedTaskState::Stage1(ResourceManagerIndexRunStatus::Queued),
                None,
                "stage1-run:original",
            ),
            task(
                7,
                ResourceObservedTaskState::Stage2(ResourceStage2PackageRunState::Prepared),
                Some(3),
                "stage2-package:12",
            ),
            task(
                7,
                ResourceObservedTaskState::Stage3(ResourceStage3SessionState::ReadyForReview),
                Some(3),
                "stage3-session:original",
            ),
            task(
                8,
                ResourceObservedTaskState::Stage1(ResourceManagerIndexRunStatus::Completed),
                Some(1),
                "stage1-run:next",
            ),
        ];
        let first = finish_page(&request(), tasks[..3].to_vec()).expect("bounded first page");
        assert_eq!(first.entries, tasks[..2]);
        let cursor = first.next_cursor.expect("more original headers");
        assert_eq!(cursor_key(&cursor), sort_key(&tasks[1]));
        let mut next = request();
        next.after = Some(cursor);
        next.validate().expect("same owner and filters");
        assert_eq!(
            finish_page(&next, tasks[2..].to_vec())
                .expect("next page")
                .entries,
            tasks[2..]
        );
        assert_eq!(
            finish_page(&next, tasks[1..3].to_vec()),
            Err(ResourceTaskObservationError::Integrity)
        );
        for changed in [0, 1, 2] {
            let mut foreign = next.clone();
            match changed {
                0 => foreign.owner_id = "other-owner".to_owned(),
                1 => foreign.stage = Some(ResourceTaskStage::Stage3),
                _ => foreign.resource_id = Some(8),
            }
            assert_eq!(
                foreign.validate(),
                Err(ResourceTaskObservationError::InvalidRequest)
            );
        }
        let mut foreign = tasks[0].clone();
        foreign.owner_id = "other-owner".to_owned();
        assert_eq!(
            finish_page(&request(), vec![foreign]),
            Err(ResourceTaskObservationError::Integrity)
        );
        assert_eq!(
            finish_page(&request(), vec![tasks[1].clone(), tasks[0].clone()]),
            Err(ResourceTaskObservationError::Integrity)
        );
    }

    #[test]
    fn resource_task_observation_keeps_uncreated_generation_and_original_execution_states_without_publication_claims()
     {
        let queued = task(
            7,
            ResourceObservedTaskState::Stage1(ResourceManagerIndexRunStatus::Queued),
            None,
            "stage1-run:original",
        );
        queued.validate().expect("no direct session exists yet");
        assert_eq!(queued.generation, None);
        assert_eq!(queued.progress, None);
        assert!(!queued.state.is_terminal());
        for (state, name, terminal) in [
            (
                ResourceObservedTaskState::Stage1(ResourceManagerIndexRunStatus::Completed),
                "completed",
                true,
            ),
            (
                ResourceObservedTaskState::Stage2(ResourceStage2PackageRunState::Prepared),
                "prepared",
                false,
            ),
            (
                ResourceObservedTaskState::Stage2(ResourceStage2PackageRunState::Paused),
                "paused",
                false,
            ),
            (
                ResourceObservedTaskState::Stage2(ResourceStage2PackageRunState::Completed),
                "completed",
                true,
            ),
            (
                ResourceObservedTaskState::Stage3(ResourceStage3SessionState::ReadyForReview),
                "ready_for_review",
                true,
            ),
            (
                ResourceObservedTaskState::Stage3(ResourceStage3SessionState::Stale),
                "stale",
                true,
            ),
        ] {
            assert_eq!(state.state_name(), name);
            assert_eq!(state.is_terminal(), terminal);
            assert_ne!(state.state_name(), "published");
        }
        let mut exact = request();
        exact.stage = Some(ResourceTaskStage::Stage2);
        exact.resource_id = Some(7);
        exact.task_ref = Some("stage2-package:12".to_owned());
        exact.validate().expect("exact original parent");
        for id in [
            "stage2-session:12",
            "stage2-package:012",
            "stage2-package:0",
            "stage1-run:original",
        ] {
            exact.task_ref = Some(id.to_owned());
            assert_eq!(
                exact.validate(),
                Err(ResourceTaskObservationError::InvalidRequest)
            );
        }
    }

    #[test]
    fn resource_task_observation_uses_one_parameterized_read_budget_and_no_catalog_refresh_or_write_path()
     {
        assert_eq!(TASK_PAGE_SQL.matches("UNION ALL").count(), 2);
        assert_eq!(TASK_PAGE_SQL.matches("LIMIT $9").count(), 4);
        for owner in ["h.owner_id = $1", "p.owner_id = $1", "s.owner_id = $1"] {
            assert!(TASK_PAGE_SQL.contains(owner));
        }
        assert!(TASK_PAGE_SQL.contains("resource_stage1_admission_heads h"));
        assert!(
            TASK_PAGE_SQL.contains(
                "s.generation::text = r.claim_source_snapshot->>'claimed_record_revision'"
            )
        );
        assert!(
            TASK_PAGE_SQL.contains(
                "ORDER BY resource_id, stage_rank, sort_generation, task_ref COLLATE \"C\""
            )
        );
        assert_eq!(
            OBSERVATION_BUDGET_SQL.matches("statement_timeout").count(),
            1
        );
        for disallowed in [
            "catalog",
            "session_payload",
            "INSERT",
            "UPDATE",
            "FOR UPDATE",
            "pg_sleep",
            "OFFSET",
        ] {
            assert!(!TASK_PAGE_SQL.contains(disallowed));
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires the prepared PostgreSQL Windows runtime; one owned task-observation fixture"]
    fn resource_task_observation_original_sql_pages_and_releases_failed_read_transactions() {
        use std::path::PathBuf;
        use std::time::{Duration, Instant};
        use yichen_postgres_runtime::{
            BootstrapCredential, DatabaseTarget, PostgresClusterInitializer,
            PostgresProcessManager, WorkspaceDatabaseKey,
        };
        use yichen_runtime::StopReason;

        let runtime =
            PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime path"))
                .canonicalize()
                .expect("prepared runtime");
        let root = std::env::temp_dir().join(format!(
            "yichen-task-observation-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).expect("owned root");
        let root = root.canonicalize().expect("owned absolute root");
        let cluster = root.join("cluster");
        let credential = BootstrapCredential::from_secret("o".repeat(64)).expect("credential");
        PostgresClusterInitializer::new(&runtime, &cluster)
            .expect("initializer")
            .initialize(&credential)
            .expect("cluster");
        let mut manager =
            PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
        manager.start().expect("start owned PostgreSQL");
        let key = WorkspaceDatabaseKey::new("e".repeat(32)).expect("owned key");
        let target = DatabaseTarget::workspace(&key);
        let catalog = manager.database_catalog().expect("database catalog");
        catalog
            .ensure_workspace_database(&key)
            .expect("owned database");
        catalog
            .apply_migrations(
                &target,
                &crate::resource_migration_set().expect("original migrations"),
            )
            .expect("original resource schema");
        let mut seed = catalog.connect(&target).expect("owned seed connection");
        let ids = seed.query("INSERT INTO yichen_resource.identities (state,created_at_unix_ms,updated_at_unix_ms,revision)
            VALUES ('active',1,1,1),('active',1,1,1) RETURNING resource_id", &[]).expect("original resource IDs");
        let resource_id: i64 = ids[0].get(0);
        let other_resource: i64 = ids[1].get(0);
        seed.batch_execute("INSERT INTO yichen_resource.index_batches
            (batch_id,owner_id,status,force,prompt,resource_count,payload,created_at_unix_ms,updated_at_unix_ms)
            VALUES ('head-batch','original-owner',0,false,'fixture',1,'{}',1,2),
                ('obsolete-batch','original-owner',3,false,'fixture',1,'{}',1,999),
                ('foreign-batch','other-owner',0,false,'fixture',1,'{}',1,2);
            INSERT INTO yichen_resource.index_runs
            (run_id,batch_id,entry_id,expected_revision,status,payload,created_at_unix_ms,updated_at_unix_ms)
            VALUES ('original','head-batch','same-entry',7,0,'{}',1,2),
                ('obsolete-newer','obsolete-batch','same-entry',99,3,'{}',1,999),
                ('foreign','foreign-batch','same-entry',7,0,'{}',1,2);
            INSERT INTO yichen_resource.index_batch_controls (batch_id,state,revision,updated_at_unix_ms)
            VALUES ('head-batch',0,2,2);
            INSERT INTO yichen_resource.index_run_progress
            (run_id,batch_id,current_stage_id,current_stage_label,total_steps,completed_steps,revision,updated_at_unix_ms)
            VALUES ('original','head-batch','original.stage','Fixture',4,0,3,2);")
            .expect("original parent headers only; no provider work");
        seed.execute("INSERT INTO yichen_resource.resource_stage1_admission_heads
            (owner_id,resource_id,entry_id,batch_id,run_id,revision,created_at_unix_ms,updated_at_unix_ms)
            VALUES ('original-owner',$1,'same-entry','head-batch','original',4,1,2),
                ('other-owner',$2,'same-entry','foreign-batch','foreign',4,1,2)", &[&resource_id, &other_resource]).expect("original admission heads");
        let packages = seed.query("INSERT INTO yichen_resource.resource_stage2_package_runs
            (owner_id,resource_id,package_key,generation,revision,state,idempotency_key,frozen_route,created_at_unix_ms,updated_at_unix_ms)
            VALUES ('original-owner',$1,'fixture',3,2,'prepared','package-3','{}',1,2),
                ('original-owner',$2,'fixture',4,3,'paused','package-4','{}',1,2),
                ('other-owner',$2,'fixture',3,2,'running','foreign-package','{}',1,2)
            RETURNING package_run_id", &[&resource_id, &other_resource]).expect("original package parents");
        let package_id: i64 = packages[0].get(0);
        seed.execute("INSERT INTO yichen_resource.resource_stage3_sessions
            (session_id,owner_id,resource_id,generation,source_fence_sha256,source_payload,session_payload,state,
             operation_ordinal,revision,idempotency_key,created_at_unix_ms,updated_at_unix_ms)
            VALUES ('original','original-owner',$1,3,$3,'{}','{}','ready_for_review',0,2,'stage3-original',1,2),
                ('foreign','other-owner',$2,3,$3,'{}','{}','reading',0,2,'stage3-foreign',1,2)",
            &[&resource_id, &other_resource, &"a".repeat(64)]).expect("original Stage 3 session headers");
        seed.execute("INSERT INTO yichen_resource.resource_stage1_sessions
            (session_id,owner_id,batch_id,resource_id,generation,engine_id,stage,status,state_revision,
             root_binding_sha256,source_fence_sha256,itemization_policy_json,itemization_policy_sha256,
             field_catalog_json,field_catalog_sha256,classification_catalog_generation,scheme_revision,
             classification_definitions_json,classification_catalog_sha256,direct_prompt_catalog_json,
             prompt_catalog_sha256,review_atomicity,created_at_unix_ms,updated_at_unix_ms)
            VALUES ('current-direct','original-owner','head-batch',$1,3,'stage1_direct_v1','boundary','running',2,
                $2,$2,'{}',$2,'[]',$2,1,1,'[]',$2,'{}',$2,'whole_group',1,2),
                ('obsolete-direct','original-owner','obsolete-batch',$1,99,'stage1_direct_v1','boundary','published',7,
                $2,$2,'{}',$2,'[]',$2,1,1,'[]',$2,'{}',$2,'whole_group',1,999)",
            &[&resource_id, &"b".repeat(64)]).expect("exact direct-session generation fixtures");

        let store = PostgresResourceIdentityStore::new(
            catalog.connect(&target).expect("original foreground"),
        );
        let first = store
            .observe_task_page(&request())
            .expect("single UNION first page");
        assert_eq!(first.entries.len(), 2);
        assert_eq!(first.entries[0].task_ref, "stage1-run:original");
        assert_eq!(
            first.entries[0].generation, None,
            "an unclaimed parent cannot borrow any direct session"
        );
        assert_eq!(
            first.entries[0]
                .progress
                .as_ref()
                .expect("original progress")
                .total_units,
            Some(4)
        );
        assert_eq!(
            first.entries[1].task_ref,
            format!("stage2-package:{package_id}")
        );
        assert_eq!(first.entries[1].state.state_name(), "prepared");
        let mut second = request();
        second.after = first.next_cursor;
        let last = store.observe_task_page(&second).expect("same tuple cursor");
        assert_eq!(last.entries.len(), 2);
        assert_eq!(last.entries[0].task_ref, "stage3-session:original");
        assert!(last.entries[0].state.is_terminal());
        assert_eq!(last.entries[1].state.state_name(), "paused");
        assert!(last.next_cursor.is_none());
        let mut exact = request();
        exact.stage = Some(ResourceTaskStage::Stage1);
        exact.resource_id = Some(resource_id as u64);
        exact.task_ref = Some("stage1-run:original".to_owned());
        assert_eq!(
            store
                .observe_task_page(&exact)
                .expect("original selected parent")
                .entries
                .len(),
            1
        );
        exact.resource_id = Some(other_resource as u64);
        assert!(
            store
                .observe_task_page(&exact)
                .expect("wrong owned-resource hint is not a search")
                .entries
                .is_empty()
        );
        exact.resource_id = Some(resource_id as u64);
        exact.task_ref = Some("stage1-run:obsolete-newer".to_owned());
        assert!(
            store
                .observe_task_page(&exact)
                .expect("only the original admission head owns work")
                .entries
                .is_empty()
        );
        seed.execute(
            "UPDATE yichen_resource.index_runs SET claim_source_snapshot = jsonb_build_object(
            'resource_id',$1::bigint,'claimed_record_revision',3) WHERE run_id='original'",
            &[&resource_id],
        )
        .expect("original claim binding");
        let bound = store
            .observe_task_page(&request())
            .expect("claimed original direct session");
        assert_eq!(bound.entries[0].generation, Some(3));
        assert!(bound.entries[0].revision.contains("session:2:generation:3"));

        let mut held = store.try_client().expect("foreground lock").expect("idle");
        assert_eq!(
            store.observe_task_page(&request()),
            Err(ResourceTaskObservationError::Busy)
        );
        let started = Instant::now();
        assert_eq!(
            bounded_read(&mut held, "SELECT pg_sleep(1)", &[])
                .expect_err("one total statement deadline"),
            ResourceTaskObservationError::Busy
        );
        assert!(started.elapsed() < Duration::from_millis(600));
        assert_eq!(
            bounded_read(&mut held, "SELECT 1", &[])
                .expect("timeout rollback released transaction")
                .len(),
            1
        );
        assert_eq!(
            bounded_read(
                &mut held,
                "SELECT * FROM yichen_resource.no_task_observation_table",
                &[]
            )
            .expect_err("missing schema stays not ready"),
            ResourceTaskObservationError::NotReady
        );
        assert_eq!(
            bounded_read(&mut held, "SELECT 1", &[])
                .expect("missing schema did not poison foreground")
                .len(),
            1
        );
        let identities_before: i64 = held
            .query_one("SELECT count(*) FROM yichen_resource.identities", &[])
            .expect("before readonly refusal")
            .get(0);
        assert_eq!(bounded_read(&mut held, "INSERT INTO yichen_resource.identities (state,created_at_unix_ms,updated_at_unix_ms,revision)
            VALUES ('active',1,1,1) RETURNING resource_id", &[]).expect_err("database enforces readonly"), ResourceTaskObservationError::Unavailable);
        assert_eq!(
            held.query_one("SELECT count(*) FROM yichen_resource.identities", &[])
                .expect("readonly refusal rollback")
                .get::<_, i64>(0),
            identities_before
        );
        assert_eq!(
            held.query_one("SHOW statement_timeout", &[])
                .expect("budget reset")
                .get::<_, String>(0),
            "0"
        );
        assert_eq!(
            held.query_one("SHOW lock_timeout", &[])
                .expect("lock budget reset")
                .get::<_, String>(0),
            "0"
        );
        assert_eq!(
            held.query_one("SHOW transaction_read_only", &[])
                .expect("readonly reset")
                .get::<_, String>(0),
            "off"
        );
        drop(held);
        let mut blocked = seed.transaction().expect("owned blocking transaction");
        blocked
            .batch_execute(
                "LOCK TABLE yichen_resource.resource_stage2_package_runs IN ACCESS EXCLUSIVE MODE",
            )
            .expect("owned table lock");
        let started = Instant::now();
        assert_eq!(
            store.observe_task_page(&request()),
            Err(ResourceTaskObservationError::Busy)
        );
        assert!(started.elapsed() < Duration::from_millis(100));
        blocked.rollback().expect("release owned lock");
        assert_eq!(
            store
                .observe_task_page(&request())
                .expect("healthy after lock timeout")
                .entries
                .len(),
            2
        );
        let counts = seed.query_one("SELECT (SELECT count(*) FROM yichen_resource.catalogs) AS catalogs,
            (SELECT count(*) FROM yichen_resource.resource_control_projection_versions) AS projections", &[]).expect("no read refresh writes");
        assert_eq!(counts.get::<_, i64>("catalogs"), 0);
        assert_eq!(counts.get::<_, i64>("projections"), 0);
        let backend: i32 = store
            .try_client()
            .expect("lock")
            .expect("idle")
            .query_one("SELECT pg_backend_pid()", &[])
            .expect("owned PID")
            .get(0);
        seed.query_one("SELECT pg_terminate_backend($1)", &[&backend])
            .expect("terminate only owned observation connection");
        assert_eq!(
            store.observe_task_page(&request()),
            Err(ResourceTaskObservationError::Unavailable)
        );
        let other = PostgresResourceIdentityStore::new(
            catalog
                .connect(&target)
                .expect("other healthy original source"),
        );
        assert_eq!(
            other
                .observe_task_page(&request())
                .expect("one failed connection does not block other owners")
                .entries
                .len(),
            2
        );
        drop(other);
        drop(store);
        drop(seed);
        drop(catalog);
        manager
            .stop(StopReason::ApplicationShutdown)
            .expect("stop owned fixture");
        std::fs::remove_dir_all(&root).expect("remove owned stopped cluster");
    }
}
