use chrono::{Datelike, NaiveDate, Utc};
use chrono_tz::Tz;
use postgres::GenericClient;

use crate::model::{FormalTaskKind, to_u64, validate_identifier};
use crate::{XingshiFormalError, XingshiFormalErrorKind};

const FIRST_FORMAL_MEMORY_SQL: &str = "
    SELECT memory.experienced_at_unix_ms
    FROM yichen_xingshi.formal_memory_records AS memory
    JOIN yichen_xingshi.formal_memory_identity_registry AS identity
      ON identity.workspace_id = memory.workspace_id
     AND identity.experienced_at_unix_ms = memory.experienced_at_unix_ms
     AND identity.physical_memory_id = memory.memory_id
     AND identity.identity_kind = 'current'
    JOIN yichen_xingshi.formal_memory_m01_watermarks AS watermark
      ON watermark.workspace_id = memory.workspace_id
     AND memory.origin_m01_seq <= watermark.highest_contiguous_origin_m01_seq
    WHERE memory.workspace_id = $1
      AND memory.history_generation = COALESCE((
          SELECT history.active_generation
          FROM yichen_xingshi.formal_memory_history_heads AS history
          WHERE history.workspace_id = $1
      ), 0)
    ORDER BY memory.experienced_at_unix_ms, memory.memory_id
    LIMIT 1";

/// Reads only indexed, committed memory metadata in the current history.
/// Consumption by an earlier task does not change the workspace's starting period.
pub fn first_formal_memory_at_unix_ms(
    client: &mut impl GenericClient,
    workspace_id: &str,
) -> Result<Option<u64>, XingshiFormalError> {
    validate_identifier(workspace_id)?;
    client
        .query_opt(FIRST_FORMAL_MEMORY_SQL, &[&workspace_id])
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageUnavailable))?
        .map(|row| to_u64(row.get(0)))
        .transpose()
}

pub fn journal_period_window_unix_ms(
    task_kind: FormalTaskKind,
    period_key: &str,
    timezone_name: &str,
) -> Result<(u64, u64), XingshiFormalError> {
    if !matches!(
        task_kind,
        FormalTaskKind::WeeklyJournal | FormalTaskKind::MonthlyJournal
    ) {
        return Err(invalid());
    }
    let (_, _, first, last) = crate::source::expected_target_journal(task_kind, period_key)?;
    let timezone: Tz = timezone_name.parse().map_err(|_| invalid())?;
    let start = NaiveDate::parse_from_str(&first, "%Y-%m-%d").map_err(|_| invalid())?;
    let end = NaiveDate::parse_from_str(&last, "%Y-%m-%d")
        .map_err(|_| invalid())?
        .succ_opt()
        .ok_or_else(invalid)?;
    let midnight = |day: NaiveDate| {
        let local = day.and_hms_opt(0, 0, 0).ok_or_else(invalid)?;
        to_u64(crate::source::resolve_local_datetime(timezone, local)?.timestamp_millis())
    };
    Ok((midnight(start)?, midnight(end)?))
}

pub fn earliest_journal_available_at_unix_ms(
    task_kind: FormalTaskKind,
    first_memory_at: Option<u64>,
    timezone_name: &str,
) -> Result<Option<u64>, XingshiFormalError> {
    if !matches!(
        task_kind,
        FormalTaskKind::WeeklyJournal | FormalTaskKind::MonthlyJournal
    ) {
        return Ok(None);
    }
    let Some(first_memory_at) = first_memory_at else {
        return Ok(None);
    };
    let timezone: Tz = timezone_name.parse().map_err(|_| invalid())?;
    let instant = chrono::DateTime::<Utc>::from_timestamp_millis(
        i64::try_from(first_memory_at).map_err(|_| invalid())?,
    )
    .ok_or_else(invalid)?;
    let day = instant.with_timezone(&timezone).date_naive();
    let key = if task_kind == FormalTaskKind::WeeklyJournal {
        format!("{:04}-W{:02}", day.iso_week().year(), day.iso_week().week())
    } else {
        format!("{:04}-{:02}", day.year(), day.month())
    };
    journal_period_window_unix_ms(task_kind, &key, timezone_name).map(|(_, end)| Some(end))
}

/// A plan may be stored before its due time. A new run must wait for the period's end.
pub fn journal_initial_period_rejection(
    task_kind: FormalTaskKind,
    period_key: &str,
    first_memory_at: Option<u64>,
    timezone_name: &str,
    execution_at_unix_ms: Option<u64>,
) -> Result<Option<&'static str>, XingshiFormalError> {
    if !matches!(
        task_kind,
        FormalTaskKind::WeeklyJournal | FormalTaskKind::MonthlyJournal
    ) {
        return Ok(None);
    }
    let Some(first_end) =
        earliest_journal_available_at_unix_ms(task_kind, first_memory_at, timezone_name)?
    else {
        return Ok(Some("xingshi.manual.no_memory_yet"));
    };
    let (_, period_end) = journal_period_window_unix_ms(task_kind, period_key, timezone_name)?;
    if period_end < first_end {
        return Ok(Some("xingshi.manual.before_first_memory_period"));
    }
    if execution_at_unix_ms.is_some_and(|now| now < period_end) {
        return Ok(Some("xingshi.manual.period_not_closed"));
    }
    Ok(None)
}

fn invalid() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(value: &str) -> u64 {
        chrono::DateTime::parse_from_rfc3339(value)
            .unwrap()
            .timestamp_millis() as u64
    }

    #[test]
    fn initial_journal_period_uses_first_memory_week_and_month_not_creation_day() {
        let first = Some(at("2026-10-12T10:00:00+08:00"));
        let now = at("2026-10-15T10:00:00+08:00");
        for (kind, old, current, cutoff) in [
            (
                FormalTaskKind::WeeklyJournal,
                "2026-W41",
                "2026-W42",
                "2026-10-19T00:00:00+08:00",
            ),
            (
                FormalTaskKind::MonthlyJournal,
                "2026-09",
                "2026-10",
                "2026-11-01T00:00:00+08:00",
            ),
        ] {
            let end = at(cutoff);
            assert_eq!(
                earliest_journal_available_at_unix_ms(kind, first, "Asia/Hong_Kong").unwrap(),
                Some(end)
            );
            assert_eq!(
                journal_initial_period_rejection(kind, old, first, "Asia/Hong_Kong", Some(now))
                    .unwrap(),
                Some("xingshi.manual.before_first_memory_period")
            );
            assert_eq!(
                journal_initial_period_rejection(kind, current, first, "Asia/Hong_Kong", Some(now))
                    .unwrap(),
                Some("xingshi.manual.period_not_closed")
            );
            assert_eq!(
                journal_initial_period_rejection(kind, current, first, "Asia/Hong_Kong", None)
                    .unwrap(),
                None
            );
            assert_eq!(
                journal_initial_period_rejection(kind, current, first, "Asia/Hong_Kong", Some(end))
                    .unwrap(),
                None
            );
            assert_eq!(
                journal_initial_period_rejection(kind, current, None, "Asia/Hong_Kong", Some(end))
                    .unwrap(),
                Some("xingshi.manual.no_memory_yet")
            );
        }
        for kind in [
            FormalTaskKind::DailyEvent,
            FormalTaskKind::DailyCognitionAndTemporaryKnowledge,
            FormalTaskKind::DailyRelationshipAndOrganization,
            FormalTaskKind::YearlyJournal,
            FormalTaskKind::MonthlyBackup,
        ] {
            assert_eq!(
                journal_initial_period_rejection(kind, "unused", None, "Asia/Hong_Kong", Some(now))
                    .unwrap(),
                None
            );
        }
    }

    #[test]
    fn initial_journal_period_respects_local_iso_year_and_dst_boundaries() {
        let first = Some(at("2024-12-29T17:00:00Z"));
        assert_eq!(
            earliest_journal_available_at_unix_ms(
                FormalTaskKind::WeeklyJournal,
                first,
                "Asia/Hong_Kong"
            )
            .unwrap(),
            Some(at("2025-01-06T00:00:00+08:00"))
        );
        assert_eq!(
            earliest_journal_available_at_unix_ms(
                FormalTaskKind::WeeklyJournal,
                first,
                "America/Los_Angeles"
            )
            .unwrap(),
            Some(at("2024-12-30T00:00:00-08:00"))
        );
        assert_eq!(
            earliest_journal_available_at_unix_ms(
                FormalTaskKind::MonthlyJournal,
                Some(at("2026-03-01T00:00:00+01:00")),
                "Europe/Berlin"
            )
            .unwrap(),
            Some(at("2026-04-01T00:00:00+02:00"))
        );
    }

    #[test]
    fn first_memory_lookup_reads_only_ordered_metadata_and_ignores_task_consumption() {
        assert!(FIRST_FORMAL_MEMORY_SQL.contains("memory.history_generation"));
        assert!(FIRST_FORMAL_MEMORY_SQL.contains("highest_contiguous_origin_m01_seq"));
        assert!(FIRST_FORMAL_MEMORY_SQL.contains("WHERE memory.workspace_id = $1"));
        assert!(
            FIRST_FORMAL_MEMORY_SQL
                .contains("ORDER BY memory.experienced_at_unix_ms, memory.memory_id")
        );
        assert!(FIRST_FORMAL_MEMORY_SQL.contains("LIMIT 1"));
        for unrelated in [
            "content",
            "record_json",
            "receipt_json",
            "formal_run_input_consumptions",
            "formal_memory_records_logical",
        ] {
            assert!(!FIRST_FORMAL_MEMORY_SQL.contains(unrelated));
        }
        assert!(
            include_str!("migration_memory_v4.sql")
                .contains("(workspace_id, history_generation, experienced_at_unix_ms, memory_id)")
        );
    }
}
