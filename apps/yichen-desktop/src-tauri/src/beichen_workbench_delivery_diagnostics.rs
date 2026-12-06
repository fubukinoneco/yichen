//! Bounded, identity-scoped facts about the Desktop-owned Workbench delivery sweep.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::workbench_timeline::TaskTimeline;
use serde::Serialize;
use serde_json::{Value, json};

const TASK_CAPACITY: usize = 8;
const DIAGNOSTIC_TTL: Duration = Duration::from_secs(10 * 60);
const COUNTER_MAX: u64 = 1_000_000;
const JSON_INTEGER_MAX: u64 = 9_007_199_254_740_991;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum DeliveryDiagnosticStage {
    Scope,
    Pull,
    Observe,
    Publish,
    Ack,
}

impl DeliveryDiagnosticStage {
    fn timeline_stage(self) -> &'static str {
        match self {
            Self::Scope => "delivery.scope",
            Self::Pull => "delivery.pull",
            Self::Observe => "delivery.observe",
            Self::Publish => "delivery.publish",
            Self::Ack => "delivery.ack",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum CorrelationScope {
    OwnerSweep,
    Task,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum DeliveryDiagnosticState {
    Healthy,
    Degraded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum DeliveryDiagnosticErrorClass {
    State,
    Storage,
    Clock,
    Port,
    Contract,
    Binding,
    Runtime,
    Timeout,
    Rejected,
    Unknown,
}

#[derive(Clone, Debug, Serialize)]
#[serde(deny_unknown_fields)]
struct DeliveryDiagnosticProjection {
    correlation_scope: CorrelationScope,
    state: DeliveryDiagnosticState,
    last_attempt_at_unix_ms: u64,
    last_successful_stage: Option<DeliveryDiagnosticStage>,
    failure_stage: Option<DeliveryDiagnosticStage>,
    error_class: Option<DeliveryDiagnosticErrorClass>,
    error_code: Option<&'static str>,
    attempt_count: u64,
    success_count: u64,
    failure_count: u64,
    post_ack_release: Value,
}

pub(crate) fn post_ack_release_projection(value: &Value) -> Value {
    let unavailable = || {
        json!({
            "status": "unavailable", "thread_status": null, "release_requested": null,
            "error_code": null, "local_task_id": null, "observed_at_unix_ms": null,
        })
    };
    if !matches!(
        value["status"].as_str(),
        Some("not_required" | "pending" | "released" | "failed" | "unavailable")
    ) {
        return unavailable();
    }
    if (!value["thread_status"].is_null()
        && !matches!(
            value["thread_status"].as_str(),
            Some("THREAD_CREATING" | "READY" | "ACTIVE" | "PARKED" | "CLOSING" | "RELEASED")
        ))
        || (!value["release_requested"].is_null() && !value["release_requested"].is_boolean())
        || (!value["error_code"].is_null()
            && !matches!(
                value["error_code"].as_str(),
                Some(
                    "beichen.logical_work_threads_unavailable"
                        | "beichen.workbench_post_ack_release_failed"
                )
            ))
    {
        return unavailable();
    }
    let local_task_id = value["local_task_id"].as_str().filter(|id| {
        id.strip_prefix("batk_").is_some_and(|suffix| {
            suffix.len() == 32
                && suffix
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
    });
    json!({
        "status": value["status"], "thread_status": value["thread_status"],
        "release_requested": value["release_requested"], "error_code": value["error_code"],
        "local_task_id": local_task_id,
        "observed_at_unix_ms": value["observed_at_unix_ms"].as_u64().filter(|n| *n <= JSON_INTEGER_MAX),
    })
}

#[derive(Clone, Debug)]
struct DeliveryDiagnosticRecord {
    person_id: String,
    execution_ref: Option<String>,
    observed_at: Instant,
    post_ack_release_observed_at: Option<Instant>,
    attempt_outcome: Option<AttemptOutcome>,
    projection: DeliveryDiagnosticProjection,
    timeline: Option<TaskTimeline>,
}

struct DeliveryCapture {
    person_id: String,
    execution_ref: Option<String>,
    template: TaskTimeline,
    owner: TaskTimeline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttemptOutcome {
    Succeeded,
    Failed,
}

#[derive(Default)]
struct DeliveryDiagnosticStore {
    owner_sweep: Option<DeliveryDiagnosticRecord>,
    tasks: VecDeque<DeliveryDiagnosticRecord>,
    capture: Option<DeliveryCapture>,
}

#[derive(Default)]
pub(crate) struct WorkbenchDeliveryDiagnostics {
    inner: Mutex<DeliveryDiagnosticStore>,
    timeline_enabled: AtomicBool,
}

impl WorkbenchDeliveryDiagnostics {
    pub(crate) fn arm_timeline(
        &self,
        person_id: &str,
        execution_ref: Option<&str>,
        window_ms: u32,
    ) {
        if !(1..=1_800_000).contains(&window_ms)
            || execution_ref.is_some_and(|value| !valid_execution_ref(value))
        {
            return;
        }
        let Ok(mut store) = self.inner.lock() else {
            return;
        };
        let reuse = execution_ref.is_some_and(|reference| {
            store.capture.as_ref().is_some_and(|capture| {
                capture.person_id == person_id
                    && capture.template.active()
                    && capture
                        .execution_ref
                        .as_deref()
                        .is_none_or(|value| value == reference)
            })
        });
        if reuse {
            // The caller resolved this ref through the authenticated Control task resolver.
            store
                .capture
                .as_mut()
                .expect("matching capture")
                .execution_ref = execution_ref.map(str::to_owned);
        } else {
            let template = TaskTimeline::new(Duration::from_millis(u64::from(window_ms)));
            for record in &mut store.tasks {
                record.timeline = None;
            }
            store.capture = Some(DeliveryCapture {
                person_id: person_id.to_owned(),
                execution_ref: execution_ref.map(str::to_owned),
                owner: template.clone(),
                template,
            });
        }
        if let Some(reference) = execution_ref {
            if let Some(index) = task_index(&store.tasks, person_id, reference) {
                if store.tasks[index].timeline.is_none() {
                    let mut timeline = store
                        .capture
                        .as_ref()
                        .expect("armed capture")
                        .template
                        .clone();
                    timeline.record("capture.task-bound", "observed", None, true);
                    store.tasks[index].timeline = Some(timeline);
                }
            }
        }
        self.timeline_enabled.store(true, Ordering::Relaxed);
    }

    pub(crate) fn supervisor_event(&self, stage: &'static str) {
        if !self.timeline_enabled.load(Ordering::Relaxed) {
            return;
        }
        let Ok(mut store) = self.inner.lock() else {
            return;
        };
        if let Some(capture) = store.capture.as_mut() {
            if !capture.template.active() {
                self.timeline_enabled.store(false, Ordering::Relaxed);
                return;
            }
            capture.owner.record(stage, "observed", None, false);
        }
    }

    pub(crate) fn timeline_event(
        &self,
        person_id: &str,
        execution_ref: Option<&str>,
        stage: &'static str,
        outcome: &'static str,
        error: Option<&str>,
    ) {
        if !self.timeline_enabled.load(Ordering::Relaxed) {
            return;
        }
        let Ok(mut store) = self.inner.lock() else {
            return;
        };
        if store
            .capture
            .as_ref()
            .is_none_or(|capture| !capture.template.active())
        {
            self.timeline_enabled.store(false, Ordering::Relaxed);
            return;
        }
        let code = error.map(|value| {
            if crate::workbench_timeline::diagnostic_code(value) {
                value
            } else {
                "unknown"
            }
        });
        if let Some(reference) = execution_ref {
            if let Some(index) = task_index(&store.tasks, person_id, reference) {
                if let Some(timeline) = store.tasks[index].timeline.as_mut() {
                    timeline.record(stage, outcome, code, true);
                }
            }
        } else if let Some(capture) = store
            .capture
            .as_mut()
            .filter(|capture| capture.person_id == person_id)
        {
            capture.owner.record(stage, outcome, code, true);
        }
    }

    pub(crate) fn begin_owner_sweep(&self, person_id: &str) {
        self.timeline_event(person_id, None, "delivery.sweep", "begin", None);
        let now = diagnostic_now();
        let Ok(mut store) = self.inner.lock() else {
            return;
        };
        purge_expired(&mut store, now.0);
        match store
            .owner_sweep
            .as_mut()
            .filter(|record| record.person_id == person_id)
        {
            Some(record) => begin_attempt(record, now, true),
            None => {
                store.owner_sweep = Some(new_record(
                    person_id,
                    None,
                    CorrelationScope::OwnerSweep,
                    now,
                ));
            }
        }
    }

    pub(crate) fn owner_stage_succeeded(&self, person_id: &str, stage: DeliveryDiagnosticStage) {
        self.timeline_event(person_id, None, stage.timeline_stage(), "completed", None);
        let now = diagnostic_now();
        let Ok(mut store) = self.inner.lock() else {
            return;
        };
        purge_expired(&mut store, now.0);
        if let Some(record) = store
            .owner_sweep
            .as_mut()
            .filter(|record| record.person_id == person_id)
        {
            stage_succeeded(record, stage, now);
        }
    }

    pub(crate) fn owner_failed(&self, person_id: &str, stage: DeliveryDiagnosticStage, code: &str) {
        self.timeline_event(
            person_id,
            None,
            stage.timeline_stage(),
            "failed",
            Some(code),
        );
        let now = diagnostic_now();
        let Ok(mut store) = self.inner.lock() else {
            return;
        };
        purge_expired(&mut store, now.0);
        let record = store
            .owner_sweep
            .get_or_insert_with(|| new_record(person_id, None, CorrelationScope::OwnerSweep, now));
        if record.person_id != person_id {
            *record = new_record(person_id, None, CorrelationScope::OwnerSweep, now);
        }
        attempt_failed(record, stage, code, now);
    }

    pub(crate) fn owner_succeeded(&self, person_id: &str) {
        self.timeline_event(person_id, None, "delivery.sweep", "completed", None);
        let now = diagnostic_now();
        let Ok(mut store) = self.inner.lock() else {
            return;
        };
        purge_expired(&mut store, now.0);
        if let Some(record) = store
            .owner_sweep
            .as_mut()
            .filter(|record| record.person_id == person_id)
        {
            attempt_succeeded(record, now);
        }
    }

    pub(crate) fn begin_task(&self, person_id: &str, execution_ref: &str) -> bool {
        if !valid_execution_ref(execution_ref) {
            return false;
        }
        let now = diagnostic_now();
        let Ok(mut store) = self.inner.lock() else {
            return false;
        };
        purge_expired(&mut store, now.0);
        if let Some(index) = task_index(&store.tasks, person_id, execution_ref) {
            let mut record = store.tasks.remove(index).expect("indexed task record");
            begin_attempt(&mut record, now, false);
            store.tasks.push_back(record);
        } else {
            if store.tasks.len() == TASK_CAPACITY {
                store.tasks.pop_front();
            }
            store.tasks.push_back(new_record(
                person_id,
                Some(execution_ref.to_owned()),
                CorrelationScope::Task,
                now,
            ));
        }
        let template = store
            .capture
            .as_ref()
            .filter(|capture| {
                capture.person_id == person_id
                    && capture.template.active()
                    && capture.execution_ref.as_deref() == Some(execution_ref)
            })
            .map(|capture| capture.template.clone());
        if let Some(record) = store.tasks.back_mut() {
            if record.timeline.is_none() {
                record.timeline = template;
            }
            if let Some(timeline) = record.timeline.as_mut() {
                timeline.record("delivery.attempt", "begin", None, true);
                timeline.record("delivery.observe", "begin", None, true);
            }
        }
        true
    }

    pub(crate) fn task_stage_succeeded(
        &self,
        person_id: &str,
        execution_ref: &str,
        stage: DeliveryDiagnosticStage,
    ) {
        self.timeline_event(
            person_id,
            Some(execution_ref),
            stage.timeline_stage(),
            "completed",
            None,
        );
        self.with_task(person_id, execution_ref, |record, now| {
            stage_succeeded(record, stage, now)
        });
    }

    pub(crate) fn task_failed(
        &self,
        person_id: &str,
        execution_ref: &str,
        stage: DeliveryDiagnosticStage,
        code: &str,
    ) {
        self.timeline_event(
            person_id,
            Some(execution_ref),
            stage.timeline_stage(),
            "failed",
            Some(code),
        );
        self.with_task(person_id, execution_ref, |record, now| {
            attempt_failed(record, stage, code, now)
        });
    }

    pub(crate) fn task_succeeded(&self, person_id: &str, execution_ref: &str) {
        self.with_task(person_id, execution_ref, attempt_succeeded);
    }

    pub(crate) fn record_post_ack_release(
        &self,
        person_id: &str,
        execution_ref: Option<&str>,
        local_task_id: &str,
        value: &Value,
    ) {
        self.timeline_event(
            person_id,
            execution_ref,
            "delivery.post_ack_release",
            "observed",
            None,
        );
        let mut value = post_ack_release_projection(value);
        value["local_task_id"] = json!(local_task_id);
        let update = move |record: &mut DeliveryDiagnosticRecord, now: (Instant, u64)| {
            value["observed_at_unix_ms"] = json!(now.1);
            record.observed_at = now.0;
            record.post_ack_release_observed_at = Some(now.0);
            record.projection.post_ack_release = value;
        };
        if let Some(execution_ref) = execution_ref {
            self.with_task(person_id, execution_ref, update);
        } else if let Ok(mut store) = self.inner.lock() {
            let now = diagnostic_now();
            purge_expired(&mut store, now.0);
            if let Some(record) = store
                .owner_sweep
                .as_mut()
                .filter(|record| record.person_id == person_id)
            {
                update(record, now);
            }
        }
    }

    pub(crate) fn projection(
        &self,
        person_id: &str,
        execution_ref: &str,
    ) -> Result<Value, &'static str> {
        if !valid_execution_ref(execution_ref) {
            return Err("beichen.workbench.delivery_diagnostics_request_invalid");
        }
        let now = Instant::now();
        let mut store = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        purge_expired(&mut store, now);
        let owner_sweep = store
            .owner_sweep
            .as_ref()
            .filter(|record| record.person_id == person_id)
            .map(|record| record.projection.clone());
        let task = task_index(&store.tasks, person_id, execution_ref)
            .and_then(|index| store.tasks.get(index))
            .map(|record| {
                let mut value =
                    serde_json::to_value(&record.projection).expect("diagnostic projection");
                value["timeline"] = json!(record.timeline.as_ref().map(TaskTimeline::projection));
                value
            });
        let owner_timeline = store
            .capture
            .as_ref()
            .filter(|capture| capture.person_id == person_id)
            .map(|capture| capture.owner.projection());
        Ok(json!({
            "schema_version": "1.0",
            "execution_ref": execution_ref,
            "owner_sweep": owner_sweep,
            "task": task,
            "owner_timeline": owner_timeline,
        }))
    }

    fn with_task(
        &self,
        person_id: &str,
        execution_ref: &str,
        update: impl FnOnce(&mut DeliveryDiagnosticRecord, (Instant, u64)),
    ) {
        let now = diagnostic_now();
        let Ok(mut store) = self.inner.lock() else {
            return;
        };
        purge_expired(&mut store, now.0);
        let Some(index) = task_index(&store.tasks, person_id, execution_ref) else {
            return;
        };
        let mut record = store.tasks.remove(index).expect("indexed task record");
        update(&mut record, now);
        store.tasks.push_back(record);
    }
}

fn new_record(
    person_id: &str,
    execution_ref: Option<String>,
    correlation_scope: CorrelationScope,
    now: (Instant, u64),
) -> DeliveryDiagnosticRecord {
    DeliveryDiagnosticRecord {
        person_id: person_id.to_owned(),
        execution_ref,
        observed_at: now.0,
        post_ack_release_observed_at: None,
        attempt_outcome: None,
        timeline: None,
        projection: DeliveryDiagnosticProjection {
            correlation_scope,
            state: DeliveryDiagnosticState::Healthy,
            last_attempt_at_unix_ms: now.1,
            last_successful_stage: None,
            failure_stage: None,
            error_class: None,
            error_code: None,
            attempt_count: 1,
            success_count: 0,
            failure_count: 0,
            post_ack_release: post_ack_release_projection(&Value::Null),
        },
    }
}

fn begin_attempt(record: &mut DeliveryDiagnosticRecord, now: (Instant, u64), reset_stage: bool) {
    record.observed_at = now.0;
    record.projection.last_attempt_at_unix_ms = now.1;
    if reset_stage {
        record.projection.last_successful_stage = None;
    }
    record.attempt_outcome = None;
    record.projection.attempt_count = increment(record.projection.attempt_count);
}

fn stage_succeeded(
    record: &mut DeliveryDiagnosticRecord,
    stage: DeliveryDiagnosticStage,
    now: (Instant, u64),
) {
    record.observed_at = now.0;
    if record
        .projection
        .last_successful_stage
        .is_none_or(|previous| stage > previous)
    {
        record.projection.last_successful_stage = Some(stage);
    }
}

fn attempt_failed(
    record: &mut DeliveryDiagnosticRecord,
    stage: DeliveryDiagnosticStage,
    code: &str,
    now: (Instant, u64),
) {
    let (error_code, error_class) = safe_error(code);
    record.observed_at = now.0;
    record.projection.state = DeliveryDiagnosticState::Degraded;
    record.projection.failure_stage = Some(stage);
    record.projection.error_class = Some(error_class);
    record.projection.error_code = Some(error_code);
    match record.attempt_outcome {
        None => {
            record.projection.failure_count = increment(record.projection.failure_count);
            record.attempt_outcome = Some(AttemptOutcome::Failed);
        }
        Some(AttemptOutcome::Succeeded) => {
            record.projection.success_count = record.projection.success_count.saturating_sub(1);
            record.projection.failure_count = increment(record.projection.failure_count);
            record.attempt_outcome = Some(AttemptOutcome::Failed);
        }
        Some(AttemptOutcome::Failed) => {}
    }
}

fn attempt_succeeded(record: &mut DeliveryDiagnosticRecord, now: (Instant, u64)) {
    record.observed_at = now.0;
    if record.attempt_outcome == Some(AttemptOutcome::Failed) {
        return;
    }
    record.projection.state = DeliveryDiagnosticState::Healthy;
    record.projection.failure_stage = None;
    record.projection.error_class = None;
    record.projection.error_code = None;
    if record.attempt_outcome.is_none() {
        record.projection.success_count = increment(record.projection.success_count);
        record.attempt_outcome = Some(AttemptOutcome::Succeeded);
    }
}

fn task_index(
    tasks: &VecDeque<DeliveryDiagnosticRecord>,
    person_id: &str,
    execution_ref: &str,
) -> Option<usize> {
    tasks.iter().position(|record| {
        record.person_id == person_id && record.execution_ref.as_deref() == Some(execution_ref)
    })
}

fn purge_expired(store: &mut DeliveryDiagnosticStore, now: Instant) {
    if store
        .owner_sweep
        .as_ref()
        .is_some_and(|record| now.saturating_duration_since(record.observed_at) > DIAGNOSTIC_TTL)
    {
        store.owner_sweep = None;
    }
    store.tasks.retain(|record| {
        now.saturating_duration_since(record.observed_at) <= DIAGNOSTIC_TTL
            || record.timeline.as_ref().is_some_and(TaskTimeline::retained)
    });
    if store
        .capture
        .as_ref()
        .is_some_and(|capture| !capture.template.retained())
    {
        store.capture = None;
    }
    for record in store.owner_sweep.iter_mut().chain(store.tasks.iter_mut()) {
        if record
            .post_ack_release_observed_at
            .is_some_and(|observed| now.saturating_duration_since(observed) > DIAGNOSTIC_TTL)
        {
            record.post_ack_release_observed_at = None;
            record.projection.post_ack_release = post_ack_release_projection(&Value::Null);
        }
    }
}

fn increment(value: u64) -> u64 {
    value.saturating_add(1).min(COUNTER_MAX)
}

fn diagnostic_now() -> (Instant, u64) {
    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default()
        .min(u128::from(JSON_INTEGER_MAX)) as u64;
    (Instant::now(), unix_ms)
}

fn valid_execution_ref(value: &str) -> bool {
    value.strip_prefix("task:").is_some_and(|suffix| {
        suffix.len() == 64
            && suffix
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

fn safe_error(code: &str) -> (&'static str, DeliveryDiagnosticErrorClass) {
    use DeliveryDiagnosticErrorClass as Class;
    match code {
        "beichen.state_unavailable" => ("beichen.state_unavailable", Class::State),
        "beichen.clock_unavailable" => ("beichen.clock_unavailable", Class::Clock),
        "beichen.workbench.delivery_storage_unavailable" => (
            "beichen.workbench.delivery_storage_unavailable",
            Class::Storage,
        ),
        "beichen.workbench.delivery_invalid" => {
            ("beichen.workbench.delivery_invalid", Class::Contract)
        }
        "beichen.workbench.binding_not_found" => {
            ("beichen.workbench.binding_not_found", Class::Binding)
        }
        "beichen.workbench.binding_conflict" => {
            ("beichen.workbench.binding_conflict", Class::Binding)
        }
        "beichen.workbench.inbox_unavailable" => {
            ("beichen.workbench.inbox_unavailable", Class::Port)
        }
        "beichen.workbench.inbox_contract_invalid" => {
            ("beichen.workbench.inbox_contract_invalid", Class::Contract)
        }
        "beichen.workbench.ack_unavailable" => ("beichen.workbench.ack_unavailable", Class::Port),
        "beichen.workbench.ack_unconfirmed" => {
            ("beichen.workbench.ack_unconfirmed", Class::Contract)
        }
        "beichen.workbench.context_unavailable" => {
            ("beichen.workbench.context_unavailable", Class::Binding)
        }
        "beichen.workbench.authority_expired" => {
            ("beichen.workbench.authority_expired", Class::Runtime)
        }
        "beichen.runtime_not_started" => ("beichen.runtime_not_started", Class::Runtime),
        "beichen.runtime_degraded_ingress_denied" => {
            ("beichen.runtime_degraded_ingress_denied", Class::Runtime)
        }
        "beichen.input_queue_full" => ("beichen.input_queue_full", Class::State),
        "beichen.workbench_feedback_thread_not_found" => (
            "beichen.workbench_feedback_thread_not_found",
            Class::Binding,
        ),
        "beichen.workbench_feedback_thread_conflict" => {
            ("beichen.workbench_feedback_thread_conflict", Class::Binding)
        }
        "beichen.agent_task_service_unavailable" => {
            ("beichen.agent_task_service_unavailable", Class::Runtime)
        }
        "beichen.agent_task_not_found" => ("beichen.agent_task_not_found", Class::Binding),
        "beichen.agent_task_conflict" => ("beichen.agent_task_conflict", Class::Binding),
        "beichen.logical_work_threads_unavailable" => {
            ("beichen.logical_work_threads_unavailable", Class::Runtime)
        }
        "beichen.workbench_terminal_invalid" => {
            ("beichen.workbench_terminal_invalid", Class::Contract)
        }
        "beichen.workbench_terminal_submit_failed" => {
            ("beichen.workbench_terminal_submit_failed", Class::Rejected)
        }
        "beichen.tool_gateway_busy" => ("beichen.tool_gateway_busy", Class::Port),
        "sidecar.handler_failed" => ("sidecar.handler_failed", Class::Runtime),
        "beichen.not_ready" => ("beichen.not_ready", Class::Runtime),
        "beichen.operation_busy" => ("beichen.operation_busy", Class::State),
        "beichen.request_cancelled" => ("beichen.request_cancelled", Class::Rejected),
        "beichen.request_failed" => ("beichen.request_failed", Class::Rejected),
        "beichen.request_timed_out" => ("beichen.request_timed_out", Class::Timeout),
        "beichen.runtime_unavailable" => ("beichen.runtime_unavailable", Class::Runtime),
        "beichen.protocol_failed" => ("beichen.protocol_failed", Class::Port),
        "beichen.protocol_timed_out" => ("beichen.protocol_timed_out", Class::Timeout),
        "beichen.protocol_disconnected" => ("beichen.protocol_disconnected", Class::Port),
        "beichen.protocol_frame_too_large" => ("beichen.protocol_frame_too_large", Class::Contract),
        "llm.workbench.request_invalid" => ("llm.workbench.request_invalid", Class::Contract),
        "llm.workbench.response_invalid" => ("llm.workbench.response_invalid", Class::Contract),
        "llm.workbench.runtime_unavailable" => {
            ("llm.workbench.runtime_unavailable", Class::Runtime)
        }
        "llm.workbench.identity_changed" => ("llm.workbench.identity_changed", Class::Rejected),
        "llm.workbench.not_running" => ("llm.workbench.not_running", Class::Runtime),
        "llm.workbench.not_ready" => ("llm.workbench.not_ready", Class::Runtime),
        "llm.workbench.authentication_failed" => {
            ("llm.workbench.authentication_failed", Class::Rejected)
        }
        "llm.workbench.protocol_failed" => ("llm.workbench.protocol_failed", Class::Port),
        "llm.workbench.protocol_timed_out" => ("llm.workbench.protocol_timed_out", Class::Timeout),
        "llm.workbench.protocol_disconnected" => {
            ("llm.workbench.protocol_disconnected", Class::Port)
        }
        "llm.workbench.protocol_frame_too_large" => {
            ("llm.workbench.protocol_frame_too_large", Class::Contract)
        }
        "llm.workbench.request_cancelled" => ("llm.workbench.request_cancelled", Class::Rejected),
        "llm.workbench.request_failed" => ("llm.workbench.request_failed", Class::Rejected),
        "llm.workbench.request_timed_out" => ("llm.workbench.request_timed_out", Class::Timeout),
        _ => ("unknown", Class::Unknown),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_timeline_tracks_stages_and_skips_without_default_capture() {
        let diagnostics = WorkbenchDeliveryDiagnostics::default();
        let execution_ref = task(80);
        diagnostics.begin_task("person-a", &execution_ref);
        assert!(
            diagnostics.projection("person-a", &execution_ref).expect("expected a value in test explicit timeline tracks stages and skips without default capture")["task"]["timeline"]
                .is_null()
        );
        diagnostics.arm_timeline("person-a", Some(&execution_ref), 1_200_000);
        diagnostics.supervisor_event("supervisor.tick");
        diagnostics.supervisor_event("supervisor.gate_skip");
        diagnostics.begin_owner_sweep("person-a");
        diagnostics.timeline_event("person-a", None, "delivery.pull", "begin", None);
        diagnostics.owner_stage_succeeded("person-a", DeliveryDiagnosticStage::Pull);
        diagnostics.begin_task("person-a", &execution_ref);
        diagnostics.timeline_event(
            "person-a",
            Some(&execution_ref),
            "delivery.publish",
            "begin",
            None,
        );
        diagnostics.task_stage_succeeded(
            "person-a",
            &execution_ref,
            DeliveryDiagnosticStage::Publish,
        );
        let projection = diagnostics.projection("person-a", &execution_ref).expect("expected a value in test explicit timeline tracks stages and skips without default capture");
        assert_eq!(
            projection["owner_timeline"]["stage_counts"][0]["stage"],
            "supervisor.tick"
        );
        assert_eq!(
            projection["task"]["timeline"]["events"][3]["stage"],
            "delivery.publish"
        );
        assert_eq!(
            projection["task"]["timeline"]["events"][3]["outcome"],
            "begin"
        );
        assert!(
            diagnostics.projection("person-b", &execution_ref).expect("expected a value in test explicit timeline tracks stages and skips without default capture")["owner_timeline"].is_null()
        );
        diagnostics.begin_task("person-a", &task(81));
        assert!(
            diagnostics.projection("person-a", &task(81)).expect("expected a value in test explicit timeline tracks stages and skips without default capture")["task"]["timeline"].is_null()
        );
    }

    fn task(index: usize) -> String {
        format!("task:{index:064x}")
    }

    #[test]
    fn next_capture_only_records_owner_until_verified_task_binding() {
        let diagnostics = WorkbenchDeliveryDiagnostics::default();
        let older = task(90);
        let selected = task(91);
        diagnostics.arm_timeline("person-a", None, 1_200_000);
        diagnostics.supervisor_event("supervisor.tick");
        diagnostics.begin_task("person-a", &older);
        diagnostics.begin_task("person-a", &selected);
        let unbound = diagnostics.projection("person-a", &selected).expect(
            "expected a value in test next capture only records owner until verified task binding",
        );
        assert!(unbound["task"]["timeline"].is_null());
        assert!(diagnostics.projection("person-a", &older).expect("expected a value in test next capture only records owner until verified task binding")["task"]["timeline"].is_null());

        diagnostics.arm_timeline("person-a", Some(&selected), 1_200_000);
        diagnostics.task_stage_succeeded("person-a", &selected, DeliveryDiagnosticStage::Publish);
        let bound = diagnostics.projection("person-a", &selected).expect(
            "expected a value in test next capture only records owner until verified task binding",
        );
        assert_eq!(bound["owner_timeline"], unbound["owner_timeline"]);
        assert_eq!(
            bound["task"]["timeline"]["events"][0]["stage"],
            "capture.task-bound"
        );
        assert_eq!(
            bound["task"]["timeline"]["events"][1]["stage"],
            "delivery.publish"
        );
        assert!(diagnostics.projection("person-a", &older).expect("expected a value in test next capture only records owner until verified task binding")["task"]["timeline"].is_null());

        diagnostics.arm_timeline("person-a", Some(&selected), 1_800_000);
        assert_eq!(
            diagnostics.projection("person-a", &selected).expect("expected a value in test next capture only records owner until verified task binding"),
            bound
        );

        // A later explicit capture accepted by the owner Control port supersedes the old one.
        diagnostics.arm_timeline("person-a", Some(&older), 1_200_000);
        assert!(
            diagnostics.projection("person-a", &selected).expect("expected a value in test next capture only records owner until verified task binding")["task"]["timeline"].is_null()
        );
        let replacement = diagnostics.projection("person-a", &older).expect(
            "expected a value in test next capture only records owner until verified task binding",
        );
        assert_eq!(
            replacement["task"]["timeline"]["events"][0]["stage"],
            "capture.task-bound"
        );
        assert!(
            replacement["owner_timeline"]["stage_counts"]
                .as_array()
                .expect("expected a value in test next capture only records owner until verified task binding")
                .is_empty()
        );
    }

    #[test]
    fn delivery_diagnostics_are_bounded_identity_scoped_and_recoverable() {
        let diagnostics = WorkbenchDeliveryDiagnostics::default();
        diagnostics.begin_owner_sweep("person-a");
        diagnostics.owner_stage_succeeded("person-a", DeliveryDiagnosticStage::Scope);
        diagnostics.owner_failed(
            "person-a",
            DeliveryDiagnosticStage::Pull,
            "llm.workbench.runtime_unavailable",
        );
        for index in 0..9 {
            let execution_ref = task(index);
            assert!(diagnostics.begin_task("person-a", &execution_ref));
            diagnostics.task_failed(
                "person-a",
                &execution_ref,
                DeliveryDiagnosticStage::Publish,
                "sensitive.dynamic.error",
            );
        }
        assert!(diagnostics.projection("person-a", &task(0)).expect("expected a value in test delivery diagnostics are bounded identity scoped and recoverable")["task"].is_null());
        let degraded = diagnostics.projection("person-a", &task(8)).expect("expected a value in test delivery diagnostics are bounded identity scoped and recoverable");
        assert_eq!(degraded["owner_sweep"]["correlation_scope"], "owner-sweep");
        assert_eq!(degraded["owner_sweep"]["failure_stage"], "pull");
        assert_eq!(
            degraded["owner_sweep"]["error_code"],
            "llm.workbench.runtime_unavailable"
        );
        assert_eq!(degraded["task"]["correlation_scope"], "task");
        assert_eq!(degraded["task"]["error_code"], "unknown");
        assert!(diagnostics.projection("person-b", &task(8)).expect("expected a value in test delivery diagnostics are bounded identity scoped and recoverable")["task"].is_null());

        diagnostics.begin_task("person-a", &task(8));
        diagnostics.task_stage_succeeded("person-a", &task(8), DeliveryDiagnosticStage::Ack);
        diagnostics.task_succeeded("person-a", &task(8));
        let recovered = diagnostics.projection("person-a", &task(8)).expect("expected a value in test delivery diagnostics are bounded identity scoped and recoverable");
        assert_eq!(recovered["task"]["state"], "healthy");
        assert!(recovered["task"]["failure_stage"].is_null());
        assert_eq!(recovered["task"]["attempt_count"], 2);
        assert_eq!(recovered["task"]["success_count"], 1);
        assert_eq!(recovered["task"]["failure_count"], 1);
    }

    #[test]
    fn delivery_diagnostics_capture_each_failure_stage_once_per_attempt() {
        let diagnostics = WorkbenchDeliveryDiagnostics::default();
        let execution_ref = task(42);
        for (index, stage) in [
            DeliveryDiagnosticStage::Observe,
            DeliveryDiagnosticStage::Publish,
            DeliveryDiagnosticStage::Ack,
        ]
        .into_iter()
        .enumerate()
        {
            assert!(diagnostics.begin_task("person-a", &execution_ref));
            diagnostics.task_failed("person-a", &execution_ref, stage, "beichen.request_failed");
            let projection = diagnostics.projection("person-a", &execution_ref).expect("expected a value in test delivery diagnostics capture each failure stage once per attempt");
            assert_eq!(
                projection["task"]["failure_stage"],
                serde_json::to_value(stage).expect("expected a value in test delivery diagnostics capture each failure stage once per attempt")
            );
            assert_eq!(projection["task"]["attempt_count"], index as u64 + 1);
            assert_eq!(projection["task"]["failure_count"], index as u64 + 1);
        }

        for _ in 0..5 {
            diagnostics.begin_owner_sweep("person-a");
            diagnostics.owner_succeeded("person-a");
            diagnostics.owner_succeeded("person-a");
        }
        diagnostics.begin_owner_sweep("person-a");
        diagnostics.owner_failed(
            "person-a",
            DeliveryDiagnosticStage::Scope,
            "beichen.state_unavailable",
        );
        diagnostics.owner_failed(
            "person-a",
            DeliveryDiagnosticStage::Pull,
            "llm.workbench.request_timed_out",
        );
        let projection = diagnostics.projection("person-a", &execution_ref).expect("expected a value in test delivery diagnostics capture each failure stage once per attempt");
        assert_eq!(projection["owner_sweep"]["failure_stage"], "pull");
        assert_eq!(projection["owner_sweep"]["failure_count"], 1);
        assert_eq!(projection["owner_sweep"]["success_count"], 5);
        assert_eq!(projection["owner_sweep"]["attempt_count"], 6);
    }

    #[test]
    fn delivery_diagnostics_expire_without_exposing_internal_fields() {
        let diagnostics = WorkbenchDeliveryDiagnostics::default();
        diagnostics.begin_owner_sweep("private-person");
        assert!(diagnostics.begin_task("private-person", &task(1)));
        {
            let mut inner = diagnostics.inner.lock().expect("expected a value in test delivery diagnostics expire without exposing internal fields");
            let expired = Instant::now() - DIAGNOSTIC_TTL - Duration::from_secs(1);
            inner.owner_sweep.as_mut().expect("expected a value in test delivery diagnostics expire without exposing internal fields").observed_at = expired;
            inner.tasks.front_mut().expect("expected a value in test delivery diagnostics expire without exposing internal fields").observed_at = expired;
        }
        let projection = diagnostics.projection("private-person", &task(1)).expect(
            "expected a value in test delivery diagnostics expire without exposing internal fields",
        );
        assert!(projection["owner_sweep"].is_null());
        assert!(projection["task"].is_null());
        let encoded = projection.to_string();
        for forbidden in [
            "private-person",
            "workspace",
            "report_ref",
            "message",
            "path",
            "key",
        ] {
            assert!(!encoded.contains(forbidden), "leaked {forbidden}");
        }
        assert!(
            diagnostics
                .projection("private-person", "task:not-a-hash")
                .is_err()
        );
    }

    #[test]
    fn terminal_publish_failure_codes_are_closed_and_classified() {
        for (code, expected_class) in [
            (
                "beichen.runtime_not_started",
                DeliveryDiagnosticErrorClass::Runtime,
            ),
            (
                "beichen.runtime_degraded_ingress_denied",
                DeliveryDiagnosticErrorClass::Runtime,
            ),
            (
                "beichen.input_queue_full",
                DeliveryDiagnosticErrorClass::State,
            ),
            (
                "beichen.workbench_feedback_thread_not_found",
                DeliveryDiagnosticErrorClass::Binding,
            ),
            (
                "beichen.workbench_feedback_thread_conflict",
                DeliveryDiagnosticErrorClass::Binding,
            ),
            (
                "beichen.workbench_terminal_invalid",
                DeliveryDiagnosticErrorClass::Contract,
            ),
            (
                "beichen.workbench_terminal_submit_failed",
                DeliveryDiagnosticErrorClass::Rejected,
            ),
            (
                "sidecar.handler_failed",
                DeliveryDiagnosticErrorClass::Runtime,
            ),
        ] {
            let (projected, class) = safe_error(code);
            assert_eq!(projected, code);
            assert_eq!(class, expected_class);
        }
        assert_eq!(
            safe_error("beichen.private_runtime_detail"),
            ("unknown", DeliveryDiagnosticErrorClass::Unknown)
        );
    }

    #[test]
    fn post_ack_cleanup_failure_does_not_reverse_delivery_success() {
        let diagnostics = WorkbenchDeliveryDiagnostics::default();
        let execution_ref = task(71);
        let local_task_id = format!("batk_{}", "a".repeat(32));
        diagnostics.begin_task("person-a", &execution_ref);
        diagnostics.record_post_ack_release(
            "person-a",
            Some(&execution_ref),
            &local_task_id,
            &json!({
                "status": "failed", "thread_status": null, "release_requested": null,
                "error_code": "beichen.workbench_post_ack_release_failed",
            }),
        );
        diagnostics.task_stage_succeeded("person-a", &execution_ref, DeliveryDiagnosticStage::Ack);
        diagnostics.task_succeeded("person-a", &execution_ref);
        let record = &diagnostics.projection("person-a", &execution_ref).expect(
            "expected a value in test post ack cleanup failure does not reverse delivery success",
        )["task"];
        assert_eq!(record["state"], "healthy");
        assert_eq!(record["failure_count"], 0);
        assert_eq!(record["post_ack_release"]["status"], "failed");
        assert_eq!(record["post_ack_release"]["local_task_id"], local_task_id);
        assert!(
            record["post_ack_release"]["observed_at_unix_ms"]
                .as_u64()
                .is_some()
        );
        assert!(diagnostics.projection("person-b", &execution_ref).expect("expected a value in test post ack cleanup failure does not reverse delivery success")["task"].is_null());
    }

    #[test]
    fn post_ack_cleanup_projection_accepts_producer_canonical_thread_status() {
        for (status, thread_status) in [
            ("pending", "READY"),
            ("pending", "PARKED"),
            ("released", "RELEASED"),
        ] {
            let diagnostics = WorkbenchDeliveryDiagnostics::default();
            let execution_ref = task(74);
            let local_task_id = format!("batk_{}", "c".repeat(32));
            diagnostics.begin_task("person-a", &execution_ref);
            diagnostics.record_post_ack_release(
                "person-a",
                Some(&execution_ref),
                &local_task_id,
                &json!({
                    "status": status,
                    "thread_status": thread_status,
                    "release_requested": true,
                    "error_code": null,
                }),
            );

            let record = &diagnostics.projection("person-a", &execution_ref).expect("expected a value in test post ack cleanup projection accepts producer canonical thread status")["task"];
            assert_eq!(record["post_ack_release"]["status"], status);
            assert_eq!(record["post_ack_release"]["thread_status"], thread_status);
            assert_eq!(record["post_ack_release"]["local_task_id"], local_task_id);
        }
    }

    #[test]
    fn post_ack_cleanup_unknown_diagnostics_do_not_change_delivery_state() {
        let diagnostics = WorkbenchDeliveryDiagnostics::default();
        let execution_ref = task(72);
        diagnostics.begin_task("person-a", &execution_ref);
        for value in [
            Value::Null,
            json!({"status": "private arbitrary value"}),
            json!({
                "status": "failed", "error_code": "private raw error",
            }),
        ] {
            diagnostics.record_post_ack_release(
                "person-a",
                Some(&execution_ref),
                "batk_invalid",
                &value,
            );
            let record = &diagnostics.projection("person-a", &execution_ref).expect("expected a value in test post ack cleanup unknown diagnostics do not change delivery state")["task"];
            assert_eq!(record["post_ack_release"]["status"], "unavailable");
            assert_eq!(record["state"], "healthy");
        }
    }

    #[test]
    fn post_ack_cleanup_owner_observation_expires_despite_fresh_sweeps() {
        let diagnostics = WorkbenchDeliveryDiagnostics::default();
        diagnostics.begin_owner_sweep("person-a");
        diagnostics.record_post_ack_release("person-a", None, &format!("batk_{}", "b".repeat(32)), &json!({
            "status": "pending", "thread_status": "PARKED", "release_requested": false, "error_code": null,
        }));
        {
            let mut store = diagnostics.inner.lock().expect("expected a value in test post ack cleanup owner observation expires despite fresh sweeps");
            store
                .owner_sweep
                .as_mut()
                .expect("expected a value in test post ack cleanup owner observation expires despite fresh sweeps")
                .post_ack_release_observed_at =
                Some(Instant::now() - DIAGNOSTIC_TTL - Duration::from_secs(1));
        }
        diagnostics.begin_owner_sweep("person-a");
        let projection = diagnostics.projection("person-a", &task(73)).expect("expected a value in test post ack cleanup owner observation expires despite fresh sweeps");
        assert_eq!(
            projection["owner_sweep"]["post_ack_release"]["status"],
            "unavailable"
        );
        assert!(projection["owner_sweep"]["post_ack_release"]["local_task_id"].is_null());
        assert!(projection["task"].is_null());
    }
}
