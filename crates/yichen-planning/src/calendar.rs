use chrono::{DateTime, Datelike, LocalResult, NaiveDate, NaiveDateTime, Offset, TimeZone};
use chrono_tz::Tz;
use yichen_contracts::{
    PlanningDateRange, PlanningItem, PlanningLocalTimeCandidate, PlanningLocalTimeResolveRequest,
    PlanningLocalTimeResolveResult, PlanningSchedule,
};

use crate::{PlanningError, PlanningErrorKind};

const DAY_MS: i64 = 86_400_000;

pub fn resolve_local_time(
    request: PlanningLocalTimeResolveRequest,
) -> Result<PlanningLocalTimeResolveResult, PlanningError> {
    request.validate()?;
    let format = if request.local_date_time.len() == 16 {
        "%Y-%m-%dT%H:%M"
    } else {
        "%Y-%m-%dT%H:%M:%S"
    };
    let local = NaiveDateTime::parse_from_str(&request.local_date_time, format)
        .map_err(|_| PlanningError::invalid("local_date_time"))?;
    if local.year() < 1
        || local.year() > 9999
        || local.format(format).to_string() != request.local_date_time
    {
        return Err(PlanningError::invalid("local_date_time"));
    }
    let candidate = |value: DateTime<Tz>| PlanningLocalTimeCandidate {
        unix_ms: value.timestamp_millis(),
        offset_seconds: value.offset().fix().local_minus_utc(),
    };
    Ok(
        match zone(&request.time_zone)?.from_local_datetime(&local) {
            LocalResult::Single(value) => PlanningLocalTimeResolveResult::Unique {
                candidate: candidate(value),
            },
            LocalResult::Ambiguous(first, second) => {
                let mut candidates = vec![candidate(first), candidate(second)];
                candidates.sort_by_key(|value| value.unix_ms);
                PlanningLocalTimeResolveResult::Ambiguous { candidates }
            }
            LocalResult::None => PlanningLocalTimeResolveResult::Nonexistent,
        },
    )
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CalendarProjection {
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    pub sort_value: i64,
}

#[derive(Clone, Debug)]
pub(crate) struct ResolvedRange {
    pub start_ms: i64,
    pub end_ms: i64,
}

pub(crate) fn date(value: &str, field: &'static str) -> Result<NaiveDate, PlanningError> {
    let parsed =
        NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| PlanningError::invalid(field))?;
    if parsed.year() < 1 || parsed.year() > 9999 || parsed.format("%Y-%m-%d").to_string() != value {
        return Err(PlanningError::invalid(field));
    }
    Ok(parsed)
}

pub(crate) fn zone(value: &str) -> Result<Tz, PlanningError> {
    value
        .parse::<Tz>()
        .map_err(|_| PlanningError::invalid("time_zone"))
}

pub(crate) fn resolve_range(range: &PlanningDateRange) -> Result<ResolvedRange, PlanningError> {
    range.validate()?;
    let start = date(&range.start_date, "range.start_date")?;
    let end = date(&range.end_date, "range.end_date")?;
    let zone = zone(&range.time_zone)?;
    let midnight = |value: NaiveDate| {
        value
            .and_hms_opt(0, 0, 0)
            .and_then(|value| zone.from_local_datetime(&value).single())
            .map(|value| value.timestamp_millis())
            .ok_or_else(|| PlanningError::invalid("range.time_zone_boundary"))
    };
    Ok(ResolvedRange {
        start_ms: midnight(start)?,
        end_ms: midnight(end)?,
    })
}

pub(crate) fn validate_schedule(schedule: &PlanningSchedule) -> Result<(), PlanningError> {
    schedule.validate()?;
    match schedule {
        PlanningSchedule::AllDay {
            start_date,
            end_date,
        } => {
            date(start_date, "schedule.start_date")?;
            date(end_date, "schedule.end_date")?;
        }
        PlanningSchedule::Timed {
            start_unix_ms,
            end_unix_ms,
            time_zone,
        } => {
            zone(time_zone)?;
            for value in [start_unix_ms, end_unix_ms] {
                let instant = DateTime::from_timestamp_millis(*value)
                    .ok_or_else(|| PlanningError::invalid("schedule"))?;
                if instant.year() < 1 || instant.year() > 9999 {
                    return Err(PlanningError::invalid("schedule"));
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_item(item: &PlanningItem) -> Result<(), PlanningError> {
    item.validate()?;
    if let Some(schedule) = &item.schedule {
        validate_schedule(schedule)?;
    }
    if let Some(task_date) = &item.task_date {
        date(task_date, "task_date")?;
    }
    Ok(())
}

pub(crate) fn projection(item: &PlanningItem) -> Result<CalendarProjection, PlanningError> {
    let mut result = CalendarProjection {
        sort_value: i64::MAX,
        ..CalendarProjection::default()
    };
    match &item.schedule {
        Some(PlanningSchedule::AllDay {
            start_date,
            end_date,
        }) => {
            result.sort_value = date_sort_value(start_date)?;
            result.start_date = Some(start_date.clone());
            result.end_date = Some(end_date.clone());
        }
        Some(PlanningSchedule::Timed {
            start_unix_ms,
            end_unix_ms,
            ..
        }) => {
            result.start_ms = Some(*start_unix_ms);
            result.end_ms = Some(*end_unix_ms);
            result.sort_value = result
                .start_ms
                .ok_or_else(|| PlanningError::new(PlanningErrorKind::StorageIntegrity))?;
        }
        None => {}
    }
    if let Some(task_date) = &item.task_date {
        result.sort_value = date_sort_value(task_date)?;
    }
    Ok(result)
}

fn date_sort_value(value: &str) -> Result<i64, PlanningError> {
    let parsed = date(value, "date")?;
    let epoch = NaiveDate::from_ymd_opt(1970, 1, 1)
        .ok_or_else(|| PlanningError::new(PlanningErrorKind::StorageIntegrity))?;
    parsed
        .signed_duration_since(epoch)
        .num_days()
        .checked_mul(DAY_MS)
        .ok_or_else(|| PlanningError::invalid("date"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gregorian_dates_are_checked_by_chrono() {
        assert!(date("2024-02-29", "date").is_ok());
        assert!(date("2026-02-29", "date").is_err());
        assert!(date("2026-2-01", "date").is_err());
    }
    #[test]
    fn daily_range_observes_dst_without_forcing_twenty_four_hours() {
        let resolved = resolve_range(&PlanningDateRange {
            start_date: "2026-03-08".into(),
            end_date: "2026-03-09".into(),
            time_zone: "America/New_York".into(),
        })
        .expect("valid range");
        assert_eq!(resolved.end_ms - resolved.start_ms, 23 * 3_600_000);
        assert!(zone("Not/AZone").is_err());
    }
    #[test]
    fn skipped_local_date_is_not_silently_moved() {
        assert!(
            resolve_range(&PlanningDateRange {
                start_date: "2011-12-30".into(),
                end_date: "2011-12-31".into(),
                time_zone: "Pacific/Apia".into()
            })
            .is_err()
        );
    }
    #[test]
    fn local_clock_resolution_exposes_ambiguity_and_gaps() {
        let request = |value: &str| PlanningLocalTimeResolveRequest {
            local_date_time: value.into(),
            time_zone: "America/New_York".into(),
        };
        assert!(matches!(
            resolve_local_time(request("2026-03-08T02:30")).expect("valid syntax"),
            PlanningLocalTimeResolveResult::Nonexistent
        ));
        let PlanningLocalTimeResolveResult::Ambiguous { candidates } =
            resolve_local_time(request("2026-11-01T01:30")).expect("valid syntax")
        else {
            panic!("ambiguous local clock");
        };
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[1].unix_ms - candidates[0].unix_ms, 3_600_000);
        assert!(matches!(
            resolve_local_time(request("2026-10-01T14:30:00")).expect("valid syntax"),
            PlanningLocalTimeResolveResult::Unique { .. }
        ));
    }

    #[test]
    fn historical_instants_and_calendar_validation_agree() {
        let PlanningLocalTimeResolveResult::Unique { candidate } =
            resolve_local_time(PlanningLocalTimeResolveRequest {
                local_date_time: "1969-12-31T10:00".into(),
                time_zone: "Etc/UTC".into(),
            })
            .expect("historical wall time")
        else {
            panic!("unique local clock");
        };
        assert!(candidate.unix_ms < 0);
        assert!(
            validate_schedule(&PlanningSchedule::Timed {
                start_unix_ms: candidate.unix_ms,
                end_unix_ms: candidate.unix_ms + 3_600_000,
                time_zone: "Etc/UTC".into(),
            })
            .is_ok()
        );
        assert!(
            resolve_local_time(PlanningLocalTimeResolveRequest {
                local_date_time: "2026-02-29T12:00".into(),
                time_zone: "Etc/UTC".into(),
            })
            .is_err()
        );
    }
}
