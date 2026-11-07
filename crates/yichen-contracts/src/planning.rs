use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::validation::validate_identifier;
use crate::{ContractValidationError, PageRequest, RevisionedWritePrecondition};

pub const PLANNING_MAX_TITLE_BYTES: usize = 1_024;
pub const PLANNING_MAX_NOTES_BYTES: usize = 16_384;
pub const PLANNING_MAX_PAGE_SIZE: u32 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PlanningItemKind {
    Event,
    Task,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PlanningTaskStatus {
    #[default]
    Todo,
    InProgress,
    Completed,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PlanningArchiveFilter {
    #[default]
    Active,
    Archived,
    All,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum PlanningSchedule {
    AllDay {
        start_date: String,
        end_date: String,
    },
    Timed {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        start_unix_ms: i64,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        end_unix_ms: i64,
        time_zone: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningDateRange {
    pub start_date: String,
    pub end_date: String,
    pub time_zone: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningLocalTimeResolveRequest {
    pub local_date_time: String,
    pub time_zone: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningLocalTimeCandidate {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub unix_ms: i64,
    pub offset_seconds: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PlanningLocalTimeResolveResult {
    Unique {
        candidate: PlanningLocalTimeCandidate,
    },
    Ambiguous {
        candidates: Vec<PlanningLocalTimeCandidate>,
    },
    Nonexistent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningItem {
    pub item_id: String,
    pub kind: PlanningItemKind,
    pub title: String,
    #[serde(default)]
    pub body: String,
    pub notes: String,
    pub schedule: Option<PlanningSchedule>,
    pub task_status: Option<PlanningTaskStatus>,
    pub parent_task_id: Option<String>,
    pub task_date: Option<String>,
    pub task_has_children: bool,
    pub effectively_archived: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub completed_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub archived_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningItemSummary {
    pub item_id: String,
    pub kind: PlanningItemKind,
    pub title: String,
    pub body_preview: String,
    pub notes_preview: String,
    pub schedule: Option<PlanningSchedule>,
    pub task_status: Option<PlanningTaskStatus>,
    pub parent_task_id: Option<String>,
    pub task_date: Option<String>,
    pub task_has_children: bool,
    pub effectively_archived: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub completed_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub archived_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningListFilters {
    #[serde(default)]
    pub kinds: Vec<PlanningItemKind>,
    #[serde(default)]
    pub task_statuses: Vec<PlanningTaskStatus>,
    #[serde(default)]
    pub archive: PlanningArchiveFilter,
    #[serde(default)]
    pub parent_task_id: Option<String>,
    #[serde(default)]
    pub roots_only: bool,
    #[serde(default)]
    pub undated_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningCalendarListRequest {
    pub range: PlanningDateRange,
    pub page: PageRequest,
    #[serde(default)]
    pub filters: PlanningListFilters,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningItemsListRequest {
    pub page: PageRequest,
    #[serde(default)]
    pub filters: PlanningListFilters,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningTaskProgress {
    pub task_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub total_leaf_tasks: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub completed_leaf_tasks: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningListResult {
    pub items: Vec<PlanningItemSummary>,
    pub next_cursor: Option<String>,
    pub task_progress: Vec<PlanningTaskProgress>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub change_cursor: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningItemGetRequest {
    pub item_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningItemGetResult {
    pub item: PlanningItem,
    pub task_progress: Option<PlanningTaskProgress>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub change_cursor: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningTaskTreeGetRequest {
    pub task_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningTaskTreeGetResult {
    pub root_task_id: String,
    pub items: Vec<PlanningItem>,
    pub task_progress: Vec<PlanningTaskProgress>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub change_cursor: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningInspectRequest {
    pub range: PlanningDateRange,
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningInspectResult {
    pub range: PlanningDateRange,
    pub calendar: PlanningListResult,
    pub tasks: PlanningListResult,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub change_cursor: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningEventCreateRequest {
    pub mutation_id: String,
    pub title: String,
    #[serde(default)]
    pub notes: String,
    pub schedule: PlanningSchedule,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningEventUpdateRequest {
    pub mutation_id: String,
    pub precondition: RevisionedWritePrecondition,
    pub title: String,
    pub notes: String,
    pub schedule: PlanningSchedule,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningTaskCreateRequest {
    pub mutation_id: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub parent_task_id: Option<String>,
    #[serde(default)]
    pub task_date: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningTaskUpdateRequest {
    pub mutation_id: String,
    pub precondition: RevisionedWritePrecondition,
    pub title: String,
    pub body: String,
    pub notes: String,
    #[serde(deserialize_with = "required_option")]
    pub parent_task_id: Option<String>,
    #[serde(deserialize_with = "required_option")]
    pub task_date: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningTaskCompleteRequest {
    pub mutation_id: String,
    pub precondition: RevisionedWritePrecondition,
    pub completed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningArchiveRequest {
    pub mutation_id: String,
    pub precondition: RevisionedWritePrecondition,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningRestoreRequest {
    pub mutation_id: String,
    pub precondition: RevisionedWritePrecondition,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningItemDeleteRequest {
    pub mutation_id: String,
    pub precondition: RevisionedWritePrecondition,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PlanningMutationAction {
    EventCreate,
    EventUpdate,
    TaskCreate,
    TaskUpdate,
    TaskComplete,
    ItemArchive,
    ItemRestore,
    ItemDelete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningOperationReceipt {
    pub mutation_id: String,
    pub action: PlanningMutationAction,
    pub item: PlanningItem,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub change_cursor: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub committed_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningMutationResult {
    pub receipt: PlanningOperationReceipt,
    pub replayed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningOperationGetRequest {
    pub mutation_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningOperationGetResult {
    pub receipt: Option<PlanningOperationReceipt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningChanged {
    pub workspace_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub change_cursor: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PlanningRepeatFrequency {
    Minutely,
    Hourly,
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PlanningWeekday {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum PlanningRecurrenceRule {
    Interval {
        frequency: PlanningRepeatFrequency,
        interval: u16,
        #[serde(default)]
        weekdays: Vec<PlanningWeekday>,
        #[serde(default)]
        month_days: Vec<i8>,
        #[serde(default)]
        count: Option<u32>,
        #[serde(default)]
        until_date: Option<String>,
    },
    FixedDates {
        dates: Vec<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PlanningRecurrenceState {
    Active,
    Paused,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningRecurrenceSeries {
    pub series_id: String,
    pub item_id: String,
    pub rule: PlanningRecurrenceRule,
    pub anchor_schedule: PlanningSchedule,
    pub time_zone: String,
    pub state: PlanningRecurrenceState,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PlanningOccurrenceStatus {
    Pending,
    Skipped,
    Archived,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningOccurrence {
    pub occurrence_id: String,
    pub series_id: String,
    pub item_id: String,
    pub title: String,
    pub kind: PlanningItemKind,
    pub original_schedule: PlanningSchedule,
    pub schedule: PlanningSchedule,
    pub status: PlanningOccurrenceStatus,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningRecurrenceSetRequest {
    pub mutation_id: String,
    pub item_id: String,
    #[serde(deserialize_with = "required_option")]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub expected_series_revision: Option<u64>,
    pub rule: PlanningRecurrenceRule,
    pub anchor_schedule: PlanningSchedule,
    pub time_zone: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningRecurrenceStateRequest {
    pub mutation_id: String,
    pub series_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub state: PlanningRecurrenceState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningRecurrenceListRequest {
    pub range: PlanningDateRange,
    pub limit: u32,
    #[serde(default)]
    pub item_id: Option<String>,
    #[serde(default)]
    pub archive: PlanningArchiveFilter,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningRecurrenceListResult {
    pub series: Vec<PlanningRecurrenceSeries>,
    pub occurrences: Vec<PlanningOccurrence>,
    pub has_more: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub change_cursor: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningRecurrencePreviewRequest {
    pub rule: PlanningRecurrenceRule,
    pub anchor_schedule: PlanningSchedule,
    pub time_zone: String,
    pub range: PlanningDateRange,
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningRecurrencePreviewResult {
    pub schedules: Vec<PlanningSchedule>,
    pub has_more: bool,
    pub warning_codes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PlanningOccurrenceAction {
    Reopen,
    Skip,
    Reschedule,
    Archive,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PlanningOccurrenceChangeRequest {
    pub mutation_id: String,
    pub series_id: String,
    pub occurrence_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub action: PlanningOccurrenceAction,
    // The original schedule authenticates a virtual occurrence without trusting an arbitrary ID.
    pub original_schedule: PlanningSchedule,
    #[serde(deserialize_with = "required_option")]
    pub schedule: Option<PlanningSchedule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PlanningScheduleOperationValue {
    Series {
        series: PlanningRecurrenceSeries,
    },
    Occurrence {
        occurrence: PlanningOccurrence,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningScheduleOperationReceipt {
    pub mutation_id: String,
    pub operation: String,
    pub result: PlanningScheduleOperationValue,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub change_cursor: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub committed_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningScheduleMutationResult {
    pub receipt: PlanningScheduleOperationReceipt,
    pub replayed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PlanningScheduleOperationGetResult {
    pub receipt: Option<PlanningScheduleOperationReceipt>,
}

impl PlanningItem {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        identifier("item_id", &self.item_id)?;
        text(&self.title, &self.notes)?;
        body(&self.body)?;
        if self.revision == 0
            || self.created_at_unix_ms == 0
            || self.updated_at_unix_ms < self.created_at_unix_ms
            || self
                .archived_at_unix_ms
                .is_some_and(|value| value < self.created_at_unix_ms)
        {
            return Err(invalid("item", "contains invalid revision or timestamps"));
        }
        if self.archived_at_unix_ms.is_some() && !self.effectively_archived {
            return Err(invalid("effectively_archived", "must include the item's own archive state"));
        }
        if let Some(schedule) = &self.schedule {
            schedule.validate()?;
        }
        match self.kind {
            PlanningItemKind::Task => {
                let status = self
                    .task_status
                    .ok_or_else(|| invalid("task_status", "is required for a task"))?;
                task_fields(self.parent_task_id.as_deref(), self.task_date.as_deref())?;
                if self.schedule.is_some() || self.parent_task_id.as_ref() == Some(&self.item_id) {
                    return Err(invalid("task", "tasks cannot occupy time or parent themselves"));
                }
                if status == PlanningTaskStatus::InProgress && !self.task_has_children {
                    return Err(invalid("task_status", "partial progress is derived only for a parent"));
                }
                if (status == PlanningTaskStatus::Completed) != self.completed_at_unix_ms.is_some()
                    || self
                        .completed_at_unix_ms
                        .is_some_and(|value| value < self.created_at_unix_ms)
                {
                    return Err(invalid(
                        "completed_at_unix_ms",
                        "must identify the task completion",
                    ));
                }
            }
            PlanningItemKind::Event => {
                if !self.body.is_empty() || self.task_status.is_some()
                    || self.parent_task_id.is_some()
                    || self.task_date.is_some()
                    || self.task_has_children
                    || self.completed_at_unix_ms.is_some()
                {
                    return Err(invalid("item", "contains fields belonging to a task"));
                }
                if self.schedule.is_none() {
                    return Err(invalid(
                        "schedule",
                        "events require a schedule",
                    ));
                }
            }
        }
        Ok(())
    }
}

impl PlanningSchedule {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::AllDay {
                start_date,
                end_date,
            } => {
                date_shape("schedule.start_date", start_date)?;
                date_shape("schedule.end_date", end_date)?;
                if start_date >= end_date {
                    return Err(invalid(
                        "schedule",
                        "requires an exclusive end after its start",
                    ));
                }
            }
            Self::Timed {
                start_unix_ms,
                end_unix_ms,
                time_zone,
            } => {
                if end_unix_ms <= start_unix_ms {
                    return Err(invalid(
                        "schedule",
                        "requires a supported positive duration",
                    ));
                }
                zone_shape(time_zone)?;
            }
        }
        Ok(())
    }
}

impl PlanningDateRange {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        date_shape("range.start_date", &self.start_date)?;
        date_shape("range.end_date", &self.end_date)?;
        zone_shape(&self.time_zone)?;
        if self.start_date >= self.end_date {
            return Err(invalid(
                "range",
                "requires an exclusive end after its start",
            ));
        }
        Ok(())
    }
}

impl PlanningLocalTimeResolveRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if !matches!(self.local_date_time.len(), 16 | 19) || !self.local_date_time.is_ascii() {
            return Err(invalid(
                "local_date_time",
                "must use YYYY-MM-DDTHH:mm or YYYY-MM-DDTHH:mm:ss",
            ));
        }
        zone_shape(&self.time_zone)
    }
}

impl PlanningListFilters {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.kinds.iter().copied().collect::<BTreeSet<_>>().len() != self.kinds.len()
            || self
                .task_statuses
                .iter()
                .copied()
                .collect::<BTreeSet<_>>()
                .len()
                != self.task_statuses.len()
        {
            return Err(invalid("filters", "must not contain duplicate values"));
        }
        if let Some(parent_id) = &self.parent_task_id {
            identifier("filters.parent_task_id", parent_id)?;
            if self.roots_only {
                return Err(invalid("filters", "root and child filters are mutually exclusive"));
            }
        }
        Ok(())
    }
}

impl PlanningCalendarListRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.range.validate()?;
        page(&self.page)?;
        self.filters.validate()
    }
}
impl PlanningItemsListRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        page(&self.page)?;
        self.filters.validate()
    }
}
impl PlanningItemGetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        identifier("item_id", &self.item_id)
    }
}
impl PlanningTaskTreeGetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        identifier("task_id", &self.task_id)
    }
}
impl PlanningInspectRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.range.validate()?;
        if self.limit == 0 || self.limit > 20 {
            return Err(invalid(
                "limit",
                "must be between one and twenty summary items per branch",
            ));
        }
        Ok(())
    }
}
impl PlanningEventCreateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        mutation(&self.mutation_id)?;
        text(&self.title, &self.notes)?;
        self.schedule.validate()
    }
}
impl PlanningEventUpdateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        mutation(&self.mutation_id)?;
        precondition(&self.precondition)?;
        text(&self.title, &self.notes)?;
        self.schedule.validate()
    }
}
impl PlanningTaskCreateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        mutation(&self.mutation_id)?;
        text(&self.title, &self.notes)?;
        body(&self.body)?;
        task_fields(self.parent_task_id.as_deref(), self.task_date.as_deref())
    }
}
impl PlanningTaskUpdateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        mutation(&self.mutation_id)?;
        precondition(&self.precondition)?;
        text(&self.title, &self.notes)?;
        body(&self.body)?;
        task_fields(self.parent_task_id.as_deref(), self.task_date.as_deref())
    }
}
impl PlanningTaskCompleteRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        mutation(&self.mutation_id)?;
        precondition(&self.precondition)
    }
}
impl PlanningArchiveRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        mutation(&self.mutation_id)?;
        precondition(&self.precondition)
    }
}
impl PlanningRestoreRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        mutation(&self.mutation_id)?;
        precondition(&self.precondition)
    }
}
impl PlanningItemDeleteRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        mutation(&self.mutation_id)?;
        precondition(&self.precondition)
    }
}
impl PlanningOperationGetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        mutation(&self.mutation_id)
    }
}

impl PlanningRecurrenceRule {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Interval {
                frequency,
                interval,
                weekdays,
                month_days,
                count,
                until_date,
            } => {
                if *interval == 0 || count.is_some_and(|value| value == 0) {
                    return Err(invalid("rule", "requires a positive interval and count"));
                }
                if count.is_some() && until_date.is_some() {
                    return Err(invalid(
                        "rule",
                        "count and until_date are mutually exclusive",
                    ));
                }
                if weekdays.len() > 7
                    || weekdays.iter().copied().collect::<BTreeSet<_>>().len() != weekdays.len()
                    || month_days.len() > 62
                    || month_days.iter().copied().collect::<BTreeSet<_>>().len() != month_days.len()
                    || month_days
                        .iter()
                        .any(|value| *value == 0 || !(-31..=31).contains(value))
                {
                    return Err(invalid(
                        "rule",
                        "contains invalid or duplicate day selections",
                    ));
                }
                if !month_days.is_empty()
                    && !matches!(
                        frequency,
                        PlanningRepeatFrequency::Monthly | PlanningRepeatFrequency::Yearly
                    )
                    || !weekdays.is_empty()
                        && matches!(
                            frequency,
                            PlanningRepeatFrequency::Hourly | PlanningRepeatFrequency::Minutely
                        )
                {
                    return Err(invalid(
                        "rule",
                        "day selections do not apply to an elapsed interval",
                    ));
                }
                if let Some(value) = until_date {
                    date_shape("rule.until_date", value)?;
                }
            }
            Self::FixedDates { dates } => {
                if dates.is_empty()
                    || dates.len() > 1_000
                    || dates.iter().collect::<BTreeSet<_>>().len() != dates.len()
                {
                    return Err(invalid(
                        "rule.dates",
                        "requires between one and one thousand unique dates",
                    ));
                }
                for value in dates {
                    date_shape("rule.dates", value)?;
                }
            }
        }
        Ok(())
    }
}

impl PlanningRecurrenceSetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        mutation(&self.mutation_id)?;
        identifier("item_id", &self.item_id)?;
        if let Some(value) = self.expected_series_revision {
            revision(value)?;
        }
        self.rule.validate()?;
        self.anchor_schedule.validate()?;
        zone_shape(&self.time_zone)
    }
}
impl PlanningRecurrenceStateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        mutation(&self.mutation_id)?;
        identifier("series_id", &self.series_id)?;
        revision(self.expected_revision)
    }
}
impl PlanningRecurrenceListRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.range.validate()?;
        if let Some(value) = &self.item_id {
            identifier("item_id", value)?;
        }
        expansion_limit(self.limit)
    }
}
impl PlanningRecurrencePreviewRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.rule.validate()?;
        self.anchor_schedule.validate()?;
        zone_shape(&self.time_zone)?;
        self.range.validate()?;
        expansion_limit(self.limit)
    }
}
impl PlanningOccurrenceChangeRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        mutation(&self.mutation_id)?;
        identifier("series_id", &self.series_id)?;
        identifier("occurrence_id", &self.occurrence_id)?;
        if self.expected_revision >= i64::MAX as u64 {
            return Err(invalid(
                "expected_revision",
                "is outside the supported range",
            ));
        }
        self.original_schedule.validate()?;
        if (self.action == PlanningOccurrenceAction::Reschedule) != self.schedule.is_some() {
            return Err(invalid("schedule", "is required only for reschedule"));
        }
        if let Some(value) = &self.schedule {
            value.validate()?;
        }
        Ok(())
    }
}

fn revision(value: u64) -> Result<(), ContractValidationError> {
    if value == 0 || value >= i64::MAX as u64 {
        return Err(invalid(
            "expected_revision",
            "requires an existing revision",
        ));
    }
    Ok(())
}
fn expansion_limit(value: u32) -> Result<(), ContractValidationError> {
    if value == 0 || value > 1_000 {
        return Err(invalid(
            "limit",
            "requires between one and one thousand results",
        ));
    }
    Ok(())
}

fn invalid(field: &'static str, reason: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, reason)
}
fn required_option<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}
fn identifier(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    validate_identifier(field, value)?;
    if value.chars().any(char::is_control) {
        return Err(invalid(field, "must not contain control characters"));
    }
    Ok(())
}
fn mutation(value: &str) -> Result<(), ContractValidationError> {
    identifier("mutation_id", value)
}
fn precondition(value: &RevisionedWritePrecondition) -> Result<(), ContractValidationError> {
    value.validate()?;
    identifier("precondition.target_id", &value.target_id)?;
    if value.target_type != "planning.item"
        || value.expected_revision == 0
        || value.expected_revision >= i64::MAX as u64
    {
        return Err(invalid(
            "precondition",
            "must identify an existing planning item revision",
        ));
    }
    Ok(())
}
fn text(title: &str, notes: &str) -> Result<(), ContractValidationError> {
    if title.trim().is_empty()
        || title.len() > PLANNING_MAX_TITLE_BYTES
        || title.chars().any(char::is_control)
    {
        return Err(invalid(
            "title",
            "must contain a bounded non-blank title without controls",
        ));
    }
    if notes.len() > PLANNING_MAX_NOTES_BYTES || notes.contains('\0') {
        return Err(invalid("notes", "must contain bounded text without NUL"));
    }
    Ok(())
}
fn body(value: &str) -> Result<(), ContractValidationError> {
    if value.len() > PLANNING_MAX_NOTES_BYTES || value.contains('\0') {
        return Err(invalid("body", "must contain bounded text without NUL"));
    }
    Ok(())
}
fn date_shape(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    let bytes = value.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes
            .iter()
            .enumerate()
            .any(|(index, value)| index != 4 && index != 7 && !value.is_ascii_digit())
    {
        return Err(invalid(
            field,
            "must use YYYY-MM-DD; calendar validity is checked by the service",
        ));
    }
    Ok(())
}
fn zone_shape(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || value
            .chars()
            .any(|value| value.is_whitespace() || value.is_control())
    {
        return Err(invalid("time_zone", "must name a bounded IANA time zone"));
    }
    Ok(())
}
fn task_fields(
    parent_task_id: Option<&str>,
    task_date: Option<&str>,
) -> Result<(), ContractValidationError> {
    if let Some(parent_task_id) = parent_task_id {
        identifier("parent_task_id", parent_task_id)?;
    }
    if let Some(task_date) = task_date {
        date_shape("task_date", task_date)?;
    }
    Ok(())
}
fn page(value: &PageRequest) -> Result<(), ContractValidationError> {
    value.validate()?;
    if value.limit > PLANNING_MAX_PAGE_SIZE
        || value
            .cursor
            .as_ref()
            .is_some_and(|cursor| cursor.len() > 2_048)
    {
        return Err(invalid("page", "must contain bounded pagination"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_does_not_accept_caller_scope_or_identity() {
        let result = serde_json::from_value::<PlanningTaskCreateRequest>(serde_json::json!({
            "mutation_id": "mutation-1", "title": "Task", "notes": "", "workspace_id": "other"
        }));
        #[cfg(not(feature = "typescript"))]
        assert!(result.is_err());
        #[cfg(feature = "typescript")]
        let _ = result;
    }

    #[test]
    fn all_day_end_is_exclusive_and_task_completion_is_explicit() {
        assert!(
            PlanningSchedule::AllDay {
                start_date: "2026-10-01".into(),
                end_date: "2026-10-01".into()
            }
            .validate()
            .is_err()
        );
        let request = PlanningTaskCreateRequest {
            mutation_id: "mutation-1".into(),
            title: "Collect".into(),
            body: String::new(),
            notes: String::new(),
            parent_task_id: None,
            task_date: None,
        };
        assert!(request.validate().is_ok());
        #[cfg(not(feature = "typescript"))]
        assert!(serde_json::from_value::<PlanningTaskCreateRequest>(serde_json::json!({
            "mutation_id": "m", "title": "Task", "task_status": "completed"
        })).is_err());
    }

    #[test]
    fn updates_require_explicit_nullable_fields_and_notes() {
        let request = serde_json::json!({
            "mutation_id": "mutation-1",
            "precondition": {"target_type": "planning.item", "target_id": "pln_1", "expected_revision": 1},
            "title": "Keep facts", "body": "", "notes": "",
            "parent_task_id": null, "task_date": null
        });
        assert!(serde_json::from_value::<PlanningTaskUpdateRequest>(request.clone()).is_ok());
        for field in ["body", "notes", "parent_task_id", "task_date"] {
            let mut incomplete = request.clone();
            incomplete
                .as_object_mut()
                .expect("request object")
                .remove(field);
            assert!(
                serde_json::from_value::<PlanningTaskUpdateRequest>(incomplete).is_err(),
                "missing {field}"
            );
        }
        let missing_completion = serde_json::json!({
            "mutation_id": "mutation-1",
            "precondition": {"target_type": "planning.item", "target_id": "pln_1", "expected_revision": 1}
        });
        assert!(serde_json::from_value::<PlanningTaskCompleteRequest>(missing_completion).is_err());
    }

    #[test]
    fn tree_filters_and_retired_item_kinds_are_closed() {
        assert!(PlanningListFilters {
            roots_only: true, parent_task_id: Some("parent-1".into()), ..Default::default()
        }.validate().is_err());
        assert!(serde_json::from_value::<PlanningItemKind>(serde_json::json!("plan")).is_err());
        assert!(serde_json::from_value::<PlanningTaskStatus>(serde_json::json!("inbox")).is_err());
        #[cfg(not(feature = "typescript"))]
        for field in ["schedule", "plan_id", "deadline_date", "estimated_minutes", "task_status"] {
            let mut request = serde_json::json!({"mutation_id":"create", "title":"Task"});
            request[field] = serde_json::Value::Null;
            assert!(serde_json::from_value::<PlanningTaskCreateRequest>(request).is_err(), "retired {field}");
        }
    }

    #[test]
    fn recurrence_writes_require_explicit_cas_and_occurrence_action_shape() {
        let schedule =
            serde_json::json!({"kind":"all_day","start_date":"2026-10-01","end_date":"2026-10-02"});
        let mut set = serde_json::json!({"mutation_id":"set-1","item_id":"item-1","expected_series_revision":null,"rule":{"kind":"interval","frequency":"daily","interval":1},"anchor_schedule":schedule,"time_zone":"Etc/UTC"});
        assert!(
            serde_json::from_value::<PlanningRecurrenceSetRequest>(set.clone())
                .expect("create recurrence")
                .validate()
                .is_ok()
        );
        set.as_object_mut()
            .expect("object")
            .remove("expected_series_revision");
        assert!(serde_json::from_value::<PlanningRecurrenceSetRequest>(set).is_err());
        let request = PlanningOccurrenceChangeRequest {
            mutation_id: "occ-1".into(),
            series_id: "series-1".into(),
            occurrence_id: "occurrence-1".into(),
            expected_revision: 0,
            action: PlanningOccurrenceAction::Skip,
            original_schedule: PlanningSchedule::AllDay {
                start_date: "2026-10-01".into(),
                end_date: "2026-10-02".into(),
            },
            schedule: None,
        };
        assert!(
            request.validate().is_ok(),
            "virtual occurrences intentionally start at revision zero"
        );
        assert!(
            PlanningOccurrenceChangeRequest {
                action: PlanningOccurrenceAction::Reschedule,
                ..request
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn recurrence_parameters_reject_ambiguous_or_unsafe_fields() {
        let rule = PlanningRecurrenceRule::Interval {
            frequency: PlanningRepeatFrequency::Weekly,
            interval: 1,
            weekdays: vec![PlanningWeekday::Mon, PlanningWeekday::Mon],
            month_days: vec![],
            count: None,
            until_date: None,
        };
        assert!(rule.validate().is_err());
        assert!(
            PlanningRecurrenceRule::Interval {
                frequency: PlanningRepeatFrequency::Daily,
                interval: 1,
                weekdays: vec![],
                month_days: vec![],
                count: Some(2),
                until_date: Some("2026-10-02".into())
            }
            .validate()
            .is_err()
        );
        assert!(
            PlanningRecurrenceRule::FixedDates {
                dates: vec!["2026-10-01".into(), "2026-10-01".into()]
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn schedule_receipts_do_not_accept_notification_results() {
        for kind in ["reminder", "notification", "missed"] {
            assert!(serde_json::from_value::<PlanningScheduleOperationValue>(
                serde_json::json!({"kind": kind})
            )
            .is_err());
        }
    }


    #[test]
    fn summaries_and_identifiers_are_bounded() {
        assert!(
            PlanningItemsListRequest {
                page: PageRequest {
                    cursor: None,
                    limit: PLANNING_MAX_PAGE_SIZE + 1
                },
                filters: PlanningListFilters::default(),
            }
            .validate()
            .is_err()
        );
        assert!(
            PlanningOperationGetRequest {
                mutation_id: "injected\0key".into()
            }
            .validate()
            .is_err()
        );
        assert!(
            PlanningListFilters {
                task_statuses: vec![PlanningTaskStatus::Todo; 2],
                ..PlanningListFilters::default()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn task_content_is_independent_and_deadline_is_date_only() {
        let mut request:PlanningTaskCreateRequest=serde_json::from_value(serde_json::json!({
            "mutation_id":"task-content", "title":"Title", "body":"Independent content\nsecond line",
            "notes":"Separate notes", "task_date":"2026-10-31"
        })).expect("task fields");
        assert!(request.validate().is_ok());
        assert_ne!(request.body,request.notes);
        request.task_date=Some("2026-10-31T12:00:00Z".into());
        assert!(request.validate().is_err());
        request.task_date=None;
        request.body="bad\0body".into();
        assert!(request.validate().is_err());
        request.body="x".repeat(16_385);
        assert!(request.validate().is_err());
    }

    #[test]
    fn archived_occurrence_delete_has_no_reschedule_payload() {
        let request=PlanningOccurrenceChangeRequest {
            mutation_id:"delete-history".into(),series_id:"series".into(),occurrence_id:"occurrence".into(),
            expected_revision:0,action:PlanningOccurrenceAction::Delete,
            original_schedule:PlanningSchedule::AllDay {start_date:"2026-10-01".into(),end_date:"2026-10-02".into()},
            schedule:None,
        };
        assert!(request.validate().is_ok());
        assert!(PlanningOccurrenceChangeRequest {schedule:Some(request.original_schedule.clone()),..request}.validate().is_err());
        assert_eq!(serde_json::to_value(PlanningOccurrenceStatus::Deleted).unwrap(),serde_json::json!("deleted"));
        assert!(PlanningItemDeleteRequest {mutation_id:"delete".into(),precondition:RevisionedWritePrecondition {
            target_type:"planning.item".into(),target_id:"task".into(),expected_revision:1,
        }}.validate().is_ok());
    }
}
