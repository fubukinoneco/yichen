use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};

use chrono::{DateTime, Datelike, LocalResult, TimeZone, Timelike};
use postgres::Transaction;
use rrule::{Frequency, NWeekday, RRule, RRuleSet, Weekday};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use yichen_contracts::{
    PlanningArchiveFilter, PlanningDateRange, PlanningItem, PlanningItemKind, PlanningOccurrence, PlanningOccurrenceAction,
    PlanningOccurrenceChangeRequest, PlanningOccurrenceStatus, PlanningRecurrenceListRequest,
    PlanningRecurrenceListResult, PlanningRecurrencePreviewRequest,
    PlanningRecurrencePreviewResult, PlanningRecurrenceRule, PlanningRecurrenceSeries,
    PlanningRecurrenceSetRequest, PlanningRecurrenceState, PlanningRecurrenceStateRequest,
    PlanningRepeatFrequency, PlanningSchedule, PlanningScheduleMutationResult,
    PlanningScheduleOperationValue, PlanningWeekday,
};

use crate::calendar::{date, resolve_range, validate_schedule, zone};
use crate::store::{
    ITEM_FIELDS, change_cursor, field, integrity, read_transaction, row_item, signed, storage,
};
use crate::{PlanningError, PlanningErrorKind, PlanningScope, PostgresPlanningService};

const DAY_MS: i64 = 86_400_000;
// Local midnight offsets are strictly within +/-24 hours. Use the same bound when selecting segments.
const ALL_DAY_OFFSET_SPAN_MS: i64 = 2 * DAY_MS;
const SERIES_PAGE_SIZE: usize = 256;
const SERIES_SCAN_BUDGET: usize = 4096;
const SEGMENT_SCAN_BUDGET: i64 = 16_384;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct RecurrenceDefinition {
    pub rule: PlanningRecurrenceRule,
    pub anchor_schedule: PlanningSchedule,
    pub time_zone: String,
}

#[derive(Clone)]
struct Segment {
    definition: RecurrenceDefinition,
    from: i64,
    until: Option<i64>,
}

#[derive(Default)]
pub(crate) struct Expansion {
    pub schedules: Vec<PlanningSchedule>,
    pub has_more: bool,
    pub warning_codes: BTreeSet<String>,
}

pub fn preview_recurrence(
    request: PlanningRecurrencePreviewRequest,
) -> Result<PlanningRecurrencePreviewResult, PlanningError> {
    request.validate()?;
    bounded_range(&request.range)?;
    let range = resolve_range(&request.range)?;
    let expanded = expand_recurrence(
        &RecurrenceDefinition {
            rule: request.rule,
            anchor_schedule: request.anchor_schedule,
            time_zone: request.time_zone,
        },
        range.start_ms,
        range.end_ms,
        request.limit as usize,
    )?;
    Ok(PlanningRecurrencePreviewResult {
        schedules: expanded.schedules,
        has_more: expanded.has_more,
        warning_codes: expanded.warning_codes.into_iter().collect(),
    })
}

pub(crate) fn bounded_range(
    range: &yichen_contracts::PlanningDateRange,
) -> Result<(), PlanningError> {
    let start = date(&range.start_date, "range.start_date")?;
    let end = date(&range.end_date, "range.end_date")?;
    if end.signed_duration_since(start).num_days() > 366 {
        return Err(PlanningError::invalid("range.maximum_days"));
    }
    Ok(())
}

pub(crate) fn schedule_bounds(
    schedule: &PlanningSchedule,
    time_zone: &str,
) -> Result<(i64, i64), PlanningError> {
    validate_schedule(schedule)?;
    match schedule {
        PlanningSchedule::Timed {
            start_unix_ms,
            end_unix_ms,
            ..
        } => Ok((*start_unix_ms, *end_unix_ms)),
        PlanningSchedule::AllDay {
            start_date,
            end_date,
        } => {
            let tz = zone(time_zone)?;
            let midnight = |value: &str| -> Result<i64, PlanningError> {
                let local = date(value, "schedule.date")?
                    .and_hms_opt(0, 0, 0)
                    .ok_or_else(integrity)?;
                earliest(tz.from_local_datetime(&local))
                    .map(|value| value.timestamp_millis())
                    .ok_or_else(|| PlanningError::invalid("schedule.time_zone_boundary"))
            };
            Ok((midnight(start_date)?, midnight(end_date)?))
        }
    }
}

fn earliest<T>(value: LocalResult<DateTime<T>>) -> Option<DateTime<T>>
where
    T: TimeZone,
{
    match value {
        LocalResult::Single(value) => Some(value),
        LocalResult::Ambiguous(first, second) => {
            Some(if first.timestamp_millis() <= second.timestamp_millis() {
                first
            } else {
                second
            })
        }
        LocalResult::None => None,
    }
}

pub(crate) fn validate_definition(definition: &RecurrenceDefinition) -> Result<(), PlanningError> {
    definition.rule.validate()?;
    validate_schedule(&definition.anchor_schedule)?;
    let tz = zone(&definition.time_zone)?;
    if let PlanningSchedule::Timed { time_zone, .. } = &definition.anchor_schedule {
        if time_zone != &definition.time_zone {
            return Err(PlanningError::invalid("time_zone"));
        }
    }
    let (start, _) = schedule_bounds(&definition.anchor_schedule, &definition.time_zone)?;
    let anchor = DateTime::from_timestamp_millis(start)
        .ok_or_else(|| PlanningError::invalid("anchor_schedule"))?
        .with_timezone(&tz);
    match &definition.rule {
        PlanningRecurrenceRule::Interval {
            frequency,
            until_date,
            ..
        } => {
            if matches!(
                frequency,
                PlanningRepeatFrequency::Hourly | PlanningRepeatFrequency::Minutely
            ) && matches!(definition.anchor_schedule, PlanningSchedule::AllDay { .. })
            {
                return Err(PlanningError::invalid("rule.frequency"));
            }
            if let Some(value) = until_date {
                if date(value, "rule.until_date")? < anchor.date_naive() {
                    return Err(PlanningError::invalid("rule.until_date"));
                }
            }
        }
        PlanningRecurrenceRule::FixedDates { dates } => {
            for value in dates {
                if date(value, "rule.dates")? < anchor.date_naive() {
                    return Err(PlanningError::invalid("rule.dates"));
                }
            }
        }
    }
    Ok(())
}

// RFC recurrence is delegated to rrule. Wall-clock conversion is explicit so a DST gap is never shifted silently.
pub(crate) fn expand_recurrence(
    definition: &RecurrenceDefinition,
    lower: i64,
    upper: i64,
    limit: usize,
) -> Result<Expansion, PlanningError> {
    expand_recurrence_with_overlap(definition, lower, upper, limit, true)
}

fn expand_recurrence_with_overlap(
    definition: &RecurrenceDefinition,
    lower: i64,
    upper: i64,
    limit: usize,
    include_overlapping: bool,
) -> Result<Expansion, PlanningError> {
    expand_recurrence_in_start_range(
        definition,
        lower..upper,
        i64::MIN..i64::MAX,
        limit,
        include_overlapping,
    )
}

fn expand_recurrence_in_start_range(
    definition: &RecurrenceDefinition,
    window: Range<i64>,
    starts: Range<i64>,
    limit: usize,
    include_overlapping: bool,
) -> Result<Expansion, PlanningError> {
    validate_definition(definition)?;
    if window.is_empty() || starts.is_empty() || limit == 0 {
        return Ok(Expansion::default());
    }
    let tz = zone(&definition.time_zone)?;
    let (anchor_start, anchor_end) =
        schedule_bounds(&definition.anchor_schedule, &definition.time_zone)?;
    let anchor = DateTime::from_timestamp_millis(anchor_start)
        .ok_or_else(integrity)?
        .with_timezone(&tz);
    let elapsed = matches!(
        definition.rule,
        PlanningRecurrenceRule::Interval {
            frequency: PlanningRepeatFrequency::Hourly | PlanningRepeatFrequency::Minutely,
            ..
        }
    );
    let milliseconds = anchor_start.rem_euclid(1_000);
    let base_naive = if elapsed {
        anchor.naive_utc()
    } else {
        anchor.naive_local()
    };
    let base_naive = base_naive.with_nanosecond(0).ok_or_else(integrity)?;
    let mut dt_start = rrule::Tz::UTC.from_utc_datetime(&base_naive);
    let all_day_duration = match &definition.anchor_schedule {
        PlanningSchedule::AllDay { start_date, end_date } => Some(
            date(end_date, "end_date")?.signed_duration_since(date(start_date, "start_date")?),
        ),
        PlanningSchedule::Timed { .. } => None,
    };
    let lookback = if include_overlapping {
        all_day_duration.map_or(anchor_end - anchor_start, |duration| {
            duration.num_days() * DAY_MS + ALL_DAY_OFFSET_SPAN_MS
        })
    } else {
        0
    };
    let lower_start = starts.start.max(window.start.saturating_sub(lookback));
    let upper_start = starts.end.min(window.end);
    if lower_start >= upper_start {
        return Ok(Expansion::default());
    }
    let local_count = if elapsed {
        None
    } else {
        match &definition.rule {
            PlanningRecurrenceRule::Interval { count, .. } => *count,
            _ => None,
        }
    };
    let range_bound = |instant: i64| -> Result<DateTime<rrule::Tz>, PlanningError> {
        let value = DateTime::from_timestamp_millis(instant)
            .ok_or_else(|| PlanningError::invalid("range"))?;
        let naive = if elapsed {
            value.naive_utc()
        } else {
            value.with_timezone(&tz).naive_local()
        };
        Ok(rrule::Tz::UTC.from_utc_datetime(&naive))
    };
    let mut set = match &definition.rule {
        PlanningRecurrenceRule::FixedDates { dates } => {
            let mut set = RRuleSet::new(dt_start);
            for value in dates {
                let local = date(value, "rule.dates")?.and_time(base_naive.time());
                set = set.rdate(rrule::Tz::UTC.from_utc_datetime(&local));
            }
            set
        }
        PlanningRecurrenceRule::Interval {
            frequency,
            interval,
            weekdays,
            month_days,
            count,
            until_date,
        } => {
            let freq = match frequency {
                PlanningRepeatFrequency::Minutely => Frequency::Minutely,
                PlanningRepeatFrequency::Hourly => Frequency::Hourly,
                PlanningRepeatFrequency::Daily => Frequency::Daily,
                PlanningRepeatFrequency::Weekly => Frequency::Weekly,
                PlanningRepeatFrequency::Monthly => Frequency::Monthly,
                PlanningRepeatFrequency::Yearly => Frequency::Yearly,
            };
            let mut remaining_count = *count;
            if elapsed {
                let unit = if *frequency == PlanningRepeatFrequency::Hourly {
                    3_600_000_i64
                } else {
                    60_000
                };
                let step = unit
                    .checked_mul(i64::from(*interval))
                    .ok_or_else(integrity)?;
                let skipped = lower_start.saturating_sub(anchor_start).max(0) / step;
                if let Some(count) = count {
                    if skipped >= i64::from(*count) {
                        return Ok(Expansion::default());
                    }
                    remaining_count = Some(count.saturating_sub(skipped as u32));
                }
                let shifted = anchor_start
                    .checked_add(skipped.checked_mul(step).ok_or_else(integrity)?)
                    .ok_or_else(integrity)?;
                dt_start = range_bound(shifted)?
                    .with_nanosecond(0)
                    .ok_or_else(integrity)?;
            }
            let mut rule = RRule::new(freq).interval(*interval);
            if !weekdays.is_empty() {
                rule = rule.by_weekday(
                    weekdays
                        .iter()
                        .map(|value| {
                            NWeekday::Every(match value {
                                PlanningWeekday::Mon => Weekday::Mon,
                                PlanningWeekday::Tue => Weekday::Tue,
                                PlanningWeekday::Wed => Weekday::Wed,
                                PlanningWeekday::Thu => Weekday::Thu,
                                PlanningWeekday::Fri => Weekday::Fri,
                                PlanningWeekday::Sat => Weekday::Sat,
                                PlanningWeekday::Sun => Weekday::Sun,
                            })
                        })
                        .collect(),
                );
            }
            if !month_days.is_empty() {
                rule = rule.by_month_day(month_days.clone());
            }
            if let Some(count) = remaining_count.filter(|_| local_count.is_none()) {
                rule = rule.count(count);
            }
            if let Some(value) = until_date {
                let local = date(value, "rule.until_date")?
                    .and_hms_opt(23, 59, 59)
                    .ok_or_else(integrity)?;
                let until = if elapsed {
                    earliest(tz.from_local_datetime(&local))
                        .ok_or_else(|| PlanningError::invalid("rule.until_date"))?
                        .naive_utc()
                } else {
                    local
                };
                rule = rule.until(rrule::Tz::UTC.from_utc_datetime(&until));
            }
            rule.build(dt_start)
                .map_err(|_| PlanningError::invalid("rule"))?
        }
    };
    let margin = if elapsed { 0 } else { DAY_MS };
    // Elapsed RRule dates have no millisecond phase; filter in that same clock.
    // The original half-open bounds are enforced below after restoring the phase.
    let elapsed_phase = if elapsed { milliseconds } else { 0 };
    let after = range_bound(
        lower_start
            .saturating_sub(margin)
            .saturating_sub(elapsed_phase),
    )?;
    let before = range_bound(upper_start.saturating_add(margin).saturating_sub(elapsed_phase))?;
    let (dates, limited) = catch_unwind(AssertUnwindSafe(|| -> Result<_, PlanningError> {
        if let Some(count) = local_count {
            // COUNT counts real occurrences: a nonexistent wall clock must not consume one.
            let mut iterator = set.limit().into_iter();
            let mut values = Vec::new();
            let mut valid = 0_u32;
            for _ in 0..100_000 {
                let Some(value) = iterator.next() else {
                    return Ok((values, false));
                };
                if value > before {
                    return Ok((values, false));
                }
                if earliest(tz.from_local_datetime(&value.naive_utc())).is_none() {
                    continue;
                }
                valid = valid.checked_add(1).ok_or_else(integrity)?;
                if value >= after {
                    values.push(value);
                }
                if valid >= count {
                    return Ok((values, false));
                }
                if values.len() > limit.saturating_add(16) {
                    return Ok((values, true));
                }
            }
            Err(PlanningError::invalid("rule.expansion_limit"))
        } else {
            set = set.after(after).before(before);
            let result = set.all((limit.saturating_add(16).min(65_535)) as u16);
            if result.limited && result.dates.is_empty() {
                return Err(PlanningError::invalid("rule.expansion_limit"));
            }
            Ok((result.dates, result.limited))
        }
    }))
    .map_err(|_| PlanningError::invalid("rule"))??;
    let mut output = Expansion::default();
    if matches!(
        definition.rule,
        PlanningRecurrenceRule::Interval {
            frequency: PlanningRepeatFrequency::Monthly | PlanningRepeatFrequency::Yearly,
            ..
        }
    ) {
        output
            .warning_codes
            .insert("recurrence.invalid_month_dates_are_skipped".into());
    }
    if !elapsed && matches!(definition.anchor_schedule, PlanningSchedule::Timed { .. }) {
        output
            .warning_codes
            .insert("recurrence.dst_gap_skipped_fold_earlier".into());
    }
    for value in dates {
        let naive = value.naive_utc();
        let start = if elapsed {
            Some(value.timestamp_millis())
        } else {
            earliest(tz.from_local_datetime(&naive)).map(|value| value.timestamp_millis())
        };
        let Some(start) = start.and_then(|value| value.checked_add(milliseconds)) else {
            continue;
        };
        let schedule = match &definition.anchor_schedule {
            PlanningSchedule::AllDay { .. } => {
                let end = naive
                    .date()
                    .checked_add_signed(all_day_duration.ok_or_else(integrity)?)
                    .ok_or_else(|| PlanningError::invalid("schedule"))?;
                if !(1..=9999).contains(&end.year()) {
                    continue;
                }
                PlanningSchedule::AllDay {
                    start_date: naive.date().format("%Y-%m-%d").to_string(),
                    end_date: end.format("%Y-%m-%d").to_string(),
                }
            }
            PlanningSchedule::Timed { time_zone, .. } => PlanningSchedule::Timed {
                start_unix_ms: start,
                end_unix_ms: start
                    .checked_add(anchor_end - anchor_start)
                    .ok_or_else(integrity)?,
                time_zone: time_zone.clone(),
            },
        };
        let Ok((start, end)) = schedule_bounds(&schedule, &definition.time_zone) else {
            continue;
        };
        if (lower_start..upper_start).contains(&start)
            && (!include_overlapping || end > window.start) {
            output.schedules.push(schedule);
        }
    }
    output.schedules.sort_by_key(|value| {
        schedule_bounds(value, &definition.time_zone)
            .map(|value| value.0)
            .unwrap_or(i64::MAX)
    });
    output.schedules.dedup();
    output.has_more = output.schedules.len() > limit || limited;
    output.schedules.truncate(limit);
    Ok(output)
}

pub(crate) fn occurrence_id(
    series_id: &str,
    schedule: &PlanningSchedule,
) -> Result<String, PlanningError> {
    let encoded = serde_json::to_vec(&(series_id, schedule)).map_err(|_| integrity())?;
    Ok(format!("pocc_{:x}", Sha256::digest(encoded)))
}

impl PostgresPlanningService {
    pub fn set_recurrence(
        &self,
        scope: &PlanningScope,
        now: u64,
        request: PlanningRecurrenceSetRequest,
    ) -> Result<PlanningScheduleMutationResult, PlanningError> {
        request.validate()?;
        let definition = RecurrenceDefinition {
            rule: request.rule.clone(),
            anchor_schedule: request.anchor_schedule.clone(),
            time_zone: request.time_zone.clone(),
        };
        validate_definition(&definition)?;
        // Parsing/building is validated even when the first date is outside the currently visible range.
        let (start, end) = schedule_bounds(&definition.anchor_schedule, &definition.time_zone)?;
        expand_recurrence(&definition, start, end.saturating_add(86_400_000), 1)?;
        self.schedule_mutation(scope, now, &request.mutation_id, "planning.recurrence.set", &request, |tx| {
            let item = load_item(tx, scope, &request.item_id)?;
            if item.kind != PlanningItemKind::Event { return Err(PlanningError::new(PlanningErrorKind::ItemKindMismatch)); }
            if item.archived_at_unix_ms.is_some() { return Err(PlanningError::new(PlanningErrorKind::ItemArchived)); }
            let row = tx.query_opt("SELECT payload FROM yichen_planning.recurrence_series WHERE scope_id=$1 AND item_id=$2", &[&scope.workspace_id(), &request.item_id]).map_err(storage)?;
            let old: Option<PlanningRecurrenceSeries> = row.as_ref().map(|row| decode(row,"payload")).transpose()?;
            match (&old, request.expected_series_revision) {
                (None, None) => {},
                (Some(series), Some(revision)) if series.revision == revision => {},
                (Some(series), _) => return Err(PlanningError::conflict(series.revision)),
                _ => return Err(PlanningError::new(PlanningErrorKind::NotFound)),
            }
            let effective = if let Some(old) = &old {
                close_open_segment(tx,scope,&old.series_id,signed(now)?)?;
                signed(now.max(old.updated_at_unix_ms))?
            } else { start };
            let series = PlanningRecurrenceSeries {
                series_id: old.as_ref().map(|value|value.series_id.clone()).unwrap_or_else(|| format!("pseries_{}",Uuid::new_v4().simple())),
                item_id: request.item_id.clone(), rule: request.rule.clone(), anchor_schedule: request.anchor_schedule.clone(), time_zone: request.time_zone.clone(),
                state: PlanningRecurrenceState::Active,
                revision: old.as_ref().map(|value|value.revision.checked_add(1).ok_or_else(integrity)).transpose()?.unwrap_or(1),
                created_at_unix_ms: old.as_ref().map_or(now, |value|value.created_at_unix_ms), updated_at_unix_ms: old.as_ref().map_or(now, |value|now.max(value.updated_at_unix_ms)),
            };
            store_series(tx,scope,&series)?;
            store_segment(tx,scope,&series,&definition,effective)?;
            Ok(PlanningScheduleOperationValue::Series { series })
        })
    }

    pub fn change_recurrence_state(
        &self,
        scope: &PlanningScope,
        now: u64,
        request: PlanningRecurrenceStateRequest,
    ) -> Result<PlanningScheduleMutationResult, PlanningError> {
        request.validate()?;
        self.schedule_mutation(
            scope,
            now,
            &request.mutation_id,
            "planning.recurrence.state",
            &request,
            |tx| {
                let mut series = load_series(tx, scope, &request.series_id)?;
                if series.revision != request.expected_revision {
                    return Err(PlanningError::conflict(series.revision));
                }
                if series.state == request.state || series.state == PlanningRecurrenceState::Stopped
                {
                    return Err(PlanningError::new(PlanningErrorKind::StateConflict));
                }
                let item = load_item(tx, scope, &series.item_id)?;
                if item.kind != PlanningItemKind::Event {
                    return Err(PlanningError::new(PlanningErrorKind::ItemKindMismatch));
                }
                if request.state == PlanningRecurrenceState::Active
                    && item.archived_at_unix_ms.is_some()
                {
                    return Err(PlanningError::new(PlanningErrorKind::ItemArchived));
                }
                let effective = signed(now.max(series.updated_at_unix_ms))?;
                close_open_segment(tx, scope, &series.series_id, effective)?;
                series.revision = series.revision.checked_add(1).ok_or_else(integrity)?;
                series.state = request.state;
                series.updated_at_unix_ms = effective as u64;
                store_series(tx, scope, &series)?;
                if request.state == PlanningRecurrenceState::Active {
                    store_segment(
                        tx,
                        scope,
                        &series,
                        &RecurrenceDefinition {
                            rule: series.rule.clone(),
                            anchor_schedule: series.anchor_schedule.clone(),
                            time_zone: series.time_zone.clone(),
                        },
                        effective,
                    )?;
                }
                Ok(PlanningScheduleOperationValue::Series { series })
            },
        )
    }

    pub fn list_recurrences(
        &self,
        scope: &PlanningScope,
        request: PlanningRecurrenceListRequest,
    ) -> Result<PlanningRecurrenceListResult, PlanningError> {
        request.validate()?;
        bounded_range(&request.range)?;
        let range = resolve_range(&request.range)?;
        let mut client = self.client()?;
        let mut tx = read_transaction(&mut client)?;
        let cursor = change_cursor(&mut tx, scope)?;
        let (series, occurrences, has_more) = occurrences_in_range(
            &mut tx,
            scope,
            request.limit as usize,
            OccurrenceQuery {
                window: range.start_ms..range.end_ms,
                dates: Some(&request.range),
                item_id: request.item_id.as_deref(),
                archive: request.archive,
            },
        )?;
        tx.commit().map_err(storage)?;
        Ok(PlanningRecurrenceListResult {
            series,
            occurrences,
            has_more,
            change_cursor: cursor,
        })
    }

    pub fn change_occurrence(
        &self,
        scope: &PlanningScope,
        now: u64,
        request: PlanningOccurrenceChangeRequest,
    ) -> Result<PlanningScheduleMutationResult, PlanningError> {
        request.validate()?;
        validate_schedule(&request.original_schedule)?;
        if let Some(value) = &request.schedule {
            validate_schedule(value)?;
        }
        self.schedule_mutation(scope,now,&request.mutation_id,"planning.occurrence.change",&request,|tx| {
            let series = load_series(tx,scope,&request.series_id)?;
            let item = load_item(tx,scope,&series.item_id)?;
            if item.kind != PlanningItemKind::Event { return Err(PlanningError::new(PlanningErrorKind::ItemKindMismatch)); }
            if item.archived_at_unix_ms.is_some() && !matches!(request.action,PlanningOccurrenceAction::Delete) { return Err(PlanningError::new(PlanningErrorKind::ItemArchived)); }
            if occurrence_id(&series.series_id,&request.original_schedule)? != request.occurrence_id { return Err(PlanningError::invalid("occurrence_id")); }
            let row = tx.query_opt("SELECT payload FROM yichen_planning.occurrences WHERE scope_id=$1 AND occurrence_id=$2", &[&scope.workspace_id(), &request.occurrence_id]).map_err(storage)?;
            let mut occurrence: PlanningOccurrence = if let Some(row) = row { decode(&row,"payload")? } else {
                let (start,end) = schedule_bounds(&request.original_schedule,&series.time_zone)?;
                let (_,values,_) = occurrences_in_range(tx,scope,1000,OccurrenceQuery {
                    window:start..end, dates:None, item_id:Some(&item.item_id), archive:PlanningArchiveFilter::All,
                })?;
                values.into_iter().find(|value| value.occurrence_id == request.occurrence_id && value.original_schedule == request.original_schedule)
                    .ok_or_else(|| PlanningError::new(PlanningErrorKind::NotFound))?
            };
            if occurrence.series_id != series.series_id || occurrence.original_schedule != request.original_schedule { return Err(PlanningError::invalid("original_schedule")); }
            if occurrence.revision != request.expected_revision { return Err(PlanningError::conflict(occurrence.revision)); }
            apply_archive_status(&mut occurrence,&series.time_zone,crate::archive::archive_as_of(tx,scope)?)?;
            match request.action {
                PlanningOccurrenceAction::Reopen => {
                    if occurrence.status != PlanningOccurrenceStatus::Skipped { return Err(PlanningError::new(PlanningErrorKind::StateConflict)); }
                    occurrence.status = PlanningOccurrenceStatus::Pending;
                }
                PlanningOccurrenceAction::Skip => {
                    if occurrence.status != PlanningOccurrenceStatus::Pending { return Err(PlanningError::new(PlanningErrorKind::StateConflict)); }
                    occurrence.status = PlanningOccurrenceStatus::Skipped;
                }
                PlanningOccurrenceAction::Reschedule => {
                    if occurrence.status != PlanningOccurrenceStatus::Pending { return Err(PlanningError::new(PlanningErrorKind::StateConflict)); }
                    occurrence.schedule = request.schedule.clone().ok_or_else(integrity)?;
                }
                PlanningOccurrenceAction::Archive => {
                    if matches!(occurrence.status,PlanningOccurrenceStatus::Archived|PlanningOccurrenceStatus::Deleted) { return Err(PlanningError::new(PlanningErrorKind::StateConflict)); }
                    occurrence.status=PlanningOccurrenceStatus::Archived;
                }
                PlanningOccurrenceAction::Delete => {
                    if occurrence.status!=PlanningOccurrenceStatus::Archived { return Err(PlanningError::new(PlanningErrorKind::ItemNotArchived)); }
                    occurrence.status=PlanningOccurrenceStatus::Deleted;
                }
            }
            occurrence.revision = occurrence.revision.checked_add(1).ok_or_else(integrity)?;
            store_occurrence(tx,scope,&occurrence,&series.time_zone)?;
            Ok(PlanningScheduleOperationValue::Occurrence { occurrence })
        })
    }
}

pub(crate) fn synchronize_item_recurrence(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
    current: Option<&PlanningItem>,
    next: &PlanningItem,
) -> Result<(), PlanningError> {
    let Some(current) = current else {
        return Ok(());
    };
    if next.kind != PlanningItemKind::Event { return Ok(()); }
    if current.schedule == next.schedule
        && current.archived_at_unix_ms == next.archived_at_unix_ms
    {
        return Ok(());
    }
    let row=tx.query_opt("SELECT payload FROM yichen_planning.recurrence_series WHERE scope_id=$1 AND item_id=$2",&[&scope.workspace_id(),&next.item_id]).map_err(storage)?;
    let Some(row) = row else {
        return Ok(());
    };
    let mut series: PlanningRecurrenceSeries = decode(&row, "payload")?;
    let effective = signed(next.updated_at_unix_ms.max(series.updated_at_unix_ms))?;
    let scheduling = current.schedule != next.schedule;
    let archiving = current.archived_at_unix_ms.is_none() && next.archived_at_unix_ms.is_some();
    if !scheduling && !archiving {
        return Ok(());
    }
    if scheduling {
        series.anchor_schedule = next
            .schedule
            .clone()
            .ok_or_else(|| PlanningError::new(PlanningErrorKind::StateConflict))?;
        if let PlanningSchedule::Timed { time_zone, .. } = &series.anchor_schedule {
            series.time_zone.clone_from(time_zone);
        }
    }
    let definition = RecurrenceDefinition {
        rule: series.rule.clone(),
        anchor_schedule: series.anchor_schedule.clone(),
        time_zone: series.time_zone.clone(),
    };
    validate_definition(&definition)?;
    close_open_segment(tx, scope, &series.series_id, effective)?;
    if archiving && series.state == PlanningRecurrenceState::Active {
        series.state = PlanningRecurrenceState::Paused;
    }
    series.revision = series.revision.checked_add(1).ok_or_else(integrity)?;
    series.updated_at_unix_ms = effective as u64;
    store_series(tx, scope, &series)?;
    if series.state == PlanningRecurrenceState::Active {
        store_segment(tx, scope, &series, &definition, effective)?;
    }
    Ok(())
}

pub(crate) fn load_item(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
    item_id: &str,
) -> Result<PlanningItem, PlanningError> {
    let row = tx
        .query_opt(
            &format!(
                "SELECT {ITEM_FIELDS} FROM yichen_planning.items WHERE scope_id=$1 AND item_id=$2"
            ),
            &[&scope.workspace_id(), &item_id],
        )
        .map_err(storage)?
        .ok_or_else(|| PlanningError::new(PlanningErrorKind::NotFound))?;
    row_item(&row)
}

fn load_series(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
    id: &str,
) -> Result<PlanningRecurrenceSeries, PlanningError> {
    let row = tx.query_opt("SELECT payload FROM yichen_planning.recurrence_series WHERE scope_id=$1 AND series_id=$2", &[&scope.workspace_id(),&id]).map_err(storage)?
        .ok_or_else(|| PlanningError::new(PlanningErrorKind::NotFound))?;
    decode(&row, "payload")
}

fn store_series(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
    series: &PlanningRecurrenceSeries,
) -> Result<(), PlanningError> {
    let payload = serde_json::to_value(series).map_err(|_| integrity())?;
    let state = match series.state {
        PlanningRecurrenceState::Active => "active",
        PlanningRecurrenceState::Paused => "paused",
        PlanningRecurrenceState::Stopped => "stopped",
    };
    tx.execute("INSERT INTO yichen_planning.recurrence_series(scope_id,series_id,item_id,state,revision,payload) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(scope_id,series_id) DO UPDATE SET state=$4,revision=$5,payload=$6", &[&scope.workspace_id(),&series.series_id,&series.item_id,&state,&signed(series.revision)?,&payload]).map_err(storage)?;
    Ok(())
}

fn close_open_segment(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
    series: &str,
    effective: i64,
) -> Result<(), PlanningError> {
    tx.execute("UPDATE yichen_planning.recurrence_segments SET effective_until_ms=GREATEST(effective_from_ms,$3) WHERE scope_id=$1 AND series_id=$2 AND effective_until_ms IS NULL", &[&scope.workspace_id(),&series,&effective]).map_err(storage)?;
    Ok(())
}

fn store_segment(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
    series: &PlanningRecurrenceSeries,
    definition: &RecurrenceDefinition,
    effective: i64,
) -> Result<(), PlanningError> {
    tx.execute("INSERT INTO yichen_planning.recurrence_segments(scope_id,series_id,segment_id,effective_from_ms,payload) VALUES($1,$2,$3,$4,$5)", &[&scope.workspace_id(),&series.series_id,&signed(series.revision)?,&effective,&serde_json::to_value(definition).map_err(|_|integrity())?]).map_err(storage)?;
    Ok(())
}

fn store_occurrence(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
    value: &PlanningOccurrence,
    time_zone: &str,
) -> Result<(), PlanningError> {
    let (original, _) = schedule_bounds(&value.original_schedule, time_zone)?;
    let (start, end) = schedule_bounds(&value.schedule, time_zone)?;
    let status = match value.status {
        PlanningOccurrenceStatus::Pending => "pending",
        PlanningOccurrenceStatus::Skipped => "skipped",
        PlanningOccurrenceStatus::Archived => "archived",
        PlanningOccurrenceStatus::Deleted => "deleted",
    };
    let payload = serde_json::to_value(value).map_err(|_| integrity())?;
    tx.execute("INSERT INTO yichen_planning.occurrences(scope_id,occurrence_id,series_id,original_start_ms,actual_start_ms,actual_end_ms,status,revision,payload) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT(scope_id,occurrence_id) DO UPDATE SET actual_start_ms=$5,actual_end_ms=$6,status=$7,revision=$8,payload=$9", &[&scope.workspace_id(),&value.occurrence_id,&value.series_id,&original,&start,&end,&status,&signed(value.revision)?,&payload]).map_err(storage)?;
    Ok(())
}

struct OccurrenceQuery<'a> {
    window: Range<i64>,
    dates: Option<&'a PlanningDateRange>,
    item_id: Option<&'a str>,
    archive: PlanningArchiveFilter,
}

fn occurrences_in_range(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
    limit: usize,
    query: OccurrenceQuery<'_>,
) -> Result<(Vec<PlanningRecurrenceSeries>, Vec<PlanningOccurrence>, bool), PlanningError> {
    let lower = query.window.start;
    let upper = query.window.end;
    let archive_filter = query.archive;
    let include_archived = archive_filter != PlanningArchiveFilter::Active;
    let as_of = crate::archive::archive_as_of(tx, scope)?;
    // A closed segment can still overlap through occurrences that started before its exclusive end.
    let segment_overlap = format!(
        "g.effective_from_ms<$4 AND (g.effective_until_ms IS NULL OR g.effective_until_ms>$3::bigint-CASE
            WHEN g.payload->'anchor_schedule'->>'kind'='timed' THEN
                (g.payload->'anchor_schedule'->>'end_unix_ms')::bigint
                -(g.payload->'anchor_schedule'->>'start_unix_ms')::bigint
            WHEN g.payload->'anchor_schedule'->>'kind'='all_day' THEN
                ((g.payload->'anchor_schedule'->>'end_date')::date
                -(g.payload->'anchor_schedule'->>'start_date')::date)::bigint*{DAY_MS}+{ALL_DAY_OFFSET_SPAN_MS}
            ELSE 0 END)"
    );
    // Base items in the calendar must still be identified as templates, even
    // if their rule yields nothing. Moved overrides need no overlapping segment.
    let candidate_sql = format!(
        "SELECT s.series_id,s.payload,i.*
         FROM yichen_planning.recurrence_series s
         JOIN yichen_planning.items i ON i.scope_id=s.scope_id AND i.item_id=s.item_id
         WHERE s.scope_id=$1 AND ($2::text IS NULL OR s.item_id=$2)
           AND ($5::boolean OR i.archived_at_unix_ms IS NULL)
           AND ($6::text IS NULL OR s.series_id>$6)
           AND ($2::text IS NOT NULL
               OR (i.schedule_start_date<$8::text AND i.schedule_end_date>$7::text)
               OR (i.schedule_start_ms<$4 AND i.schedule_end_ms>$3)
               OR EXISTS (SELECT 1 FROM yichen_planning.recurrence_segments g
                          WHERE g.scope_id=s.scope_id AND g.series_id=s.series_id AND ({segment_overlap}))
               OR EXISTS (SELECT 1 FROM yichen_planning.occurrences o
                          WHERE o.scope_id=s.scope_id AND o.series_id=s.series_id
                            AND o.status<>'deleted' AND o.actual_start_ms<$4 AND o.actual_end_ms>$3))
         ORDER BY s.series_id LIMIT $9"
    );
    let start_date = query.dates.map(|range| range.start_date.as_str());
    let end_date = query.dates.map(|range| range.end_date.as_str());
    let candidate_query = tx.prepare(&candidate_sql).map_err(storage)?;
    let mut series = Vec::new();
    let mut items = BTreeMap::new();
    let mut after: Option<String> = None;
    loop {
        let remaining = SERIES_SCAN_BUDGET - series.len();
        let page_size = remaining.min(SERIES_PAGE_SIZE);
        let rows = tx.query(
            &candidate_query,
            &[&scope.workspace_id(), &query.item_id, &lower, &upper, &include_archived,
                &after, &start_date, &end_date, &((page_size + 1) as i64)],
        ).map_err(storage)?;
        let has_next = rows.len() > page_size;
        if has_next && page_size == remaining {
            return Err(PlanningError::new(PlanningErrorKind::RecurrenceWindowIncomplete));
        }
        for row in rows.into_iter().take(page_size) {
            let current: PlanningRecurrenceSeries = decode(&row, "payload")?;
            let id: String = field(&row, "series_id")?;
            let item = row_item(&row)?;
            if id != current.series_id || item.item_id != current.item_id {
                return Err(integrity());
            }
            items.insert(id.clone(), item);
            series.push(current);
            after = Some(id);
        }
        if !has_next {
            break;
        }
    }
    if series.is_empty() {
        return Ok((series, Vec::new(), false));
    }
    let series_ids: Vec<_> = series.iter().map(|value| value.series_id.clone()).collect();
    let count=tx.query_one("SELECT COUNT(*)::bigint AS count FROM (
        SELECT 1 FROM yichen_planning.occurrences WHERE scope_id=$1 AND series_id=ANY($2) LIMIT 10000
        ) AS overrides",
        &[&scope.workspace_id(),&series_ids]).map_err(storage)?;
    let override_count=usize::try_from(field::<i64>(&count,"count")?).map_err(|_|integrity())?;
    let expansion_limit=limit.saturating_add(override_count).saturating_add(1);
    let mut segments: BTreeMap<String, Vec<Segment>> = BTreeMap::new();
    let source_segments = tx.query(
        &format!("SELECT g.series_id,g.payload,g.effective_from_ms,g.effective_until_ms
           FROM yichen_planning.recurrence_segments g
           WHERE g.scope_id=$1 AND g.series_id=ANY($2) AND ({segment_overlap})
           ORDER BY g.series_id,g.segment_id LIMIT $5"),
        &[&scope.workspace_id(), &series_ids, &lower, &upper, &(SEGMENT_SCAN_BUDGET + 1)],
    ).map_err(storage)?;
    if source_segments.len() > SEGMENT_SCAN_BUDGET as usize {
        return Err(PlanningError::new(PlanningErrorKind::RecurrenceWindowIncomplete));
    }
    for row in source_segments {
        segments.entry(field(&row,"series_id")?).or_default().push(Segment {
            definition:decode(&row,"payload")?,from:field(&row,"effective_from_ms")?,until:field(&row,"effective_until_ms")?,
        });
    }
    let mut values: BTreeMap<(i64, String), PlanningOccurrence> = BTreeMap::new();
    let mut has_more = false;
    for current in &series {
        let item = items.get(&current.series_id).ok_or_else(integrity)?;
        for segment in segments.remove(&current.series_id).unwrap_or_default() {
            let cutoff=as_of.map(|now|local_midnight(now,&segment.definition.time_zone)).transpose()?;
            let window = match (archive_filter, cutoff) {
                (PlanningArchiveFilter::Active, Some(cutoff)) => lower.max(cutoff)..upper,
                (PlanningArchiveFilter::Archived, Some(cutoff)) => lower..upper.min(cutoff),
                _ => lower..upper,
            };
            let expanded = expand_recurrence_in_start_range(
                &segment.definition,
                window,
                segment.from..segment.until.unwrap_or(i64::MAX),
                expansion_limit,
                true,
            )?;
            has_more |= expanded.has_more;
            for schedule in expanded.schedules {
                let (start, _) = schedule_bounds(&schedule, &segment.definition.time_zone)?;
                let id = occurrence_id(&current.series_id, &schedule)?;
                let mut occurrence=PlanningOccurrence {
                    occurrence_id: id.clone(),series_id:current.series_id.clone(),item_id:item.item_id.clone(),
                    title:item.title.clone(),kind:item.kind,original_schedule:schedule.clone(),schedule,
                    status:PlanningOccurrenceStatus::Pending,revision:0,
                };
                apply_archive_status(&mut occurrence,&segment.definition.time_zone,as_of)?;
                values.insert(
                    (start, id.clone()),
                    occurrence,
                );
                if values.len() > expansion_limit {
                    values.pop_last();
                    has_more = true;
                }
            }
        }
    }
    let generated_ids: Vec<_> = values
        .values()
        .map(|value| value.occurrence_id.clone())
        .collect();
    // A paused/stopped group retains historical actions, not future pending exceptions.
    // Segment ends remain stable when an inactive item's metadata is edited later.
    let visible = "o.status<>'pending' OR s.state='active' OR (o.original_start_ms<c.suspended_at_ms AND o.actual_start_ms<c.suspended_at_ms)";
    let override_source = "yichen_planning.occurrences o JOIN yichen_planning.recurrence_series s ON s.scope_id=o.scope_id AND s.series_id=o.series_id LEFT JOIN LATERAL (SELECT max(g.effective_until_ms) AS suspended_at_ms FROM yichen_planning.recurrence_segments g WHERE g.scope_id=o.scope_id AND g.series_id=o.series_id AND s.state<>'active') c ON true";
    let mut overrides=tx.query(&format!("SELECT o.payload,o.actual_start_ms,o.actual_end_ms,({visible}) AS visible FROM {override_source} WHERE o.scope_id=$1 AND o.series_id=ANY($2) AND o.actual_start_ms<$4 AND o.actual_end_ms>$3 AND ({visible}) ORDER BY o.actual_start_ms,o.occurrence_id LIMIT $5"),&[&scope.workspace_id(),&series_ids,&lower,&upper,&(expansion_limit as i64)]).map_err(storage)?;
    has_more |= overrides.len()>=expansion_limit;
    // Match generated IDs separately: an old, multi-day occurrence moved out must not leave a ghost in this window.
    overrides.extend(tx.query(&format!("SELECT o.payload,o.actual_start_ms,o.actual_end_ms,({visible}) AS visible FROM {override_source} WHERE o.scope_id=$1 AND o.occurrence_id=ANY($2)"),&[&scope.workspace_id(),&generated_ids]).map_err(storage)?);
    for row in overrides {
        let mut occurrence: PlanningOccurrence = decode(&row, "payload")?;
        values.retain(|(_, id), _| id != &occurrence.occurrence_id);
        if !field::<bool>(&row, "visible")? || occurrence.status==PlanningOccurrenceStatus::Deleted {
            continue;
        }
        let start = field::<i64>(&row, "actual_start_ms")?;
        if start < upper && field::<i64>(&row, "actual_end_ms")? > lower {
            occurrence.title.clone_from(
                &items
                    .get(&occurrence.series_id)
                    .ok_or_else(integrity)?
                    .title,
            );
            let tz=series.iter().find(|s|s.series_id==occurrence.series_id).ok_or_else(integrity)?.time_zone.as_str();
            apply_archive_status(&mut occurrence,tz,as_of)?;
            values.insert((start, occurrence.occurrence_id.clone()), occurrence);
        }
    }
    let mut occurrences: Vec<_> = values.into_values().filter(|value|match archive_filter {
        PlanningArchiveFilter::Active=>value.status!=PlanningOccurrenceStatus::Archived && value.status!=PlanningOccurrenceStatus::Deleted,
        PlanningArchiveFilter::Archived=>value.status==PlanningOccurrenceStatus::Archived,
        PlanningArchiveFilter::All=>value.status!=PlanningOccurrenceStatus::Deleted,
    }).collect();
    has_more |= occurrences.len() > limit;
    occurrences.truncate(limit);
    Ok((series, occurrences, has_more))
}

fn local_midnight(now:u64,time_zone:&str)->Result<i64,PlanningError> {
    let tz=zone(time_zone)?;
    let date=DateTime::from_timestamp_millis(signed(now)?).ok_or_else(integrity)?.with_timezone(&tz).date_naive();
    earliest(tz.from_local_datetime(&date.and_hms_opt(0,0,0).ok_or_else(integrity)?))
        .map(|v|v.timestamp_millis()).ok_or_else(||PlanningError::invalid("time_zone.date_boundary"))
}

fn apply_archive_status(value:&mut PlanningOccurrence,time_zone:&str,as_of:Option<u64>)->Result<(),PlanningError> {
    if matches!(value.status,PlanningOccurrenceStatus::Archived|PlanningOccurrenceStatus::Deleted) { return Ok(()); }
    if let Some(now)=as_of {
        if schedule_bounds(&value.schedule,time_zone)?.1<=local_midnight(now,time_zone)? {
            value.status=PlanningOccurrenceStatus::Archived;
        }
    }
    Ok(())
}

fn decode<T: serde::de::DeserializeOwned>(
    row: &postgres::Row,
    name: &str,
) -> Result<T, PlanningError> {
    serde_json::from_value(field(row, name)?).map_err(|_| integrity())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instant(value: &str) -> i64 {
        DateTime::parse_from_rfc3339(value)
            .expect("instant")
            .timestamp_millis()
    }

    #[test]
    fn occurrence_archive_boundary_uses_occupied_date_and_preserves_deleted_tombstones() {
        let mut occurrence=PlanningOccurrence {
            occurrence_id:"occurrence".into(),series_id:"series".into(),item_id:"event".into(),title:"Event".into(),
            kind:PlanningItemKind::Event,
            original_schedule:PlanningSchedule::AllDay {start_date:"2026-10-01".into(),end_date:"2026-10-02".into()},
            schedule:PlanningSchedule::AllDay {start_date:"2026-10-01".into(),end_date:"2026-10-02".into()},
            status:PlanningOccurrenceStatus::Pending,revision:0,
        };
        apply_archive_status(&mut occurrence,"Asia/Hong_Kong",Some(instant("2026-10-01T15:59:59Z") as u64)).unwrap();
        assert_eq!(occurrence.status,PlanningOccurrenceStatus::Pending);
        apply_archive_status(&mut occurrence,"Asia/Hong_Kong",Some(instant("2026-10-01T16:00:00Z") as u64)).unwrap();
        assert_eq!(occurrence.status,PlanningOccurrenceStatus::Archived);
        occurrence.status=PlanningOccurrenceStatus::Deleted;
        apply_archive_status(&mut occurrence,"Asia/Hong_Kong",Some(instant("2026-10-03T00:00:00Z") as u64)).unwrap();
        assert_eq!(occurrence.status,PlanningOccurrenceStatus::Deleted);
        occurrence.status=PlanningOccurrenceStatus::Pending;
        occurrence.schedule=PlanningSchedule::Timed {
            start_unix_ms:instant("2026-10-02T03:00:00Z"),
            end_unix_ms:instant("2026-10-02T04:00:00Z"),time_zone:"Asia/Hong_Kong".into(),
        };
        apply_archive_status(&mut occurrence,"Asia/Hong_Kong",Some(instant("2026-10-02T06:00:00Z") as u64)).unwrap();
        assert_eq!(occurrence.status,PlanningOccurrenceStatus::Pending,"same date after the event is still active");
        apply_archive_status(&mut occurrence,"Asia/Hong_Kong",Some(instant("2026-10-02T16:00:00Z") as u64)).unwrap();
        assert_eq!(occurrence.status,PlanningOccurrenceStatus::Archived);
    }
    fn daily() -> PlanningRecurrenceRule {
        PlanningRecurrenceRule::Interval {
            frequency: PlanningRepeatFrequency::Daily,
            interval: 1,
            weekdays: vec![],
            month_days: vec![],
            count: None,
            until_date: None,
        }
    }
    fn all_day(rule: PlanningRecurrenceRule, start: &str, end: &str) -> RecurrenceDefinition {
        RecurrenceDefinition {
            rule,
            anchor_schedule: PlanningSchedule::AllDay {
                start_date: start.into(),
                end_date: end.into(),
            },
            time_zone: "Etc/UTC".into(),
        }
    }

    #[test]
    fn closed_segment_restricts_starts_not_occupied_time() {
        let definition = all_day(
            PlanningRecurrenceRule::Interval {
                frequency: PlanningRepeatFrequency::Weekly,
                interval: 1,
                weekdays: vec![],
                month_days: vec![],
                count: None,
                until_date: None,
            },
            "2026-10-02",
            "2026-10-05",
        );
        let day = |date: &str| instant(&format!("{date}T00:00:00Z"));
        let starts = day("2026-10-02")..instant("2026-10-10T12:00:00Z");
        let expand = |window, include_overlapping| {
            expand_recurrence_in_start_range(
                &definition, window, starts.clone(), 20, include_overlapping,
            )
            .expect("closed segment")
            .schedules
        };
        let wide = expand(day("2026-10-09")..day("2026-10-23"), true);
        assert_eq!(wide.len(), 1, "subsequent starts are excluded");
        let narrow = day("2026-10-11")..day("2026-10-12");
        assert_eq!(expand(narrow.clone(), true), wide);
        assert!(expand(narrow, false).is_empty());
        assert!(expand(day("2026-10-12")..day("2026-10-13"), true).is_empty());
    }

    #[test]
    fn rrule_month_end_and_leap_year_are_not_clamped() {
        let rule = |frequency, month_days| PlanningRecurrenceRule::Interval {
            frequency,
            interval: 1,
            weekdays: vec![],
            month_days,
            count: None,
            until_date: None,
        };
        let monthly = all_day(
            rule(PlanningRepeatFrequency::Monthly, vec![31]),
            "2026-01-31",
            "2026-02-01",
        );
        let values = expand_recurrence(
            &monthly,
            instant("2026-01-01T00:00:00Z"),
            instant("2026-05-01T00:00:00Z"),
            10,
        )
        .expect("monthly");
        assert_eq!(values.schedules.len(), 2);
        assert!(
            matches!(&values.schedules[1],PlanningSchedule::AllDay {start_date,..} if start_date=="2026-03-31")
        );
        let last = all_day(
            rule(PlanningRepeatFrequency::Monthly, vec![-1]),
            "2026-01-31",
            "2026-02-01",
        );
        let values = expand_recurrence(
            &last,
            instant("2026-02-01T00:00:00Z"),
            instant("2026-03-01T00:00:00Z"),
            10,
        )
        .expect("last day");
        assert!(
            matches!(&values.schedules[0],PlanningSchedule::AllDay {start_date,..} if start_date=="2026-02-28")
        );
        let leap = all_day(
            rule(PlanningRepeatFrequency::Yearly, vec![]),
            "2024-02-29",
            "2024-03-01",
        );
        let values = expand_recurrence(
            &leap,
            instant("2024-01-01T00:00:00Z"),
            instant("2029-01-01T00:00:00Z"),
            10,
        )
        .expect("yearly");
        assert_eq!(values.schedules.len(), 2);
        assert!(
            matches!(&values.schedules[1],PlanningSchedule::AllDay {start_date,..} if start_date=="2028-02-29")
        );
    }

    #[test]
    fn weekly_selected_days_and_fixed_dates_preserve_exclusive_end() {
        let weekly = all_day(
            PlanningRecurrenceRule::Interval {
                frequency: PlanningRepeatFrequency::Weekly,
                interval: 1,
                weekdays: vec![PlanningWeekday::Mon, PlanningWeekday::Fri],
                month_days: vec![],
                count: None,
                until_date: Some("2026-10-12".into()),
            },
            "2026-10-02",
            "2026-10-03",
        );
        let output = expand_recurrence(
            &weekly,
            instant("2026-10-01T00:00:00Z"),
            instant("2026-10-13T00:00:00Z"),
            10,
        )
        .expect("weekly");
        assert_eq!(output.schedules.len(), 4);
        assert!(!output.has_more);
        let fixed = all_day(
            PlanningRecurrenceRule::FixedDates {
                dates: vec!["2026-10-02".into(), "2026-10-06".into()],
            },
            "2026-10-02",
            "2026-10-04",
        );
        let output = expand_recurrence(
            &fixed,
            instant("2026-10-03T00:00:00Z"),
            instant("2026-10-07T00:00:00Z"),
            10,
        )
        .expect("fixed overlap");
        assert_eq!(output.schedules.len(), 2);
        assert!(
            matches!(&output.schedules[1],PlanningSchedule::AllDay {end_date,..} if end_date=="2026-10-08")
        );
    }

    #[test]
    fn wall_clock_dst_gap_is_skipped_and_fold_uses_earlier_instant() {
        let make = |start: &str| RecurrenceDefinition {
            rule: daily(),
            anchor_schedule: PlanningSchedule::Timed {
                start_unix_ms: instant(start),
                end_unix_ms: instant(start) + 3_600_000,
                time_zone: "America/New_York".into(),
            },
            time_zone: "America/New_York".into(),
        };
        let values = expand_recurrence(
            &make("2026-03-07T02:30:00-05:00"),
            instant("2026-03-07T00:00:00-05:00"),
            instant("2026-03-10T00:00:00-04:00"),
            10,
        )
        .expect("gap");
        assert_eq!(values.schedules.len(), 2);
        assert!(
            matches!(&values.schedules[1],PlanningSchedule::Timed {start_unix_ms,..} if *start_unix_ms==instant("2026-03-09T02:30:00-04:00"))
        );
        let values = expand_recurrence(
            &make("2026-10-31T01:30:00-04:00"),
            instant("2026-11-01T00:00:00-04:00"),
            instant("2026-11-02T00:00:00-05:00"),
            10,
        )
        .expect("fold");
        assert_eq!(values.schedules.len(), 1);
        assert!(
            matches!(&values.schedules[0],PlanningSchedule::Timed {start_unix_ms,..} if *start_unix_ms==instant("2026-11-01T01:30:00-04:00"))
        );
    }

    #[test]
    fn elapsed_intervals_seek_far_history_and_occurrence_identity_is_stable() {
        let definition = RecurrenceDefinition {
            rule: PlanningRecurrenceRule::Interval {
                frequency: PlanningRepeatFrequency::Minutely,
                interval: 5,
                weekdays: vec![],
                month_days: vec![],
                count: None,
                until_date: None,
            },
            anchor_schedule: PlanningSchedule::Timed {
                start_unix_ms: instant("1970-01-01T00:00:00Z"),
                end_unix_ms: instant("1970-01-01T00:01:00Z"),
                time_zone: "Etc/UTC".into(),
            },
            time_zone: "Etc/UTC".into(),
        };
        let lower = instant("2026-10-01T12:01:00Z");
        let values =
            expand_recurrence(&definition, lower, lower + 3_600_000, 2).expect("elapsed seek");
        assert_eq!(values.schedules.len(), 2);
        assert!(values.has_more);
        assert!(
            matches!(&values.schedules[0],PlanningSchedule::Timed {start_unix_ms,..} if *start_unix_ms==instant("2026-10-01T12:05:00Z"))
        );
        let first = occurrence_id("series", &values.schedules[0]).expect("id");
        assert_eq!(
            first,
            occurrence_id("series", &values.schedules[0]).expect("same id")
        );
        assert_ne!(
            first,
            occurrence_id("series", &values.schedules[1]).expect("other id")
        );
    }

    #[test]
    fn count_counts_valid_dst_occurrences_and_fold_subranges_use_instants() {
        let start = instant("2026-03-07T02:30:00-05:00");
        let mut definition = RecurrenceDefinition {
            rule: daily(),
            anchor_schedule: PlanningSchedule::Timed {
                start_unix_ms: start,
                end_unix_ms: start + 60_000,
                time_zone: "America/New_York".into(),
            },
            time_zone: "America/New_York".into(),
        };
        if let PlanningRecurrenceRule::Interval { count, .. } = &mut definition.rule {
            *count = Some(3);
        }
        let values = expand_recurrence(
            &definition,
            instant("2026-03-07T00:00:00-05:00"),
            instant("2026-03-12T00:00:00-04:00"),
            10,
        )
        .expect("actual count");
        assert_eq!(values.schedules.len(), 3);
        assert!(
            matches!(&values.schedules[2],PlanningSchedule::Timed {start_unix_ms,..} if *start_unix_ms==instant("2026-03-10T02:30:00-04:00"))
        );
        let later = expand_recurrence(
            &definition,
            instant("2026-03-09T00:00:00-04:00"),
            instant("2026-03-12T00:00:00-04:00"),
            10,
        )
        .expect("count across queried range");
        assert_eq!(later.schedules.len(), 2);
        let fold = RecurrenceDefinition {
            rule: daily(),
            anchor_schedule: PlanningSchedule::Timed {
                start_unix_ms: instant("2026-10-31T01:30:00-04:00"),
                end_unix_ms: instant("2026-10-31T01:31:00-04:00"),
                time_zone: "America/New_York".into(),
            },
            time_zone: "America/New_York".into(),
        };
        let values = expand_recurrence(
            &fold,
            instant("2026-11-01T01:00:00-04:00"),
            instant("2026-11-01T01:15:00-05:00"),
            10,
        )
        .expect("fold instant range");
        assert_eq!(values.schedules.len(), 1);
    }

    #[test]
    fn elapsed_seek_preserves_subsecond_phase_without_double_adding_it() {
        let anchor = instant("2026-10-01T00:00:00Z") + 123;
        let definition = RecurrenceDefinition {
            rule: PlanningRecurrenceRule::Interval {
                frequency: PlanningRepeatFrequency::Minutely,
                interval: 5,
                weekdays: vec![],
                month_days: vec![],
                count: None,
                until_date: None,
            },
            anchor_schedule: PlanningSchedule::Timed {
                start_unix_ms: anchor,
                end_unix_ms: anchor + 60_000,
                time_zone: "Etc/UTC".into(),
            },
            time_zone: "Etc/UTC".into(),
        };
        let values = expand_recurrence(
            &definition,
            instant("2026-10-01T12:03:00Z"),
            instant("2026-10-01T12:10:00Z"),
            10,
        )
        .expect("milliseconds phase");
        assert!(
            matches!(&values.schedules[0],PlanningSchedule::Timed {start_unix_ms,..} if *start_unix_ms==instant("2026-10-01T12:05:00Z")+123)
        );
    }

    #[test]
    fn elapsed_subsecond_ranges_keep_inclusive_start_exclusive_end_and_count() {
        for (frequency, step) in [
            (PlanningRepeatFrequency::Minutely, 60_000),
            (PlanningRepeatFrequency::Hourly, 3_600_000),
        ] {
            for phase in [0, 1, 123, 692, 999] {
                let anchor = instant("2096-02-01T12:00:00Z") + phase;
                let definition = RecurrenceDefinition {
                    rule: PlanningRecurrenceRule::Interval {
                        frequency,
                        interval: 1,
                        weekdays: vec![],
                        month_days: vec![],
                        count: Some(2),
                        until_date: None,
                    },
                    anchor_schedule: PlanningSchedule::Timed {
                        start_unix_ms: anchor,
                        end_unix_ms: anchor + 1_000,
                        time_zone: "Etc/UTC".into(),
                    },
                    time_zone: "Etc/UTC".into(),
                };
                let starts = |lower, upper, overlapping| {
                    expand_recurrence_with_overlap(&definition, lower, upper, 10, overlapping)
                        .expect("elapsed subsecond range")
                        .schedules
                        .iter()
                        .map(|value| schedule_bounds(value, "Etc/UTC").expect("bounds").0)
                        .collect::<Vec<_>>()
                };
                assert_eq!(
                    starts(anchor, anchor + 3 * step, false),
                    vec![anchor, anchor + step],
                    "{frequency:?} phase {phase} must retain both COUNT occurrences"
                );
                assert!(starts(anchor - 1, anchor, false).is_empty());
                assert_eq!(starts(anchor, anchor + 1, false), vec![anchor]);
                assert!(starts(anchor + 1, anchor + step, false).is_empty());
                assert_eq!(
                    starts(anchor + step, anchor + step + 1, false),
                    vec![anchor + step]
                );
                assert!(starts(anchor + step + 1, anchor + 3 * step, false).is_empty());
                assert_eq!(starts(anchor + 999, anchor + 1_000, true), vec![anchor]);
                assert!(starts(anchor + 1_000, anchor + 1_001, true).is_empty());

                let truncated = expand_recurrence_with_overlap(
                    &definition,
                    anchor,
                    anchor + 3 * step,
                    1,
                    false,
                )
                .expect("limited elapsed range");
                assert_eq!(
                    truncated.schedules,
                    vec![definition.anchor_schedule.clone()]
                );
                assert!(truncated.has_more);
                let exclusive =
                    expand_recurrence_with_overlap(&definition, anchor, anchor + step, 1, false)
                        .expect("exclusive elapsed range");
                assert_eq!(exclusive.schedules, vec![definition.anchor_schedule]);
                assert!(!exclusive.has_more);
            }
        }
    }

    #[test]
    fn elapsed_subsecond_until_date_includes_last_day_without_next_day_occurrences() {
        for (frequency, step) in [
            (PlanningRepeatFrequency::Minutely, 60_000),
            (PlanningRepeatFrequency::Hourly, 3_600_000),
        ] {
            let anchor = instant("2096-02-01T23:59:59.692Z");
            let definition = RecurrenceDefinition {
                rule: PlanningRecurrenceRule::Interval {
                    frequency,
                    interval: 1,
                    weekdays: vec![],
                    month_days: vec![],
                    count: None,
                    until_date: Some("2096-02-01".into()),
                },
                anchor_schedule: PlanningSchedule::Timed {
                    start_unix_ms: anchor,
                    end_unix_ms: anchor + 1_000,
                    time_zone: "Etc/UTC".into(),
                },
                time_zone: "Etc/UTC".into(),
            };
            let values =
                expand_recurrence_with_overlap(&definition, anchor, anchor + 2 * step, 10, false)
                    .expect("last day inclusive");
            assert_eq!(values.schedules, vec![definition.anchor_schedule.clone()]);
            assert!(!values.has_more);
            let later = expand_recurrence_with_overlap(
                &definition,
                anchor + 1,
                anchor + 2 * step,
                10,
                false,
            )
            .expect("after last occurrence");
            assert!(later.schedules.is_empty());
            assert!(!later.has_more);
        }
    }

    #[test]
    fn unsafe_or_inapplicable_rule_shapes_fail_before_materialization() {
        let mut definition = all_day(daily(), "2026-10-01", "2026-10-02");
        definition.rule = PlanningRecurrenceRule::Interval {
            frequency: PlanningRepeatFrequency::Hourly,
            interval: 1,
            weekdays: vec![],
            month_days: vec![],
            count: None,
            until_date: None,
        };
        assert!(validate_definition(&definition).is_err());
        assert!(
            PlanningRecurrenceRule::Interval {
                frequency: PlanningRepeatFrequency::Daily,
                interval: 0,
                weekdays: vec![],
                month_days: vec![],
                count: None,
                until_date: None
            }
            .validate()
            .is_err()
        );
    }
}
