use chrono::DateTime;
use postgres::Transaction;
use crate::calendar::{date, zone};
use crate::extended_mutation::advance_cursor;
use crate::store::{field, integrity, nonnegative, positive, signed, storage};
use crate::{PlanningError, PlanningScope, PostgresPlanningService};

pub(crate) const TASK_ARCHIVE_DELAY_MS: u64 = 24 * 60 * 60 * 1000;

pub struct ArchiveMaintenanceObservation {
    pub change_cursor: Option<u64>,
}

impl PostgresPlanningService {
    // The existing host maintenance tick owns execution; this is not a window lifecycle hook.
    pub fn maintain_archives(
        &self,
        scope: &PlanningScope,
        now: u64,
        local_date: &str,
    ) -> Result<Option<u64>, PlanningError> {
        self.maintain_archives_observed(scope, now, local_date)
            .map(|observation| observation.and_then(|observation| observation.change_cursor))
    }

    /// Distinguishes a committed no-change pass from a skipped check.
    pub fn maintain_archives_observed(
        &self,
        scope: &PlanningScope,
        now: u64,
        local_date: &str,
    ) -> Result<Option<ArchiveMaintenanceObservation>, PlanningError> {
        if now == 0 { return Err(PlanningError::invalid("now_unix_ms")); }
        let now_signed = signed(now)?;
        date(local_date,"local_date")?;
        let Some(mut client) = self.try_client()? else { return Ok(None); };
        let mut tx=client.transaction().map_err(storage)?;
        tx.batch_execute("SET LOCAL lock_timeout='1s'; SET LOCAL statement_timeout='5s'").map_err(storage)?;
        let Some(row)=tx.query_opt("SELECT change_cursor FROM yichen_planning.scope_state WHERE scope_id=$1 FOR UPDATE",
            &[&scope.workspace_id()]).map_err(storage)? else { return Ok(None); };
        let previous_cursor: i64 = field(&row,"change_cursor")?;
        crate::task_tree::ensure_projection_clean(&mut tx,scope)?;
        let previous=tx.query_opt("SELECT as_of_unix_ms,local_date FROM yichen_planning.archive_maintenance WHERE scope_id=$1",
            &[&scope.workspace_id()]).map_err(storage)?;
        let old_now=previous.as_ref().map(|row| field::<i64>(row,"as_of_unix_ms")).transpose()?;
        let new_now=old_now.map_or(now_signed,|old|old.max(now_signed));
        let cutoff=signed(now.saturating_sub(TASK_ARCHIVE_DELAY_MS))?;
        let tasks=tx.query("WITH RECURSIVE candidates AS (
            SELECT i.item_id,i.parent_task_id FROM yichen_planning.items i
            JOIN yichen_planning.task_completion_state c ON c.scope_id=i.scope_id AND c.task_id=i.item_id
            JOIN yichen_planning.task_projection p ON p.scope_id=i.scope_id AND p.task_id=i.item_id
            WHERE i.scope_id=$1 AND i.kind='task' AND i.archived_at_unix_ms IS NULL
                AND NOT p.effectively_archived
                AND c.completed_since_unix_ms IS NOT NULL AND c.completed_since_unix_ms<=$2
        ), ancestors AS (
            SELECT c.item_id AS candidate_id,p.item_id,p.parent_task_id FROM candidates c
            JOIN yichen_planning.items p ON p.scope_id=$1 AND p.item_id=c.parent_task_id
            UNION ALL SELECT a.candidate_id,p.item_id,p.parent_task_id FROM ancestors a
            JOIN yichen_planning.items p ON p.scope_id=$1 AND p.item_id=a.parent_task_id
        ) SELECT i.item_id FROM candidates c JOIN yichen_planning.items i ON i.scope_id=$1 AND i.item_id=c.item_id
        WHERE NOT EXISTS(SELECT 1 FROM ancestors a JOIN yichen_planning.task_completion_state s
            ON s.scope_id=$1 AND s.task_id=a.item_id WHERE a.candidate_id=c.item_id AND s.completed_since_unix_ms IS NOT NULL)
        ORDER BY i.item_id LIMIT 500",&[&scope.workspace_id(),&cutoff]).map_err(storage)?;
        let events=tx.query("SELECT i.item_id FROM yichen_planning.items i WHERE i.scope_id=$1 AND i.kind='event'
            AND i.archived_at_unix_ms IS NULL AND NOT EXISTS(SELECT 1 FROM yichen_planning.recurrence_series s
                WHERE s.scope_id=i.scope_id AND s.item_id=i.item_id)
            AND (i.schedule_end_date<=$2 OR (i.schedule_end_ms IS NOT NULL AND
                to_char(to_timestamp((i.schedule_end_ms-1)::numeric/1000) AT TIME ZONE (i.schedule->>'time_zone'),'YYYY-MM-DD')
                < to_char(to_timestamp($3::bigint::numeric/1000) AT TIME ZONE (i.schedule->>'time_zone'),'YYYY-MM-DD')))
            ORDER BY i.item_id LIMIT 500",&[&scope.workspace_id(),&local_date,&now_signed]).map_err(storage)?;
        let mut changed = !tasks.is_empty() || !events.is_empty();
        let ids=tasks.iter().chain(events.iter()).map(|row|field::<String>(row,"item_id")).collect::<Result<Vec<_>,_>>()?;
        let previous_tasks=tasks.iter().map(|row| {
            let id:String=field(row,"item_id")?;
            Ok((id.clone(),crate::task_tree::task_rollup(&mut tx,scope,&id)?))
        }).collect::<Result<Vec<_>,PlanningError>>()?;
        if !ids.is_empty() {
            // Scope serialization plus the maintained eligibility facts protect this one batch.
            tx.execute("UPDATE yichen_planning.items SET archived_at_unix_ms=GREATEST($3,updated_at_unix_ms),
                updated_at_unix_ms=GREATEST($3,updated_at_unix_ms),revision=revision+1
                WHERE scope_id=$1 AND item_id=ANY($2) AND archived_at_unix_ms IS NULL",
                &[&scope.workspace_id(),&ids,&now_signed]).map_err(storage)?;
        }
        for (id,before) in previous_tasks {
            let row=tx.query_one(&format!("SELECT {} FROM yichen_planning.items WHERE scope_id=$1 AND item_id=$2",crate::store::ITEM_FIELDS),
                &[&scope.workspace_id(),&id]).map_err(storage)?;
            let item=crate::store::row_item(&row)?;
            crate::task_tree::synchronize_task_change(&mut tx,scope,Some(&before),Some(&item),now)?;
        }
        // Virtual history stays bounded on read. Persist a monotonic domain cutoff instead of
        // materializing an unbounded recurrence history or stopping a still-active series.
        if let Some(old) = old_now {
            for row in tx.query("SELECT DISTINCT payload->>'time_zone' AS time_zone FROM yichen_planning.recurrence_series WHERE scope_id=$1",
                &[&scope.workspace_id()]).map_err(storage)? {
                let tz=zone(&field::<String>(&row,"time_zone")?)?;
                let old=DateTime::from_timestamp_millis(old).ok_or_else(integrity)?.with_timezone(&tz).date_naive();
                let new=DateTime::from_timestamp_millis(new_now).ok_or_else(integrity)?.with_timezone(&tz).date_naive();
                changed |= old!=new;
            }
        } else {
            changed |= tx.query_one("SELECT EXISTS(SELECT 1 FROM yichen_planning.recurrence_series WHERE scope_id=$1) AS present",
                &[&scope.workspace_id()]).map_err(storage)?.get::<_,bool>("present");
        }
        tx.execute("INSERT INTO yichen_planning.archive_maintenance(scope_id,as_of_unix_ms,local_date) VALUES($1,$2,$3)
            ON CONFLICT(scope_id) DO UPDATE SET as_of_unix_ms=$2,local_date=$3",
            &[&scope.workspace_id(),&new_now,&local_date]).map_err(storage)?;
        let cursor=if changed { Some(advance_cursor(&mut tx,scope,nonnegative(previous_cursor)?)?) } else { None };
        tx.commit().map_err(storage)?;
        Ok(Some(ArchiveMaintenanceObservation { change_cursor: cursor }))
    }
}

pub(crate) fn archive_as_of(tx: &mut Transaction<'_>,scope:&PlanningScope)->Result<Option<u64>,PlanningError> {
    tx.query_opt("SELECT as_of_unix_ms FROM yichen_planning.archive_maintenance WHERE scope_id=$1",
        &[&scope.workspace_id()]).map_err(storage)?.as_ref()
        .map(|row|positive(field(row,"as_of_unix_ms")?)).transpose()
}
