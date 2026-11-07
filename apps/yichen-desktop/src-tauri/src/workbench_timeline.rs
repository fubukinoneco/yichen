//! Content-free, bounded task timing events shared by native diagnostic views.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const MAX_WINDOW_MS: u64 = 1_800_000;
const EVENT_CAPACITY: usize = 128;
const STAGE_CAPACITY: usize = 32;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct TimelineEvent {
    sequence: u64,
    stage: String,
    offset_ms: u64,
    occurred_at_unix_ms: u64,
    caller: String,
    attempt_ordinal: Option<u64>,
    aggregate_count: u64,
    outcome: String,
    block_reason_code: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct StageCount {
    stage: String,
    count: u64,
    first_offset_ms: u64,
    last_offset_ms: u64,
    last_occurred_at_unix_ms: u64,
    last_caller: String,
    last_outcome: String,
    last_block_reason_code: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct TimelineProjection {
    schema_version: String,
    state: String,
    started_at_unix_ms: u64,
    completed_at_unix_ms: Option<u64>,
    events: Vec<TimelineEvent>,
    stage_counts: Vec<StageCount>,
    dropped_event_count: u64,
    truncated: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct TaskTimeline {
    started: Instant,
    window: Duration,
    projection: TimelineProjection,
}

impl TaskTimeline {
    pub(crate) fn new(window: Duration) -> Self {
        Self {
            started: Instant::now(),
            window,
            projection: TimelineProjection {
                schema_version: "1.0".into(),
                state: "capturing".into(),
                started_at_unix_ms: unix_ms(),
                completed_at_unix_ms: None,
                events: Vec::new(),
                stage_counts: Vec::new(),
                dropped_event_count: 0,
                truncated: false,
            },
        }
    }

    pub(crate) fn active(&self) -> bool {
        self.started.elapsed() < self.window
    }

    pub(crate) fn retained(&self) -> bool {
        self.started.elapsed() < self.window + Duration::from_secs(600)
    }

    pub(crate) fn record(
        &mut self,
        stage: &'static str,
        outcome: &'static str,
        code: Option<&str>,
        retain_event: bool,
    ) {
        if !self.active() {
            return;
        }
        let offset = self.started.elapsed().as_millis() as u64;
        let now = unix_ms();
        let projection = &mut self.projection;
        let index = match projection
            .stage_counts
            .iter()
            .position(|item| item.stage == stage)
        {
            Some(index) => index,
            None if projection.stage_counts.len() < STAGE_CAPACITY => {
                projection.stage_counts.push(StageCount {
                    stage: stage.into(),
                    count: 0,
                    first_offset_ms: offset,
                    last_offset_ms: offset,
                    last_occurred_at_unix_ms: now,
                    last_caller: "beichen_desktop".into(),
                    last_outcome: outcome.into(),
                    last_block_reason_code: code.map(str::to_owned),
                });
                projection.stage_counts.len() - 1
            }
            None => {
                projection.truncated = true;
                projection.dropped_event_count = projection.dropped_event_count.saturating_add(1);
                return;
            }
        };
        let count = &mut projection.stage_counts[index];
        count.count = count.count.saturating_add(1);
        count.last_offset_ms = offset;
        count.last_occurred_at_unix_ms = now;
        count.last_outcome = outcome.into();
        count.last_block_reason_code = code.map(str::to_owned);
        if !retain_event {
            return;
        }
        let sequence = projection
            .events
            .last()
            .map_or(1, |event| event.sequence + 1);
        if projection.events.len() == EVENT_CAPACITY {
            projection.events.remove(0);
            projection.dropped_event_count = projection.dropped_event_count.saturating_add(1);
            projection.truncated = true;
        }
        projection.events.push(TimelineEvent {
            sequence,
            stage: stage.into(),
            offset_ms: offset,
            occurred_at_unix_ms: now,
            caller: "beichen_desktop".into(),
            attempt_ordinal: None,
            aggregate_count: count.count,
            outcome: outcome.into(),
            block_reason_code: code.map(str::to_owned),
        });
    }

    pub(crate) fn projection(&self) -> TimelineProjection {
        let mut projection = self.projection.clone();
        if !self.active() {
            projection.state = "expired".into();
            projection.completed_at_unix_ms =
                Some(projection.started_at_unix_ms + self.window.as_millis() as u64);
        }
        projection
    }
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(crate) fn project_timeline(value: &Value) -> Result<Value, &'static str> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    const INVALID: &str = "agent.timing_response_invalid";
    let projection: TimelineProjection =
        serde_json::from_value(value.clone()).map_err(|_| INVALID)?;
    let code = diagnostic_code;
    if projection.schema_version != "1.0"
        || !matches!(
            projection.state.as_str(),
            "capturing" | "complete" | "expired"
        )
        || projection.events.len() > EVENT_CAPACITY
        || projection.stage_counts.len() > STAGE_CAPACITY
        || projection.events.iter().any(|event| {
            event.offset_ms > MAX_WINDOW_MS
                || !code(&event.stage)
                || !code(&event.caller)
                || !code(&event.outcome)
                || event
                    .block_reason_code
                    .as_deref()
                    .is_some_and(|value| !code(value))
        })
        || projection.stage_counts.iter().any(|count| {
            count.first_offset_ms > count.last_offset_ms
                || count.last_offset_ms > MAX_WINDOW_MS
                || !code(&count.stage)
                || !code(&count.last_caller)
                || !code(&count.last_outcome)
                || count
                    .last_block_reason_code
                    .as_deref()
                    .is_some_and(|value| !code(value))
        })
    {
        return Err(INVALID);
    }
    serde_json::to_value(projection).map_err(|_| INVALID)
}

pub(crate) fn diagnostic_code(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 96
        && text.as_bytes()[0].is_ascii_lowercase()
        && text.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-' | b'.')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeline_keeps_tail_and_full_counts_without_extending_capture() {
        let mut timeline = TaskTimeline::new(Duration::from_millis(1_200_000));
        for _ in 0..200 {
            timeline.record("delivery.pull", "begin", None, true);
        }
        let projected = serde_json::to_value(timeline.projection()).expect("expected a value in test timeline keeps tail and full counts without extending capture");
        assert_eq!(projected["events"].as_array().expect("expected a value in test timeline keeps tail and full counts without extending capture").len(), 128);
        assert_eq!(projected["stage_counts"][0]["count"], 200);
        assert_eq!(projected["dropped_event_count"], 72);
        assert_eq!(projected["events"][0]["sequence"], 73);
        assert!(project_timeline(&projected).is_ok());
        timeline.started -= Duration::from_secs(1_201);
        timeline.record("delivery.pull", "begin", None, true);
        assert_eq!(timeline.projection().stage_counts[0].count, 200);
        assert_eq!(timeline.projection().state, "expired");
        assert!(timeline.retained());
    }
}
