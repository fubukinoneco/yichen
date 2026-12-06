use std::sync::{Mutex, MutexGuard, TryLockError};

use postgres::types::{FromSqlOwned, ToSql};
use postgres::{Client, IsolationLevel, Row, Transaction};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    PageRequest, PlanningArchiveFilter, PlanningArchiveRequest, PlanningCalendarListRequest,
    PlanningDateRange, PlanningEventCreateRequest, PlanningEventUpdateRequest,
    PlanningInspectRequest, PlanningInspectResult, PlanningItem, PlanningItemGetRequest,
    PlanningItemGetResult, PlanningItemDeleteRequest, PlanningItemKind, PlanningItemSummary, PlanningItemsListRequest,
    PlanningListFilters, PlanningListResult, PlanningMutationResult, PlanningOperationGetRequest,
    PlanningOperationGetResult, PlanningOperationReceipt,
    PlanningTaskProgress, PlanningRestoreRequest, PlanningSchedule,
    PlanningTaskCompleteRequest, PlanningTaskCreateRequest,
    PlanningTaskStatus, PlanningTaskUpdateRequest,
};
use yichen_postgres_runtime::{MigrationDefinition, MigrationModuleId, MigrationSet};

use crate::calendar::{CalendarProjection, projection, resolve_range, validate_item};
use crate::mutation::Mutation;
use crate::{PlanningError, PlanningErrorKind};

const MIGRATION_SQL: &str = include_str!("migrations/0001.sql");
const RECURRENCE_MIGRATION_SQL: &str = include_str!("migrations/0002_recurrence_reminders.sql");
const FINANCE_MIGRATION_SQL: &str = include_str!("migrations/0003_finance.sql");
const REMOVE_REMINDERS_MIGRATION_SQL: &str = include_str!("migrations/0004_remove_reminders.sql");
const TASK_TREE_MIGRATION_SQL: &str = include_str!("migrations/0005_calendar_task_tree.sql");
const MANUAL_REVIEW_MIGRATION_SQL: &str = include_str!("migrations/0006_manual_review.sql");
const LEGACY_TASK_PROJECTION_MIGRATION_SQL: &str = include_str!("migrations/0007_task_projection.sql");
const TASK_PROJECTION_MIGRATION_SQL: &str = include_str!("migrations/0007_task_projection_indexed.sql");
pub(crate) const ITEM_FIELDS: &str =
    "item_id, kind, title, body, notes, schedule, task_status, parent_task_id, task_date,
 completed_at_unix_ms, archived_at_unix_ms, created_at_unix_ms,
 updated_at_unix_ms, revision, schedule_start_date, schedule_end_date, schedule_start_ms,
 schedule_end_ms, sort_value";
const SUMMARY_FIELDS: &str =
    "item_id, kind, title, left(body,160) AS body, left(notes, 160) AS notes, schedule, task_status,
 parent_task_id, task_date, completed_at_unix_ms, archived_at_unix_ms,
 created_at_unix_ms, updated_at_unix_ms, revision, schedule_start_date, schedule_end_date,
 schedule_start_ms, schedule_end_ms, sort_value";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanningScope {
    workspace_id: String,
}

impl PlanningScope {
    // This value carries storage ownership, not authorization. The framework authenticates it.
    pub fn new(workspace_id: impl Into<String>) -> Result<Self, PlanningError> {
        let workspace_id = workspace_id.into();
        if workspace_id.is_empty()
            || workspace_id.len() > 128
            || !workspace_id.is_ascii()
            || workspace_id
                .chars()
                .any(|value| value.is_whitespace() || value.is_control())
        {
            return Err(PlanningError::invalid("workspace_id"));
        }
        Ok(Self { workspace_id })
    }

    #[must_use]
    pub fn workspace_id(&self) -> &str {
        &self.workspace_id
    }
}

pub fn planning_migration_set() -> Result<MigrationSet, PlanningError> {
    let invalid = |_| PlanningError::new(PlanningErrorKind::StorageIntegrity);
    MigrationSet::new(
        MigrationModuleId::new("yichen.planning").map_err(invalid)?,
        vec![
            MigrationDefinition::new(1, MIGRATION_SQL).map_err(invalid)?,
            MigrationDefinition::new(2, RECURRENCE_MIGRATION_SQL).map_err(invalid)?,
            MigrationDefinition::new(3, FINANCE_MIGRATION_SQL).map_err(invalid)?,
            MigrationDefinition::new(4, REMOVE_REMINDERS_MIGRATION_SQL).map_err(invalid)?,
            MigrationDefinition::new(5, TASK_TREE_MIGRATION_SQL).map_err(invalid)?,
            MigrationDefinition::new(6, MANUAL_REVIEW_MIGRATION_SQL).map_err(invalid)?,
            MigrationDefinition::new(7, TASK_PROJECTION_MIGRATION_SQL).map_err(invalid)?,
        ],
    )
    .and_then(|set| set.with_compatible_applied_definitions(vec![
        MigrationDefinition::new(7, LEGACY_TASK_PROJECTION_MIGRATION_SQL)?,
    ]))
    .map_err(invalid)
}

pub struct PostgresPlanningService {
    client: Mutex<Client>,
}

impl PostgresPlanningService {
    #[must_use]
    pub fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
        }
    }

    pub fn create_event(
        &self,
        scope: &PlanningScope,
        now_unix_ms: u64,
        request: PlanningEventCreateRequest,
    ) -> Result<PlanningMutationResult, PlanningError> {
        self.mutate(scope, now_unix_ms, Mutation::EventCreate(request))
    }
    pub fn update_event(
        &self,
        scope: &PlanningScope,
        now_unix_ms: u64,
        request: PlanningEventUpdateRequest,
    ) -> Result<PlanningMutationResult, PlanningError> {
        self.mutate(scope, now_unix_ms, Mutation::EventUpdate(request))
    }
    pub fn create_task(
        &self,
        scope: &PlanningScope,
        now_unix_ms: u64,
        request: PlanningTaskCreateRequest,
    ) -> Result<PlanningMutationResult, PlanningError> {
        self.mutate(scope, now_unix_ms, Mutation::TaskCreate(request))
    }
    pub fn update_task(
        &self,
        scope: &PlanningScope,
        now_unix_ms: u64,
        request: PlanningTaskUpdateRequest,
    ) -> Result<PlanningMutationResult, PlanningError> {
        self.mutate(scope, now_unix_ms, Mutation::TaskUpdate(request))
    }
    pub fn complete_task(
        &self,
        scope: &PlanningScope,
        now_unix_ms: u64,
        request: PlanningTaskCompleteRequest,
    ) -> Result<PlanningMutationResult, PlanningError> {
        self.mutate(scope, now_unix_ms, Mutation::TaskComplete(request))
    }
    pub fn archive(
        &self,
        scope: &PlanningScope,
        now_unix_ms: u64,
        request: PlanningArchiveRequest,
    ) -> Result<PlanningMutationResult, PlanningError> {
        self.mutate(scope, now_unix_ms, Mutation::ItemArchive(request))
    }
    pub fn restore(
        &self,
        scope: &PlanningScope,
        now_unix_ms: u64,
        request: PlanningRestoreRequest,
    ) -> Result<PlanningMutationResult, PlanningError> {
        self.mutate(scope, now_unix_ms, Mutation::ItemRestore(request))
    }

    pub fn delete_item(
        &self,
        scope: &PlanningScope,
        now_unix_ms: u64,
        request: PlanningItemDeleteRequest,
    ) -> Result<PlanningMutationResult, PlanningError> {
        self.mutate(scope, now_unix_ms, Mutation::ItemDelete(request))
    }

    pub fn get(
        &self,
        scope: &PlanningScope,
        request: PlanningItemGetRequest,
    ) -> Result<PlanningItemGetResult, PlanningError> {
        request.validate()?;
        let mut client = self.client()?;
        let mut transaction = read_transaction(&mut client)?;
        let change_cursor = change_cursor(&mut transaction, scope)?;
        let row = transaction.query_opt(&format!("SELECT {ITEM_FIELDS} FROM yichen_planning.items WHERE scope_id = $1 AND item_id = $2"),
            &[&scope.workspace_id, &request.item_id]).map_err(storage)?
            .ok_or_else(|| PlanningError::new(PlanningErrorKind::NotFound))?;
        let mut item = row_item(&row)?;
        let task_progress = crate::task_tree::decorate_items(
            &mut transaction, scope, std::slice::from_mut(&mut item),
        )?.pop();
        transaction.commit().map_err(storage)?;
        Ok(PlanningItemGetResult {
            item,
            task_progress,
            change_cursor,
        })
    }

    pub fn list_calendar(
        &self,
        scope: &PlanningScope,
        request: PlanningCalendarListRequest,
    ) -> Result<PlanningListResult, PlanningError> {
        request.validate()?;
        resolve_range(&request.range)?;
        self.list(scope, Some(&request.range), &request.page, &request.filters)
    }

    pub fn list_items(
        &self,
        scope: &PlanningScope,
        request: PlanningItemsListRequest,
    ) -> Result<PlanningListResult, PlanningError> {
        request.validate()?;
        self.list(scope, None, &request.page, &request.filters)
    }

    pub fn inspect(
        &self,
        scope: &PlanningScope,
        request: PlanningInspectRequest,
    ) -> Result<PlanningInspectResult, PlanningError> {
        request.validate()?;
        resolve_range(&request.range)?;
        let page = PageRequest {
            cursor: None,
            limit: request.limit,
        };
        let mut client = self.client()?;
        let mut transaction = read_transaction(&mut client)?;
        let change_cursor = change_cursor(&mut transaction, scope)?;
        let calendar = list_transaction(
            &mut transaction,
            scope,
            Some(&request.range),
            &page,
            &PlanningListFilters::default(),
            change_cursor,
        )?;
        let tasks = list_transaction(
            &mut transaction,
            scope,
            None,
            &page,
            &PlanningListFilters {
                kinds: vec![PlanningItemKind::Task],
                roots_only: true,
                ..PlanningListFilters::default()
            },
            change_cursor,
        )?;
        transaction.commit().map_err(storage)?;
        Ok(PlanningInspectResult {
            range: request.range,
            calendar,
            tasks,
            change_cursor,
        })
    }

    pub fn operation(
        &self,
        scope: &PlanningScope,
        request: PlanningOperationGetRequest,
    ) -> Result<PlanningOperationGetResult, PlanningError> {
        request.validate()?;
        let mut client = self.client()?;
        let row = client.query_opt("SELECT receipt FROM yichen_planning.operations WHERE scope_id = $1 AND mutation_id = $2",
            &[&scope.workspace_id, &request.mutation_id]).map_err(storage)?;
        let receipt = row
            .as_ref()
            .filter(|row| {
                field::<serde_json::Value>(row, "receipt")
                    .is_ok_and(|value| value.get("item").is_some())
            })
            .map(receipt_from_row)
            .transpose()?;
        if receipt
            .as_ref()
            .is_some_and(|value| value.mutation_id != request.mutation_id)
        {
            return Err(integrity());
        }
        Ok(PlanningOperationGetResult { receipt })
    }

    fn list(
        &self,
        scope: &PlanningScope,
        range: Option<&PlanningDateRange>,
        page: &PageRequest,
        filters: &PlanningListFilters,
    ) -> Result<PlanningListResult, PlanningError> {
        let mut client = self.client()?;
        let mut transaction = read_transaction(&mut client)?;
        let change_cursor = change_cursor(&mut transaction, scope)?;
        let result =
            list_transaction(&mut transaction, scope, range, page, filters, change_cursor)?;
        transaction.commit().map_err(storage)?;
        Ok(result)
    }

    fn mutate(
        &self,
        scope: &PlanningScope,
        now: u64,
        mutation: Mutation,
    ) -> Result<PlanningMutationResult, PlanningError> {
        mutation.validate()?;
        if now == 0 || now > i64::MAX as u64 {
            return Err(PlanningError::invalid("now_unix_ms"));
        }
        let request_hash = hash_json(&mutation)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        // One scope row serializes CAS and dedup across independent connections, not all workspaces.
        transaction.execute("INSERT INTO yichen_planning.scope_state (scope_id, change_cursor) VALUES ($1, 0) ON CONFLICT DO NOTHING", &[&scope.workspace_id]).map_err(storage)?;
        let cursor_row = transaction.query_one("SELECT change_cursor FROM yichen_planning.scope_state WHERE scope_id = $1 FOR UPDATE", &[&scope.workspace_id]).map_err(storage)?;
        let cursor: i64 = field(&cursor_row, "change_cursor")?;
        let replay = transaction.query_opt("SELECT request_hash, receipt FROM yichen_planning.operations WHERE scope_id = $1 AND mutation_id = $2", &[&scope.workspace_id, &mutation.id()]).map_err(storage)?;
        if let Some(row) = replay {
            let stored_hash: Vec<u8> = field(&row, "request_hash")?;
            if stored_hash != request_hash {
                return Err(PlanningError::new(PlanningErrorKind::MutationConflict));
            }
            let receipt = receipt_from_row(&row)?;
            if receipt.mutation_id != mutation.id() || receipt.action != mutation.action() {
                return Err(integrity());
            }
            transaction.commit().map_err(storage)?;
            return Ok(PlanningMutationResult {
                receipt,
                replayed: true,
            });
        }
        crate::task_tree::ensure_projection_clean(&mut transaction, scope)?;
        let mut current = mutation.precondition().map(|precondition| {
            transaction.query_opt(&format!("SELECT {ITEM_FIELDS} FROM yichen_planning.items WHERE scope_id = $1 AND item_id = $2"), &[&scope.workspace_id, &precondition.target_id])
                .map_err(storage)?.as_ref().map(row_item).transpose()
        }).transpose()?.flatten();
        if let Some(item) = &mut current {
            crate::task_tree::set_task_flags(&mut transaction, scope, item)?;
        }
        let previous_rollup = current.as_ref().filter(|item| item.kind == PlanningItemKind::Task)
            .map(|item| crate::task_tree::task_rollup(&mut transaction,scope,&item.item_id)).transpose()?;
        let item = mutation.apply(now, current.as_ref())?;
        let mut item = item;
        if matches!(mutation, Mutation::ItemDelete(_)) {
            crate::task_tree::decorate_items(&mut transaction, scope, std::slice::from_mut(&mut item))?;
            delete_archived_branch(&mut transaction, scope, &item)?;
        } else {
            write_item_with_recurrence(&mut transaction, scope, &item, current.as_ref())?;
        }
        if item.kind == PlanningItemKind::Task {
            crate::task_tree::synchronize_task_change(&mut transaction, scope, previous_rollup.as_ref(),
                (!matches!(mutation, Mutation::ItemDelete(_))).then_some(&item), now)?;
        }
        if !matches!(mutation, Mutation::ItemDelete(_)) {
            crate::task_tree::decorate_items(&mut transaction, scope, std::slice::from_mut(&mut item))?;
        }
        let next_cursor = cursor
            .checked_add(1)
            .filter(|value| *value > 0)
            .ok_or_else(integrity)?;
        transaction
            .execute(
                "UPDATE yichen_planning.scope_state SET change_cursor = $2 WHERE scope_id = $1",
                &[&scope.workspace_id, &next_cursor],
            )
            .map_err(storage)?;
        let receipt = PlanningOperationReceipt {
            mutation_id: mutation.id().into(),
            action: mutation.action(),
            committed_at_unix_ms: now.max(item.updated_at_unix_ms),
            item,
            change_cursor: positive(next_cursor)?,
        };
        let receipt_json = serde_json::to_value(&receipt).map_err(|_| integrity())?;
        transaction.execute("INSERT INTO yichen_planning.operations (scope_id, mutation_id, request_hash, receipt) VALUES ($1, $2, $3, $4)", &[&scope.workspace_id, &mutation.id(), &request_hash, &receipt_json]).map_err(storage)?;
        transaction
            .commit()
            .map_err(|_| PlanningError::new(PlanningErrorKind::EffectUncertain))?;
        Ok(PlanningMutationResult {
            receipt,
            replayed: false,
        })
    }

    pub(crate) fn client(&self) -> Result<MutexGuard<'_, Client>, PlanningError> {
        self.client
            .lock()
            .map_err(|_| PlanningError::new(PlanningErrorKind::StorageUnavailable))
    }
    pub(crate) fn try_client(&self) -> Result<Option<MutexGuard<'_, Client>>, PlanningError> {
        match self.client.try_lock() {
            Ok(client) => Ok(Some(client)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Poisoned(_)) => Err(PlanningError::new(PlanningErrorKind::StorageUnavailable)),
        }
    }
}

pub(crate) fn write_item(
    transaction: &mut Transaction<'_>,
    scope: &PlanningScope,
    item: &PlanningItem,
    previous_revision: Option<u64>,
) -> Result<(), PlanningError> {
    let projected = projection(item)?;
    let kind = kind_name(item.kind);
    let schedule = item
        .schedule
        .as_ref()
        .map(serde_json::to_value)
        .transpose()
        .map_err(|_| integrity())?;
    let status = item.task_status.map(status_name);
    let completed = item.completed_at_unix_ms.map(signed).transpose()?;
    let archived = item.archived_at_unix_ms.map(signed).transpose()?;
    let created = signed(item.created_at_unix_ms)?;
    let updated = signed(item.updated_at_unix_ms)?;
    let revision = signed(item.revision)?;
    let params: [&(dyn ToSql + Sync); 20] = [
        &scope.workspace_id,
        &item.item_id,
        &kind,
        &item.title,
        &item.notes,
        &schedule,
        &status,
        &item.parent_task_id,
        &item.task_date,
        &completed,
        &archived,
        &created,
        &updated,
        &revision,
        &projected.start_date,
        &projected.end_date,
        &projected.start_ms,
        &projected.end_ms,
        &projected.sort_value,
        &item.body,
    ];
    let count = if let Some(previous) = previous_revision {
        let previous = signed(previous)?;
        let mut params = params.to_vec();
        params.push(&previous);
        transaction
            .execute(
                "UPDATE yichen_planning.items SET kind=$3, title=$4, notes=$5, schedule=$6,
            task_status=$7, parent_task_id=$8, task_date=$9,
            completed_at_unix_ms=$10, archived_at_unix_ms=$11, created_at_unix_ms=$12,
            updated_at_unix_ms=$13, revision=$14, schedule_start_date=$15, schedule_end_date=$16,
            schedule_start_ms=$17, schedule_end_ms=$18, sort_value=$19, body=$20
            WHERE scope_id=$1 AND item_id=$2 AND revision=$21",
                &params,
            )
            .map_err(storage)?
    } else {
        transaction
            .execute(
                "INSERT INTO yichen_planning.items (scope_id, item_id, kind, title, notes,
            schedule, task_status, parent_task_id, task_date, completed_at_unix_ms,
            archived_at_unix_ms, created_at_unix_ms, updated_at_unix_ms, revision,
            schedule_start_date, schedule_end_date, schedule_start_ms, schedule_end_ms, sort_value, body)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20)",
                &params,
            )
            .map_err(storage)?
    };
    if count != 1 {
        return Err(integrity());
    }
    Ok(())
}

fn delete_archived_branch(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
    item: &PlanningItem,
) -> Result<(), PlanningError> {
    if !item.effectively_archived {
        return Err(PlanningError::new(PlanningErrorKind::ItemNotArchived));
    }
    if item.kind == PlanningItemKind::Event {
        tx.execute("DELETE FROM yichen_planning.occurrences o USING yichen_planning.recurrence_series s
            WHERE o.scope_id=$1 AND s.scope_id=o.scope_id AND s.series_id=o.series_id AND s.item_id=$2",
            &[&scope.workspace_id(), &item.item_id]).map_err(storage)?;
        tx.execute("DELETE FROM yichen_planning.recurrence_segments g USING yichen_planning.recurrence_series s
            WHERE g.scope_id=$1 AND s.scope_id=g.scope_id AND s.series_id=g.series_id AND s.item_id=$2",
            &[&scope.workspace_id(), &item.item_id]).map_err(storage)?;
        tx.execute("DELETE FROM yichen_planning.recurrence_series WHERE scope_id=$1 AND item_id=$2",
            &[&scope.workspace_id(), &item.item_id]).map_err(storage)?;
    }
    let deleted = tx.execute("WITH RECURSIVE branch AS (
        SELECT item_id FROM yichen_planning.items WHERE scope_id=$1 AND item_id=$2
        UNION ALL SELECT c.item_id FROM yichen_planning.items c JOIN branch p ON c.parent_task_id=p.item_id
        WHERE c.scope_id=$1 AND c.kind='task'
    ) DELETE FROM yichen_planning.items WHERE scope_id=$1 AND item_id IN (SELECT item_id FROM branch)",
        &[&scope.workspace_id(), &item.item_id]).map_err(storage)?;
    if deleted == 0 { return Err(integrity()); }
    Ok(())
}

pub(crate) fn write_item_with_recurrence(
    transaction: &mut Transaction<'_>,
    scope: &PlanningScope,
    item: &PlanningItem,
    current: Option<&PlanningItem>,
) -> Result<(), PlanningError> {
    crate::task_tree::validate_task_write(transaction, scope, item, current)?;
    crate::recurrence::synchronize_item_recurrence(transaction, scope, current, item)?;
    write_item(
        transaction,
        scope,
        item,
        current.map(|value| value.revision),
    )
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadCursor {
    version: u8,
    change_cursor: u64,
    query_hash: Vec<u8>,
    sort_value: i64,
    item_id: String,
}

fn list_transaction(
    transaction: &mut Transaction<'_>,
    scope: &PlanningScope,
    range: Option<&PlanningDateRange>,
    page: &PageRequest,
    filters: &PlanningListFilters,
    change_cursor: u64,
) -> Result<PlanningListResult, PlanningError> {
    crate::task_tree::ensure_projection_clean(transaction, scope)?;
    let query_hash = hash_json(&(&scope.workspace_id, range, filters))?;
    let cursor = page
        .cursor
        .as_deref()
        .map(|value| {
            serde_json::from_str::<ReadCursor>(value)
                .map_err(|_| PlanningError::invalid("page.cursor"))
        })
        .transpose()?;
    if let Some(cursor) = &cursor {
        if cursor.version != 1
            || cursor.query_hash != query_hash
            || cursor.item_id.is_empty()
            || cursor.item_id.len() > 128
        {
            return Err(PlanningError::invalid("page.cursor"));
        }
        if cursor.change_cursor != change_cursor {
            return Err(PlanningError::new(PlanningErrorKind::CursorExpired));
        }
    }
    let resolved = range.map(resolve_range).transpose()?;
    let start_date = range.map(|range| &range.start_date);
    let end_date = range.map(|range| &range.end_date);
    let start_ms = resolved.as_ref().map(|value| value.start_ms);
    let end_ms = resolved.as_ref().map(|value| value.end_ms);
    let kinds = filters
        .kinds
        .iter()
        .copied()
        .map(kind_name)
        .collect::<Vec<_>>();
    let statuses = filters
        .task_statuses
        .iter()
        .copied()
        .map(status_name)
        .collect::<Vec<_>>();
    let archived = match filters.archive {
        PlanningArchiveFilter::Active => Some(false),
        PlanningArchiveFilter::Archived => Some(true),
        PlanningArchiveFilter::All => None,
    };
    let after_sort = cursor.as_ref().map(|value| value.sort_value);
    let after_id = cursor.as_ref().map(|value| &value.item_id);
    let limit = i64::from(page.limit) + 1;
    let tree_ctes = crate::task_tree::TASK_TREE_CTES;
    let parent_predicate = if filters.parent_task_id.is_some() { "AND i.kind='task'" } else { "" };
    let query = format!(
        "{tree_ctes} SELECT {SUMMARY_FIELDS}, p.task_has_children, p.effectively_archived,
        p.derived_task_status, p.derived_completed_at_unix_ms,
        p.total_leaf_tasks, p.completed_leaf_tasks, v.tree_valid
        FROM yichen_planning.items i LEFT JOIN task_projection p ON p.task_id=i.item_id
        CROSS JOIN tree_integrity v
        WHERE scope_id=$1 AND (cardinality($2::text[])=0 OR kind=ANY($2))
        {parent_predicate}
        AND (cardinality($3::text[])=0 OR kind <> 'task' OR p.derived_task_status=ANY($3))
        AND ($4::boolean IS NULL OR COALESCE(p.effectively_archived,archived_at_unix_ms IS NOT NULL)=$4)
        AND ($5::text IS NULL OR parent_task_id=$5)
        AND (NOT $6 OR (kind='task' AND parent_task_id IS NULL))
        AND (NOT $7 OR (kind='task' AND task_date IS NULL))
        AND ($8::text IS NULL OR (schedule_start_date < $9 AND schedule_end_date > $8)
            OR (schedule_start_ms < $11 AND schedule_end_ms > $10)
            OR (task_date >= $8 AND task_date < $9))
        AND ($12::bigint IS NULL OR (sort_value,item_id) > ($12,$13::text))
        ORDER BY sort_value ASC, item_id ASC LIMIT $14"
    );
    let mut rows = transaction
        .query(
            &query,
            &[
                &scope.workspace_id,
                &kinds,
                &statuses,
                &archived,
                &filters.parent_task_id,
                &filters.roots_only,
                &filters.undated_only,
                &start_date,
                &end_date,
                &start_ms,
                &end_ms,
                &after_sort,
                &after_id,
                &limit,
            ],
        )
        .map_err(storage)?;
    let more = rows.len() > page.limit as usize;
    if more {
        rows.pop();
    }
    let mut items = Vec::with_capacity(rows.len());
    let mut task_progress = Vec::new();
    for row in &rows {
        if !field::<bool>(row, "tree_valid")? { return Err(integrity()); }
        let mut item = row_item(row)?;
        if item.kind == PlanningItemKind::Task {
            item.task_has_children = field(row, "task_has_children")?;
            item.effectively_archived = field(row, "effectively_archived")?;
            item.task_status = Some(match field::<String>(row, "derived_task_status")?.as_str() {
                "todo" => PlanningTaskStatus::Todo,
                "in_progress" => PlanningTaskStatus::InProgress,
                "completed" => PlanningTaskStatus::Completed,
                _ => return Err(integrity()),
            });
            item.completed_at_unix_ms = field::<Option<i64>>(row, "derived_completed_at_unix_ms")?
                .map(positive).transpose()?;
            let total_leaf_tasks = nonnegative(field(row, "total_leaf_tasks")?)?;
            let completed_leaf_tasks = nonnegative(field(row, "completed_leaf_tasks")?)?;
            if completed_leaf_tasks > total_leaf_tasks { return Err(integrity()); }
            task_progress.push(PlanningTaskProgress {
                task_id: item.item_id.clone(), total_leaf_tasks, completed_leaf_tasks,
            });
        }
        items.push(item);
    }
    let next_cursor = if more {
        let last = items.last().ok_or_else(integrity)?;
        Some(
            serde_json::to_string(&ReadCursor {
                version: 1,
                change_cursor,
                query_hash,
                sort_value: projection(last)?.sort_value,
                item_id: last.item_id.clone(),
            })
            .map_err(|_| integrity())?,
        )
    } else {
        None
    };
    Ok(PlanningListResult {
        items: items.into_iter().map(summary).collect(),
        next_cursor,
        task_progress,
        change_cursor,
    })
}


pub(crate) fn read_transaction(client: &mut Client) -> Result<Transaction<'_>, PlanningError> {
    client
        .build_transaction()
        .read_only(true)
        .isolation_level(IsolationLevel::RepeatableRead)
        .start()
        .map_err(storage)
}
pub(crate) fn change_cursor(
    transaction: &mut Transaction<'_>,
    scope: &PlanningScope,
) -> Result<u64, PlanningError> {
    transaction
        .query_opt(
            "SELECT change_cursor FROM yichen_planning.scope_state WHERE scope_id=$1",
            &[&scope.workspace_id],
        )
        .map_err(storage)?
        .as_ref()
        .map(|row| nonnegative(field(row, "change_cursor")?))
        .transpose()
        .map(|value| value.unwrap_or(0))
}
fn receipt_from_row(row: &Row) -> Result<PlanningOperationReceipt, PlanningError> {
    let receipt: PlanningOperationReceipt =
        serde_json::from_value(field(row, "receipt")?).map_err(|_| integrity())?;
    validate_item(&receipt.item).map_err(|_| integrity())?;
    PlanningOperationGetRequest {
        mutation_id: receipt.mutation_id.clone(),
    }
    .validate()
    .map_err(|_| integrity())?;
    if receipt.change_cursor == 0
        || receipt.change_cursor > i64::MAX as u64
        || receipt.committed_at_unix_ms > i64::MAX as u64
        || if receipt.action == yichen_contracts::PlanningMutationAction::ItemDelete {
            receipt.committed_at_unix_ms < receipt.item.updated_at_unix_ms
        } else {
            receipt.committed_at_unix_ms != receipt.item.updated_at_unix_ms
        }
    {
        return Err(integrity());
    }
    Ok(receipt)
}
pub(crate) fn row_item(row: &Row) -> Result<PlanningItem, PlanningError> {
    let kind = match field::<String>(row, "kind")?.as_str() {
        "event" => PlanningItemKind::Event,
        "task" => PlanningItemKind::Task,
        _ => return Err(integrity()),
    };
    let status = field::<Option<String>>(row, "task_status")?
        .as_deref()
        .map(|value| match value {
            "todo" => Ok(PlanningTaskStatus::Todo),
            "in_progress" => Ok(PlanningTaskStatus::InProgress),
            "completed" => Ok(PlanningTaskStatus::Completed),
            _ => Err(integrity()),
        })
        .transpose()?;
    let schedule = field::<Option<serde_json::Value>>(row, "schedule")?
        .map(serde_json::from_value::<PlanningSchedule>)
        .transpose()
        .map_err(|_| integrity())?;
    let item = PlanningItem {
        item_id: field(row, "item_id")?,
        kind,
        title: field(row, "title")?,
        body: field(row, "body")?,
        notes: field(row, "notes")?,
        schedule,
        task_status: status,
        parent_task_id: field(row, "parent_task_id")?,
        task_date: field(row, "task_date")?,
        task_has_children: false,
        effectively_archived: field::<Option<i64>>(row, "archived_at_unix_ms")?.is_some(),
        completed_at_unix_ms: field::<Option<i64>>(row, "completed_at_unix_ms")?
            .map(positive)
            .transpose()?,
        archived_at_unix_ms: field::<Option<i64>>(row, "archived_at_unix_ms")?
            .map(positive)
            .transpose()?,
        created_at_unix_ms: positive(field(row, "created_at_unix_ms")?)?,
        updated_at_unix_ms: positive(field(row, "updated_at_unix_ms")?)?,
        revision: positive(field(row, "revision")?)?,
    };
    validate_item(&item).map_err(|_| integrity())?;
    let expected = CalendarProjection {
        start_date: field(row, "schedule_start_date")?,
        end_date: field(row, "schedule_end_date")?,
        start_ms: field(row, "schedule_start_ms")?,
        end_ms: field(row, "schedule_end_ms")?,
        sort_value: field(row, "sort_value")?,
    };
    if projection(&item).map_err(|_| integrity())? != expected {
        return Err(integrity());
    }
    Ok(item)
}
fn summary(item: PlanningItem) -> PlanningItemSummary {
    PlanningItemSummary {
        item_id: item.item_id,
        kind: item.kind,
        title: item.title,
        body_preview: item.body,
        notes_preview: item.notes,
        schedule: item.schedule,
        task_status: item.task_status,
        parent_task_id: item.parent_task_id,
        task_date: item.task_date,
        task_has_children: item.task_has_children,
        effectively_archived: item.effectively_archived,
        completed_at_unix_ms: item.completed_at_unix_ms,
        archived_at_unix_ms: item.archived_at_unix_ms,
        updated_at_unix_ms: item.updated_at_unix_ms,
        revision: item.revision,
    }
}
fn kind_name(kind: PlanningItemKind) -> &'static str {
    match kind {
        PlanningItemKind::Event => "event",
        PlanningItemKind::Task => "task",
    }
}
fn status_name(status: PlanningTaskStatus) -> &'static str {
    match status {
        PlanningTaskStatus::Todo => "todo",
        PlanningTaskStatus::InProgress => "in_progress",
        PlanningTaskStatus::Completed => "completed",
    }
}
pub(crate) fn field<T: FromSqlOwned>(row: &Row, name: &str) -> Result<T, PlanningError> {
    row.try_get(name).map_err(|_| integrity())
}
pub(crate) fn hash_json(value: &impl Serialize) -> Result<Vec<u8>, PlanningError> {
    Ok(Sha256::digest(serde_json::to_vec(value).map_err(|_| integrity())?).to_vec())
}
pub(crate) fn signed(value: u64) -> Result<i64, PlanningError> {
    i64::try_from(value).map_err(|_| integrity())
}
pub(crate) fn nonnegative(value: i64) -> Result<u64, PlanningError> {
    u64::try_from(value).map_err(|_| integrity())
}
pub(crate) fn positive(value: i64) -> Result<u64, PlanningError> {
    let value = nonnegative(value)?;
    if value == 0 {
        Err(integrity())
    } else {
        Ok(value)
    }
}
pub(crate) fn integrity() -> PlanningError {
    PlanningError::new(PlanningErrorKind::StorageIntegrity)
}
pub(crate) fn storage(error: postgres::Error) -> PlanningError {
    eprintln!("YICHEN-PLANNING-STORAGE-FAILED sqlstate={}",
        error.code().map_or("unavailable", |code| code.code()));
    PlanningError::new(PlanningErrorKind::StorageUnavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn module_owns_its_migration_and_scope_is_not_a_wire_identity() {
        assert!(planning_migration_set().is_ok());
        assert!(PlanningScope::new("workspace-1").is_ok());
        assert!(PlanningScope::new("workspace\0other").is_err());
        assert!(MIGRATION_SQL.contains("yichen_planning.operations"));
        assert!(!MIGRATION_SQL.contains("yichen_journal"));
    }
    #[test]
    fn task_tree_read_migration_binding_has_one_immutable_legacy_v7_and_distinct_indexed_definition() {
        let set = planning_migration_set().expect("production planning migration set");
        let current = MigrationSet::new(set.module().clone(), set.migrations().to_vec()).unwrap();
        let legacy = MigrationDefinition::new(7, LEGACY_TASK_PROJECTION_MIGRATION_SQL).unwrap();
        let expected = current.clone().with_compatible_applied_definitions(vec![
            legacy.clone(),
        ]).unwrap();
        assert_eq!(set, expected, "one explicit legacy-v7 declaration, no production hook or execution override");
        assert_ne!(set, current, "the legacy declaration must belong to the actual production set");
        for (index, sql) in [MIGRATION_SQL, RECURRENCE_MIGRATION_SQL, FINANCE_MIGRATION_SQL,
            REMOVE_REMINDERS_MIGRATION_SQL, TASK_TREE_MIGRATION_SQL, MANUAL_REVIEW_MIGRATION_SQL,
            TASK_PROJECTION_MIGRATION_SQL].into_iter().enumerate()
        {
            assert_eq!(set.migrations()[index], MigrationDefinition::new(index as u32 + 1, sql).unwrap());
        }
        assert_eq!(set.migrations().len(), 7);
        assert_eq!(legacy.checksum(), "46ea3cb5e91d2e22f997f407e23628e71dabd00c4530b851d618bac7f14c09bd");
        assert_eq!(LEGACY_TASK_PROJECTION_MIGRATION_SQL.len(), 8438);
        assert_eq!(set.compatible_applied_definitions(), [legacy.clone()]);
        assert_ne!(set.migrations()[6].checksum(), legacy.checksum());
        println!("planning_v7_actual_execution_checksum={}", set.migrations()[6].checksum());
        println!("planning_v7_accepted_legacy_checksum={}", legacy.checksum());
    }
    #[test]
    fn task_tree_read_indexed_revision_keeps_original_persistent_schema_clock_and_guard_text() {
        let legacy_start = LEGACY_TASK_PROJECTION_MIGRATION_SQL.find("WITH RECURSIVE nodes AS (").unwrap();
        let current_start = TASK_PROJECTION_MIGRATION_SQL.find("-- The preceding non-concurrent index").unwrap();
        assert_eq!(&LEGACY_TASK_PROJECTION_MIGRATION_SQL[..legacy_start], &TASK_PROJECTION_MIGRATION_SQL[..current_start]);
        let clock = "-- Existing v6 clocks and operation receipts are immutable during this migration.";
        let legacy_end = LEGACY_TASK_PROJECTION_MIGRATION_SQL.find(clock).unwrap();
        let current_end = TASK_PROJECTION_MIGRATION_SQL.find(clock).unwrap();
        assert_eq!(&LEGACY_TASK_PROJECTION_MIGRATION_SQL[legacy_end..], &TASK_PROJECTION_MIGRATION_SQL[current_end..]);
        assert!(TASK_PROJECTION_MIGRATION_SQL.find("CREATE INDEX planning_items_parent_sort").unwrap()
            < TASK_PROJECTION_MIGRATION_SQL.find("INSERT INTO pg_temp.yichen_planning_v7_nodes").unwrap());
    }
    #[test]
    fn task_tree_read_indexed_revision_uses_fresh_narrow_helpers_and_key_only_reverse_cursor() {
        let start = TASK_PROJECTION_MIGRATION_SQL.find("-- The preceding non-concurrent index").unwrap();
        let end = TASK_PROJECTION_MIGRATION_SQL.find("-- Existing v6 clocks and operation receipts").unwrap();
        let backfill = &TASK_PROJECTION_MIGRATION_SQL[start..end];
        assert_eq!(backfill.matches("ON COMMIT DROP").count(), 2);
        assert!(backfill.contains("PRIMARY KEY(scope_id,item_id)") && backfill.contains("UNIQUE(scope_id,item_id)"));
        assert!(!backfill.contains("IF NOT EXISTS") && !backfill.contains("ON CONFLICT"));
        assert!(!backfill.contains("WITH RECURSIVE") && !backfill.contains("ARRAY[") && !backfill.contains("ANALYZE"));
        assert!(backfill.contains("entry.depth=5000") && backfill.contains("IF visited<>expected"));
        let keys = backfill.find("FOR entry IN SELECT q.scope_id,q.item_id").unwrap();
        let fresh = backfill.find("SELECT n.* INTO current_node").unwrap();
        assert!(keys < fresh);
        assert!(backfill.contains("entry.effectively_archived OR c.archived"));
        assert!(backfill.contains("ELSIF current_node.child_count=0"));
    }
    #[test]
    fn action_and_request_parameters_are_bound_to_replay_hash() {
        let request = PlanningTaskCreateRequest {
        body: String::new(),
            mutation_id: "mutation".into(),
            title: "A".into(),
            notes: String::new(),
            parent_task_id: None,
            task_date: None,
        };
        let first = hash_json(&Mutation::TaskCreate(request.clone())).expect("hash");
        assert_eq!(
            first,
            hash_json(&Mutation::TaskCreate(request.clone())).expect("hash")
        );
        assert_ne!(
            first,
            hash_json(&Mutation::TaskCreate(PlanningTaskCreateRequest {
        body: String::new(),
                title: "B".into(),
                ..request
            }))
            .expect("hash")
        );
    }
}
