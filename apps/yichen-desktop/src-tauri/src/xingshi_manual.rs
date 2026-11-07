use super::*;

const MANUAL_TASK_KINDS: [FormalTaskKind; 7] = [
    FormalTaskKind::DailyEvent,
    FormalTaskKind::DailyCognitionAndTemporaryKnowledge,
    FormalTaskKind::DailyRelationshipAndOrganization,
    FormalTaskKind::WeeklyJournal,
    FormalTaskKind::MonthlyJournal,
    FormalTaskKind::YearlyJournal,
    FormalTaskKind::MonthlyBackup,
];
const MANUAL_DAILY_INTERVAL_MS: u64 = 22 * 60 * 60 * 1_000;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiManualStatusRequest {
    #[serde(default)]
    pub run_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct XingshiManualRunStatus {
    pub run_id: String,
    pub job_id: String,
    pub task_kind: FormalTaskKind,
    pub period_key: String,
    pub effective_period_key: String,
    pub status: FormalRunStatus,
    pub job_state: JobState,
    pub job_revision: u64,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
    pub phase: Option<String>,
    pub phase_state: Option<String>,
    pub phase_attempt: Option<u64>,
    pub phase_max_attempts: Option<u64>,
    pub phase_started_at_unix_ms: Option<u64>,
    pub retry_at_unix_ms: Option<u64>,
    pub progress: yichen_contracts::TaskProgress,
    pub error_code: Option<String>,
    pub error_cause_code: Option<String>,
    pub completion_confirmed: bool,
    pub completed_at_unix_ms: Option<u64>,
    pub source_cutoff_unix_ms: Option<u64>,
    pub in_flight: bool,
    pub can_retry_followup: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct XingshiManualTaskStatus {
    pub task_kind: FormalTaskKind,
    pub period_key: String,
    pub last_completed_at_unix_ms: Option<u64>,
    pub last_completed_cutoff_unix_ms: Option<u64>,
    pub completed_this_period: bool,
    pub earliest_available_at_unix_ms: Option<u64>,
    pub can_start: bool,
    pub disabled_reason: Option<&'static str>,
    pub active_run: Option<XingshiManualRunStatus>,
    pub last_attempt: Option<XingshiManualRunStatus>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum XingshiManualStatusResult {
    Overview {
        schema_version: u32,
        observed_at_unix_ms: u64,
        timezone_name: String,
        tasks: Vec<XingshiManualTaskStatus>,
    },
    Run {
        schema_version: u32,
        observed_at_unix_ms: u64,
        timezone_name: String,
        run: XingshiManualRunStatus,
    },
}

/// A display-only facade over the existing period head, source activation and
/// job owner. It neither creates tasks nor changes admission or completion.
#[tauri::command]
pub(crate) fn xingshi_manual_status(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiManualStatusRequest>,
) -> Result<CommandResponseEnvelope<XingshiManualStatusResult>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.manual.status")?;
    if request.payload.run_id.as_ref().is_some_and(|id| {
        id.is_empty() || id.len() > 160 || !id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    }) {
        return Err("xingshi.manual.invalid_request");
    }
    let person_id = identity.authenticated_person_id()?.ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    let observed_at_unix_ms = ipc::unix_time_ms()?;
    let observed_generation = state.hot_reload_generation.load(Ordering::Acquire);
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let health = state.read_diagnostic_health(&person_id, &workspace_id, observed_at_unix_ms)?;
    let settings = read_manual_settings(&postgres, &workspace_id)?;
    let result = if let Some(run_id) = request.payload.run_id.as_deref() {
        XingshiManualStatusResult::Run {
            schema_version: 1,
            observed_at_unix_ms,
            timezone_name: settings.timezone_name.clone(),
            run: read_manual_run(&postgres, &person_id, &workspace_id, run_id)?,
        }
    } else {
        let probe = postgres.xingshi_schedule_probe()?;
        let target_periods = MANUAL_TASK_KINDS.into_iter().map(|kind|
            manual_target_period(kind, observed_at_unix_ms, &settings.timezone_name))
            .collect::<Result<Vec<_>, _>>()?;
        let (completed_ids, latest_ids, active_ids, completed_periods, existing_periods, first_memory_at) = {
            let mut connection = try_manual_observation_lock(&probe.client)?;
            let mut client = manual_observation_transaction(&mut connection)?;
            let completed = client.query(
                "SELECT DISTINCT ON (run.task_kind) run.run_id, run.task_kind
                 FROM yichen_xingshi.formal_runs AS run
                 LEFT JOIN yichen_xingshi.run_receipts AS receipt ON receipt.run_id=run.run_id
                 WHERE run.workspace_id=$1 AND run.status IN ('completed','completed_noop')
                 ORDER BY run.task_kind, receipt.completed_at_unix_ms DESC NULLS FIRST, run.run_id DESC",
                &[&workspace_id],
            ).map_err(|_| "xingshi.manual.status_unavailable")?;
            let latest = client.query(
                "SELECT DISTINCT ON (task_kind) run_id, task_kind
                 FROM yichen_xingshi.formal_runs WHERE workspace_id=$1
                 ORDER BY task_kind, created_at_unix_ms DESC, generation DESC, run_id DESC",
                &[&workspace_id],
            ).map_err(|_| "xingshi.manual.status_unavailable")?;
            let active = client.query(
                "SELECT run.run_id FROM yichen_xingshi.formal_runs AS run
                 LEFT JOIN yichen_jobs.queue AS queue ON queue.job_id=run.job_id
                 WHERE run.workspace_id=$1 AND (run.status IN ('pending','running')
                    OR queue.state IN ('created','queued','running','pause_requested',
                                      'paused','cancel_requested','interrupted'))
                 ORDER BY run.created_at_unix_ms DESC, run.run_id DESC LIMIT 65",
                &[&workspace_id],
            ).map_err(|_| "xingshi.manual.status_unavailable")?;
            if active.len() > 64 {
                return Err("xingshi.manual.active_snapshot_too_large");
            }
            let pairs = |rows: Vec<postgres::Row>| rows.into_iter()
                .map(|row| (row.get::<_, String>("task_kind"), row.get::<_, String>("run_id")))
                .collect::<Vec<_>>();
            let periods = client.query(
                "SELECT run.task_kind, run.period_key, run.timezone_name,
                        run.window_start_unix_ms, run.window_end_exclusive_unix_ms
                 FROM yichen_xingshi.formal_runs AS run
                 JOIN yichen_xingshi.run_receipts AS receipt ON receipt.run_id=run.run_id
                 JOIN yichen_jobs.queue AS queue ON queue.job_id=run.job_id
                 WHERE run.workspace_id=$1
                   AND run.status IN ('completed','completed_noop') AND receipt.status=run.status
                   AND receipt.completed_at_unix_ms > 0 AND queue.workspace_id=$1
                   AND queue.record_json->>'created_by'=$2
                   AND (run.period_key=ANY($3) OR (run.task_kind='yearly_journal' AND run.period_key=$4))",
                &[&workspace_id, &person_id, &target_periods,
                    &format!("{:04}", parse_year_key(&manual_target_period(FormalTaskKind::YearlyJournal,
                        observed_at_unix_ms, &settings.timezone_name)?)? - 1)],
            ).map_err(|_| "xingshi.manual.status_unavailable")?.into_iter()
                .map(|row| {
                    let kind: String = row.get(0);
                    let period: String = row.get(1);
                    let effective = if kind == "yearly_journal" {
                        yichen_xingshi_runtime::yearly_journal_effective_period_key(&period,
                            &row.get::<_, String>(2), manual_timestamp(row.get(3))?, manual_timestamp(row.get(4))?)
                            .map_err(|_| "xingshi.manual.snapshot_changed")?
                    } else { period };
                    Ok((kind, effective))
                }).collect::<Result<Vec<_>, &'static str>>()?;
            let first_memory_at = yichen_xingshi_runtime::first_formal_memory_at_unix_ms(&mut client, &workspace_id)
                .map_err(manual_status_error)?;
            let existing_periods = client.query(
                "SELECT DISTINCT task_kind, period_key FROM yichen_xingshi.formal_runs
                 WHERE workspace_id=$1 AND task_kind IN ('weekly_journal','monthly_journal') AND period_key=ANY($2)",
                &[&workspace_id, &target_periods],
            ).map_err(|_| "xingshi.manual.status_unavailable")?.into_iter()
                .map(|row| (row.get::<_, String>(0), row.get::<_, String>(1))).collect::<Vec<_>>();
            client.commit().map_err(|_| "xingshi.manual.status_unavailable")?;
            (pairs(completed), pairs(latest), active.into_iter().map(|row| row.get::<_, String>(0)).collect::<Vec<_>>(),
                periods, existing_periods, first_memory_at)
        };
        let mut runs = std::collections::BTreeMap::new();
        for run_id in completed_ids.iter().chain(latest_ids.iter()).map(|(_, id)| id).chain(active_ids.iter()) {
            if !runs.contains_key(run_id) {
                runs.insert(run_id.clone(), read_manual_run(&postgres, &person_id, &workspace_id, run_id)?);
            }
        }
        let mut tasks = Vec::with_capacity(MANUAL_TASK_KINDS.len());
        for task_kind in MANUAL_TASK_KINDS {
            let kind_key = formal_task_name(task_kind);
            let period_key = manual_target_period(task_kind, observed_at_unix_ms, &settings.timezone_name)?;
            let completed_this_period = completed_periods.iter()
                .any(|(kind, period)| kind == kind_key && period == &period_key);
            let latest_completed = completed_ids.iter().find(|(kind, _)| kind == kind_key)
                .and_then(|(_, id)| runs.get(id));
            if latest_completed.is_some_and(|run| !run.completion_confirmed) {
                return Err("xingshi.manual.snapshot_changed");
            }
            let active_run = active_ids.iter().filter_map(|id| runs.get(id))
                .find(|run| run.task_kind == task_kind && run.in_flight).cloned();
            let last_attempt = latest_ids.iter().find(|(kind, _)| kind == kind_key)
                .and_then(|(_, id)| runs.get(id)).cloned();
            let completed_at = latest_completed.and_then(|run| run.completed_at_unix_ms);
            let earliest_available_at_unix_ms = yichen_xingshi_runtime::earliest_journal_available_at_unix_ms(
                task_kind, first_memory_at, &settings.timezone_name,
            ).map_err(manual_status_error)?;
            let existing_target = existing_periods.iter().any(|(kind, period)| kind == kind_key && period == &period_key);
            let date_reason = manual_initial_period_disabled_reason(
                task_kind, &period_key, first_memory_at, &settings.timezone_name, observed_at_unix_ms, existing_target,
            )?;
            let disabled_reason = manual_disabled_reason(task_kind, observed_at_unix_ms, completed_at,
                completed_this_period, active_run.is_some())
                .or(date_reason)
                .or(manual_runtime_disabled_reason(task_kind, &health));
            tasks.push(XingshiManualTaskStatus {
                task_kind,
                period_key,
                last_completed_at_unix_ms: completed_at,
                last_completed_cutoff_unix_ms: latest_completed.and_then(|run| run.source_cutoff_unix_ms),
                completed_this_period,
                earliest_available_at_unix_ms,
                can_start: disabled_reason.is_none(),
                disabled_reason,
                active_run,
                last_attempt,
            });
        }
        XingshiManualStatusResult::Overview {
            schema_version: 1, observed_at_unix_ms, timezone_name: settings.timezone_name.clone(), tasks,
        }
    };
    if identity.authenticated_person_id()? != Some(person_id.clone())
        || crate::authenticated_workspace_database_key_for_person(&app, &person_id)? != workspace_id {
        return Err("identity.session_changed");
    }
    let _ = state.read_diagnostic_health(&person_id, &workspace_id, ipc::unix_time_ms()?)?;
    if state.hot_reload_generation.load(Ordering::Acquire) != observed_generation {
        return Err("xingshi.manual.snapshot_changed");
    }
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn read_manual_run(
    postgres: &DesktopPostgresState,
    person_id: &str,
    workspace_id: &str,
    run_id: &str,
) -> Result<XingshiManualRunStatus, &'static str> {
    // Use the existing probe connection, not the business writer mutex. Select
    // only metadata: result bodies, checkpoints and receipt hashes stay at commit.
    let probe = postgres.xingshi_schedule_probe()?;
    let mut connection = try_manual_observation_lock(&probe.client)?;
    let mut transaction = manual_observation_transaction(&mut connection)?;
    let row = observe_manual_run_row(&mut transaction, run_id, workspace_id)?;
    transaction.commit().map_err(|_| "xingshi.manual.status_unavailable")?;
    let task_kind = serde_json::from_value::<FormalTaskKind>(json!(row.get::<_, String>("task_kind")))
        .map_err(|_| "xingshi.manual.status_unavailable")?;
    let status_key: String = row.get("status");
    let status = serde_json::from_value::<FormalRunStatus>(json!(status_key))
        .map_err(|_| "xingshi.manual.status_unavailable")?;
    let job_id: String = row.get("job_id");
    let period_key: String = row.get("period_key");
    let effective_period_key = if task_kind == FormalTaskKind::YearlyJournal {
        yichen_xingshi_runtime::yearly_journal_effective_period_key(&period_key,
            &row.get::<_, String>("timezone_name"), manual_timestamp(row.get("window_start_unix_ms"))?,
            manual_timestamp(row.get("window_end_exclusive_unix_ms"))?)
            .map_err(|_| "xingshi.manual.snapshot_changed")?
    } else { period_key.clone() };
    let job_state = row.get::<_, Option<String>>("job_state");
    let (job_state, job_revision, progress) = if let Some(job_state) = job_state {
        validate_manual_job_binding(workspace_id, person_id, &job_id, task_kind,
            row.get::<_, Option<String>>("job_workspace_id").as_deref(),
            row.get::<_, Option<String>>("record_workspace_id").as_deref(),
            row.get::<_, Option<String>>("record_job_id").as_deref(),
            row.get::<_, Option<String>>("created_by").as_deref(),
            row.get::<_, Option<String>>("job_type").as_deref())?;
        if row.get::<_, Option<String>>("record_state").as_deref() != Some(job_state.as_str()) {
            return Err("xingshi.manual.snapshot_changed");
        }
        let state = serde_json::from_value::<JobState>(json!(job_state))
            .map_err(|_| "xingshi.manual.status_unavailable")?;
        let revision = row.get::<_, Option<Value>>("job_revision").and_then(|value| value.as_u64())
            .filter(|value| *value > 0).ok_or("xingshi.manual.status_unavailable")?;
        let progress = serde_json::from_value::<yichen_contracts::TaskProgress>(
            row.get::<_, Option<Value>>("progress").ok_or("xingshi.manual.status_unavailable")?)
            .map_err(|_| "xingshi.manual.status_unavailable")?;
        (state, revision, progress)
    } else if status == FormalRunStatus::Pending {
        // Claim precedes enqueue. Do not mistake that interval for availability.
        (JobState::Created, 0, yichen_contracts::TaskProgress::new(0, None, None)
            .map_err(|_| "xingshi.manual.status_unavailable")?)
    } else { return Err("xingshi.manual.status_unavailable"); };
    if row.get::<_, i64>("revision") <= 0 || row.get::<_, i64>("generation") <= 0 {
        return Err("xingshi.manual.status_unavailable");
    }
    let completed_at_unix_ms = row.get::<_, Option<i64>>("completed_at_unix_ms")
        .map(manual_timestamp).transpose()?;
    let completion_confirmed = validate_manual_completion_projection(status,
        row.get::<_, Option<String>>("receipt_status").as_deref(), completed_at_unix_ms)?;
    let source_cutoff_unix_ms = if completion_confirmed && task_kind != FormalTaskKind::MonthlyBackup {
        let mut cutoff = manual_timestamp(row.get("window_end_exclusive_unix_ms"))?;
        if is_manual_daily(task_kind) {
            if row.get::<_, Option<String>>("activation_status").as_deref() != Some(status_key.as_str())
                || row.get::<_, Option<String>>("activation_kind").as_deref() != Some(formal_task_name(task_kind))
                || row.get::<_, Option<String>>("activation_period").as_deref() != Some(period_key.as_str()) {
                return Err("xingshi.manual.source_completion_unconfirmed");
            }
            cutoff = cutoff.min(manual_timestamp(row.get::<_, Option<i64>>("captured_at")
                .ok_or("xingshi.manual.source_completion_unconfirmed")?)?);
            if let Some(end_before) = row.get::<_, Option<String>>("end_before") {
                cutoff = cutoff.min(manual_timestamp(chrono::DateTime::parse_from_rfc3339(&end_before)
                    .map_err(|_| "xingshi.manual.source_completion_unconfirmed")?.timestamp_millis())?);
            }
        }
        Some(cutoff)
    } else { None };
    let in_flight = matches!(job_state, JobState::Created | JobState::Queued | JobState::Running
        | JobState::PauseRequested | JobState::Paused | JobState::CancelRequested | JobState::Interrupted)
        || (matches!(status, FormalRunStatus::Pending | FormalRunStatus::Running)
            && !completion_confirmed);
    let can_retry_followup = completion_confirmed
        && task_kind == FormalTaskKind::DailyCognitionAndTemporaryKnowledge
        && job_state == JobState::Failed
        && row.get::<_, Option<bool>>("followup_replayable") == Some(true)
        && matches!(row.get::<_, Option<String>>("job_retryability").as_deref(),
            Some("automatic" | "manual" | "after_condition"));
    Ok(XingshiManualRunStatus {
        run_id: row.get("run_id"), job_id, task_kind, period_key, effective_period_key,
        status, job_state, job_revision,
        created_at_unix_ms: manual_timestamp(row.get("created_at_unix_ms"))?,
        updated_at_unix_ms: manual_timestamp(row.get("observed_updated_at_unix_ms"))?,
        phase: row.get("phase"),
        phase_state: row.get("phase_state"),
        phase_attempt: row.get::<_, Option<Value>>("phase_attempt").and_then(|value| value.as_u64()),
        phase_max_attempts: row.get::<_, Option<Value>>("phase_max_attempts").and_then(|value| value.as_u64()),
        phase_started_at_unix_ms: row.get::<_, Option<Value>>("phase_started_at_unix_ms")
            .and_then(|value| value.as_u64()).filter(|value| *value > 0),
        retry_at_unix_ms: if job_state == JobState::Queued
            && row.get::<_, Option<Value>>("phase_attempt").and_then(|value| value.as_u64()).unwrap_or(0) > 0 {
            row.get::<_, Option<i64>>("available_at_unix_ms").map(manual_timestamp).transpose()?
        } else { None },
        progress,
        error_code: row.get::<_, Option<String>>("error_code").or_else(|| row.get("job_error_code")),
        error_cause_code: row.get("error_cause_code"),
        completion_confirmed, completed_at_unix_ms, source_cutoff_unix_ms, in_flight, can_retry_followup,
    })
}

pub(super) fn observe_manual_run_row(
    transaction: &mut postgres::Transaction<'_>, run_id: &str, workspace_id: &str,
) -> Result<postgres::Row, &'static str> {
    transaction.query_opt(
        "SELECT run.run_id, run.job_id, run.task_kind, run.period_key, run.status,
                run.revision, run.generation, run.created_at_unix_ms, run.error_code,
                run.timezone_name, run.window_start_unix_ms,
                run.window_end_exclusive_unix_ms, run.source_selection_json->>'end_before' AS end_before,
                queue.workspace_id AS job_workspace_id, queue.state AS job_state,
                queue.record_json->>'job_id' AS record_job_id,
                queue.record_json->>'workspace_id' AS record_workspace_id,
                queue.record_json->>'created_by' AS created_by,
                queue.record_json->>'job_type' AS job_type,
                queue.record_json->>'state' AS record_state,
                queue.record_json->'revision' AS job_revision,
                queue.record_json->'progress' AS progress,
                queue.record_json->'error'->>'code' AS job_error_code,
                GREATEST(run.updated_at_unix_ms, queue.updated_at_unix_ms) AS observed_updated_at_unix_ms,
                queue.available_at_unix_ms,
                observed_step.step->>'operation' AS phase,
                observed_step.step->>'state' AS phase_state,
                observed_step.step->'attempt' AS phase_attempt,
                observed_step.step->'max_attempts' AS phase_max_attempts,
                observed_step.step->'started_at_unix_ms' AS phase_started_at_unix_ms,
                COALESCE(observed_step.step->'error'->>'cause_code',
                         queue.record_json->'error'->>'cause_code') AS error_cause_code,
                queue.record_json->'error'->>'retryability' AS job_retryability,
                (jsonb_array_length(queue.record_json->'steps')=5
                 AND queue.record_json->>'current_step_id' IS NULL
                 AND queue.record_json->>'cancellation' IS NULL
                 AND NOT EXISTS (
                   SELECT 1 FROM jsonb_array_elements(queue.record_json->'steps') WITH ORDINALITY AS entry(step,ordinal)
                   WHERE CASE WHEN ordinal<5 THEN step->>'state' IS DISTINCT FROM 'succeeded'
                     ELSE step->>'step_id' IS DISTINCT FROM '05-finalize' OR step->>'operation' IS DISTINCT FROM 'xingshi.formal.finalize'
                       OR step->>'state' IS DISTINCT FROM 'failed' OR step->>'replay_policy' IS DISTINCT FROM 'idempotent'
                       OR NOT COALESCE((step->>'attempt')::bigint BETWEEN 1 AND 99,false)
                       OR step->'error'->>'retryability' IS DISTINCT FROM queue.record_json->'error'->>'retryability'
                   END)) AS followup_replayable,
                receipt.status AS receipt_status, receipt.completed_at_unix_ms,
                activation.status AS activation_status, activation.task_kind AS activation_kind,
                activation.period_key AS activation_period, manifest.created_at_unix_ms AS captured_at
         FROM yichen_xingshi.formal_runs AS run
         LEFT JOIN yichen_jobs.queue AS queue ON queue.job_id=run.job_id
         LEFT JOIN LATERAL (
           SELECT step FROM jsonb_array_elements(queue.record_json->'steps')
             WITH ORDINALITY AS entry(step, ordinal)
           ORDER BY CASE
             WHEN step->>'step_id'=queue.record_json->>'current_step_id' THEN 0
             WHEN step->>'state' IN ('failed','cancelled') THEN 1
             WHEN step->>'state' IN ('pending','interrupted','paused') AND step->'attempt' > '0'::jsonb THEN 2
             WHEN step->>'state' IN ('pending','interrupted','paused') THEN 3
             ELSE 4 END,
             CASE WHEN step->>'state'='succeeded' THEN -ordinal ELSE ordinal END
           LIMIT 1
         ) AS observed_step ON TRUE
         LEFT JOIN yichen_xingshi.run_receipts AS receipt ON receipt.run_id=run.run_id
         LEFT JOIN yichen_xingshi.formal_run_source_activations AS activation ON activation.run_id=run.run_id
         LEFT JOIN yichen_xingshi.formal_run_input_manifests AS manifest
           ON manifest.run_id=run.run_id AND manifest.workspace_id=run.workspace_id
         WHERE run.run_id=$1 AND run.workspace_id=$2",
        &[&run_id, &workspace_id],
    ).map_err(|_| "xingshi.manual.status_unavailable")?.ok_or("xingshi.formal_run_not_found")
}


fn try_manual_observation_lock<T>(mutex: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>, &'static str> {
    mutex.try_lock().map_err(|error| match error {
        std::sync::TryLockError::WouldBlock => "xingshi.formal.storage_busy",
        std::sync::TryLockError::Poisoned(_) => "xingshi.formal_state_unavailable",
    })
}

pub(super) fn manual_observation_transaction(client: &mut postgres::Client) -> Result<postgres::Transaction<'_>, &'static str> {
    let mut transaction = client.build_transaction().read_only(true)
        .start().map_err(|_| "xingshi.manual.status_unavailable")?;
    transaction.batch_execute("SET LOCAL statement_timeout='1000ms'; SET LOCAL lock_timeout='100ms'")
        .map_err(|_| "xingshi.manual.status_unavailable")?;
    Ok(transaction)
}

fn manual_timestamp(value: i64) -> Result<u64, &'static str> {
    u64::try_from(value).ok().filter(|value| *value > 0).ok_or("xingshi.manual.status_unavailable")
}

fn validate_manual_job_binding(workspace_id: &str, person_id: &str, job_id: &str, kind: FormalTaskKind,
    job_workspace: Option<&str>, record_workspace: Option<&str>, record_job: Option<&str>,
    created_by: Option<&str>, job_type: Option<&str>) -> Result<(), &'static str> {
    if job_workspace != Some(workspace_id) || record_workspace != Some(workspace_id)
        || record_job != Some(job_id) || created_by != Some(person_id)
        || job_type != Some(format!("xingshi.formal.{}", formal_task_name(kind)).as_str()) {
        return Err("xingshi.manual.status_unavailable");
    }
    Ok(())
}

fn validate_manual_completion_projection(status: FormalRunStatus, receipt_status: Option<&str>,
    completed_at: Option<u64>) -> Result<bool, &'static str> {
    let completed = matches!(status, FormalRunStatus::Completed | FormalRunStatus::CompletedNoop);
    match (completed, receipt_status, completed_at) {
        (true, Some(receipt), Some(time)) if serde_json::to_value(status).ok() == Some(json!(receipt)) && time > 0 => Ok(true),
        (false, None, None) => Ok(false),
        _ => Err("xingshi.manual.snapshot_changed"),
    }
}

pub(super) fn read_manual_settings(postgres: &DesktopPostgresState, workspace_id: &str)
    -> Result<FormalSettingsRecord, &'static str> {
    let probe = postgres.xingshi_schedule_probe()?;
    let mut connection = try_manual_observation_lock(&probe.client)?;
    let mut transaction = manual_observation_transaction(&mut connection)?;
    let row = transaction.query_opt(
        "SELECT workspace_id, enabled, timezone_name, binding_profile_id, revision,
                created_at_unix_ms, updated_at_unix_ms
         FROM yichen_xingshi.formal_settings WHERE workspace_id=$1", &[&workspace_id],
    ).map_err(|_| "xingshi.manual.status_unavailable")?
        .ok_or("xingshi.formal_settings_initialize_failed")?;
    transaction.commit().map_err(|_| "xingshi.manual.status_unavailable")?;
    Ok(FormalSettingsRecord {
        workspace_id: row.get("workspace_id"), enabled: row.get("enabled"),
        timezone_name: row.get("timezone_name"), binding_profile_id: row.get("binding_profile_id"),
        revision: manual_timestamp(row.get("revision"))?,
        created_at_unix_ms: manual_timestamp(row.get("created_at_unix_ms"))?,
        updated_at_unix_ms: manual_timestamp(row.get("updated_at_unix_ms"))?,
    })
}

fn is_manual_daily(kind: FormalTaskKind) -> bool {
    matches!(kind, FormalTaskKind::DailyEvent | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
        | FormalTaskKind::DailyRelationshipAndOrganization)
}

fn manual_status_error(error: XingshiFormalError) -> &'static str {
    if error.diagnostic_code() == "xingshi.formal.storage_busy" {
        "xingshi.formal.storage_busy"
    } else {
        "xingshi.manual.status_unavailable"
    }
}

pub(super) fn manual_runtime_disabled_reason(kind: FormalTaskKind, health: &XingshiFormalHealth) -> Option<&'static str> {
    if !health.postgres_ready { return Some("postgres_not_ready"); }
    if !health.runtime_ready { return Some("runtime_not_ready"); }
    if !health.worker_alive { return Some("worker_not_ready"); }
    if !health.scheduler_alive { return Some("scheduler_not_ready"); }
    if kind != FormalTaskKind::MonthlyBackup && !health.beichen_analysis_ready {
        return Some("model_not_ready");
    }
    None
}

fn manual_disabled_reason(kind: FormalTaskKind, now: u64, completed_at: Option<u64>,
    completed_period: bool, active: bool) -> Option<&'static str> {
    if active { return Some("in_flight"); }
    if is_manual_daily(kind) {
        if completed_at.is_some_and(|time| now.saturating_sub(time) <= MANUAL_DAILY_INTERVAL_MS) {
            return Some("interval_too_short");
        }
    } else if kind != FormalTaskKind::MonthlyBackup && completed_period {
        return Some("period_completed");
    }
    None
}

fn manual_initial_period_disabled_reason(kind: FormalTaskKind, period_key: &str, first_memory_at: Option<u64>,
    timezone_name: &str, now: u64, existing_target: bool) -> Result<Option<&'static str>, &'static str> {
    if existing_target { return Ok(None); }
    match yichen_xingshi_runtime::journal_initial_period_rejection(kind, period_key, first_memory_at, timezone_name, Some(now))
        .map_err(manual_status_error)? {
        Some("xingshi.manual.no_memory_yet") => Ok(Some("no_memory_yet")),
        Some("xingshi.manual.before_first_memory_period" | "xingshi.manual.period_not_closed") => {
            Ok(Some("before_first_memory_period"))
        }
        None => Ok(None),
        Some(_) => Err("xingshi.manual.status_unavailable"),
    }
}

fn manual_target_period(kind: FormalTaskKind, now: u64, timezone_name: &str) -> Result<String, &'static str> {
    let local = utc_ms_to_local(now, parse_iana_timezone(timezone_name)?)?;
    let today = local.date_naive();
    Ok(match kind {
        FormalTaskKind::DailyEvent | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
        | FormalTaskKind::DailyRelationshipAndOrganization => today.format("%Y-%m-%d").to_string(),
        FormalTaskKind::WeeklyJournal => (today - ChronoDuration::days(i64::from(today.weekday().num_days_from_monday()) + 7))
            .format("%G-W%V").to_string(),
        FormalTaskKind::MonthlyJournal => {
            let previous = today.with_day(1).ok_or("xingshi.formal_clock_invalid")? - ChronoDuration::days(1);
            previous.format("%Y-%m").to_string()
        }
        FormalTaskKind::YearlyJournal => format!("{:04}", today.year()),
        FormalTaskKind::MonthlyBackup => today.format("%Y-%m").to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_observation_lock_never_waits_for_another_reader_or_writer() {
        let mutex = Mutex::new(1);
        let held = mutex.lock().unwrap();
        assert_eq!(try_manual_observation_lock(&mutex).unwrap_err(), "xingshi.formal.storage_busy");
        drop(held);
        assert_eq!(*try_manual_observation_lock(&mutex).unwrap(), 1);
    }

    #[test]
    fn manual_observation_receipt_is_authoritative_not_progress_or_model_terminal() {
        assert!(!validate_manual_completion_projection(FormalRunStatus::Running, None, None).unwrap());
        assert!(validate_manual_completion_projection(FormalRunStatus::Completed, None, None).is_err());
        assert!(validate_manual_completion_projection(FormalRunStatus::Running, Some("completed"), Some(1)).is_err());
        assert!(validate_manual_completion_projection(FormalRunStatus::Completed, Some("completed_noop"), Some(1)).is_err());
        assert!(validate_manual_completion_projection(FormalRunStatus::CompletedNoop, Some("completed_noop"), Some(1)).unwrap());
    }

    #[test]
    fn manual_observation_rejects_other_workspace_owner_and_job_kind() {
        let check = |owner, workspace, kind| validate_manual_job_binding("workspace", "person", "job",
            FormalTaskKind::DailyEvent, Some(workspace), Some("workspace"), Some("job"), Some(owner), Some(kind));
        assert!(check("person", "workspace", "xingshi.formal.daily_event").is_ok());
        assert!(check("other", "workspace", "xingshi.formal.daily_event").is_err());
        assert!(check("person", "other", "xingshi.formal.daily_event").is_err());
        assert!(check("person", "workspace", "xingshi.formal.weekly_journal").is_err());
    }

    #[test]
    fn manual_status_observation_does_not_read_large_business_results_or_writer_store() {
        let source = include_str!("xingshi_manual.rs");
        let observation = source.split_once("fn read_manual_run(").unwrap().1
            .split_once("fn try_manual_observation_lock").unwrap().0;
        for forbidden in ["get_run_completion", "get_run_source_activation", "result_json", "canonical_value_sha256", "postgres.xingshi_formal()"] {
            assert!(!observation.contains(forbidden), "{forbidden}");
        }
        assert!(observation.contains("postgres.xingshi_schedule_probe()"));
        assert!(observation.contains("validate_manual_completion_projection"));
    }

    #[test]
    fn manual_runtime_reasons_follow_health_without_blocking_other_kinds() {
        let mut state = FormalHealthState {
            runtime_ready: true, worker_alive: true, postgres_ready: true,
            beichen_analysis_ready: true, running_runs: 1,
            ..FormalHealthState::default()
        };
        assert_eq!(manual_runtime_disabled_reason(FormalTaskKind::DailyEvent,
            &formal_health_snapshot(&state, SupervisorLiveness::Fresh)), None);
        assert_eq!(manual_runtime_disabled_reason(FormalTaskKind::DailyEvent,
            &formal_health_snapshot(&state, SupervisorLiveness::Stale)), Some("scheduler_not_ready"));
        state.beichen_analysis_ready = false;
        let health = formal_health_snapshot(&state, SupervisorLiveness::Fresh);
        assert_eq!(manual_runtime_disabled_reason(FormalTaskKind::DailyEvent, &health), Some("model_not_ready"));
        assert_eq!(manual_runtime_disabled_reason(FormalTaskKind::MonthlyBackup, &health), None);
        state.worker_alive = false;
        assert_eq!(manual_runtime_disabled_reason(FormalTaskKind::MonthlyBackup,
            &formal_health_snapshot(&state, SupervisorLiveness::Fresh)), Some("worker_not_ready"));
        state.postgres_ready = false;
        assert_eq!(manual_runtime_disabled_reason(FormalTaskKind::DailyEvent,
            &formal_health_snapshot(&state, SupervisorLiveness::Fresh)), Some("postgres_not_ready"));
    }

    #[test]
    fn manual_status_request_cannot_supply_an_owner_or_clock() {
        assert!(serde_json::from_value::<XingshiManualStatusRequest>(json!({})).is_ok());
        assert!(serde_json::from_value::<XingshiManualStatusRequest>(json!({"run_id":"xrun_fixture"})).is_ok());
        for request in [json!({"person_id":"other"}), json!({"workspace_id":"other"}), json!({"observed_at_unix_ms":1})] {
            assert!(serde_json::from_value::<XingshiManualStatusRequest>(request).is_err());
        }
    }

    #[test]
    fn manual_daily_interval_is_strict_and_never_uses_failure_time() {
        let completed = Some(10);
        assert_eq!(manual_disabled_reason(FormalTaskKind::DailyEvent, 10 + MANUAL_DAILY_INTERVAL_MS, completed, false, false), Some("interval_too_short"));
        assert_eq!(manual_disabled_reason(FormalTaskKind::DailyEvent, 11 + MANUAL_DAILY_INTERVAL_MS, completed, false, false), None);
        assert_eq!(manual_disabled_reason(FormalTaskKind::DailyEvent, 10, None, false, false), None);
        assert_eq!(manual_disabled_reason(FormalTaskKind::DailyEvent, 1, completed, false, false), Some("interval_too_short"));
    }

    #[test]
    fn manual_period_completion_and_active_tasks_are_separate_from_backup_interval() {
        assert_eq!(manual_disabled_reason(FormalTaskKind::WeeklyJournal, 10, None, true, false), Some("period_completed"));
        assert_eq!(manual_disabled_reason(FormalTaskKind::YearlyJournal, 10, None, false, true), Some("in_flight"));
        assert_eq!(manual_disabled_reason(FormalTaskKind::MonthlyBackup, 10, Some(10), true, false), None);
        assert_eq!(manual_disabled_reason(FormalTaskKind::MonthlyBackup, 10, Some(10), true, true), Some("in_flight"));
    }

    #[test]
    fn manual_targets_keep_content_periods_at_year_and_iso_week_boundaries() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:01:00+08:00").unwrap().timestamp_millis() as u64;
        let expected = ["2026-01-01", "2026-01-01", "2026-01-01", "2025-W52", "2025-12", "2026", "2026-01"];
        for (kind, expected) in MANUAL_TASK_KINDS.into_iter().zip(expected) {
            assert_eq!(manual_target_period(kind, now, "Asia/Hong_Kong").unwrap(), expected);
        }
        assert_eq!(manual_target_period(FormalTaskKind::YearlyJournal, now, "America/Los_Angeles").unwrap(), "2025");
    }

    #[test]
    fn manual_initial_period_reasons_never_block_existing_target_recovery() {
        let at = |value: &str| chrono::DateTime::parse_from_rfc3339(value).unwrap().timestamp_millis() as u64;
        let now = at("2026-10-15T12:00:00+08:00");
        let first = Some(at("2026-10-12T10:00:00+08:00"));
        for (kind, old, current, end) in [
            (FormalTaskKind::WeeklyJournal, "2026-W41", "2026-W42", "2026-10-19T00:00:00+08:00"),
            (FormalTaskKind::MonthlyJournal, "2026-09", "2026-10", "2026-11-01T00:00:00+08:00"),
        ] {
            assert_eq!(manual_initial_period_disabled_reason(kind, old, first, "Asia/Hong_Kong", now, false).unwrap(),
                Some("before_first_memory_period"));
            assert_eq!(manual_initial_period_disabled_reason(kind, current, None, "Asia/Hong_Kong", now, false).unwrap(),
                Some("no_memory_yet"));
            assert_eq!(manual_initial_period_disabled_reason(kind, old, None, "Asia/Hong_Kong", now, true).unwrap(), None);
            assert_eq!(manual_initial_period_disabled_reason(kind, current, first, "Asia/Hong_Kong", at(end), false).unwrap(), None);
        }
        assert_eq!(manual_initial_period_disabled_reason(FormalTaskKind::YearlyJournal, "2026", None,
            "Asia/Hong_Kong", now, false).unwrap(), None);
    }
}
