use super::*;

const LOCKED: &str = "xingshi.formal.external_access_locked";
const UNKNOWN: &str = "xingshi.formal.external_access_unknown";
const CHANGED: &str = "xingshi.formal.external_access_changed";
const ORGANIZATION_KINDS: [&str; 6] = [
    "daily_event", "daily_cognition_and_temporary_knowledge",
    "daily_relationship_and_organization", "weekly_journal", "monthly_journal", "yearly_journal",
];

const HISTORY_WATERMARK_SQL: &str = r#"
SELECT count(*) AS run_count, COALESCE(sum(run.revision),0)::text AS run_revision_sum,
       COALESCE(max(run.updated_at_unix_ms),0) AS run_updated_at,
       count(queue.job_id) AS job_count, COALESCE(sum(queue.revision),0)::text AS job_revision_sum,
       COALESCE(max(queue.updated_at_unix_ms),0) AS job_updated_at
FROM yichen_xingshi.formal_runs AS run
LEFT JOIN yichen_jobs.queue AS queue ON queue.job_id=run.job_id
WHERE run.workspace_id=$1 AND run.task_kind=ANY($2)
"#;

const ACTIVE_METADATA_SQL: &str = r#"
WITH selected AS (
    SELECT run.run_id FROM yichen_xingshi.formal_runs AS run
    WHERE run.workspace_id=$1 AND run.task_kind=ANY($2) AND run.status IN ('pending','running')
    UNION
    SELECT run.run_id FROM yichen_jobs.queue AS queue
    JOIN yichen_xingshi.formal_runs AS run ON run.job_id=queue.job_id
    WHERE run.workspace_id=$1 AND run.task_kind=ANY($2)
      AND queue.state IN ('queued','running','paused')
)
SELECT run.task_kind, run.run_id, run.generation, run.revision, run.status,
       run.job_id, queue.state AS storage_job_state, queue.workspace_id AS job_workspace,
       queue.record_json->>'job_id' AS record_job,
       queue.record_json->>'workspace_id' AS record_workspace,
       queue.record_json->>'created_by' AS job_owner,
       queue.record_json->>'job_type' AS job_type,
       queue.record_json->>'state' AS job_state,
       queue.revision AS job_revision, queue.record_json->'revision' AS record_revision
FROM selected
JOIN yichen_xingshi.formal_runs AS run ON run.run_id=selected.run_id
LEFT JOIN yichen_jobs.queue AS queue ON queue.job_id=run.job_id
ORDER BY run.run_id LIMIT 65
"#;

#[derive(Clone, Debug, Serialize)]
pub(crate) struct XingshiExternalAccessStatus {
    pub schema_version: u8,
    pub state: &'static str,
    pub reason: Option<&'static str>,
    pub observed_at_unix_ms: u64,
    pub person_id: String,
    pub personal_workspace_id: String,
    pub runtime_generation: u64,
    pub lifecycle_token: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct HistoryWatermark {
    run_count: i64,
    run_revision_sum: String,
    run_updated_at: i64,
    job_count: i64,
    job_revision_sum: String,
    job_updated_at: i64,
}

pub(crate) struct ExternalAccessAdmission {
    person_id: String,
    workspace_id: String,
    personal_workspace_id: String,
    generation: u64,
    token: String,
}

impl ExternalAccessAdmission {
    /// No execution lock is held. Reject stale read responses, and recheck a
    /// human mutation immediately before its existing authoritative boundary.
    pub(crate) fn recheck(&self, app: &AppHandle) -> Result<(), &'static str> {
        let identity = app.state::<DesktopIdentityState>();
        if identity.authenticated_person_id()?.as_deref() != Some(self.person_id.as_str())
            || identity.authenticated_workspace_id()?.as_deref() != Some(self.personal_workspace_id.as_str())
            || crate::authenticated_workspace_database_key_for_person(app, &self.person_id)? != self.workspace_id {
            return Err("identity.session_changed");
        }
        let state = app.state::<DesktopXingshiFormalState>();
        let (locked, token, generation) = observe_metadata(app, &self.person_id, &self.workspace_id, &state)?;
        if locked { return Err(LOCKED); }
        if generation != self.generation || token != self.token { return Err(CHANGED); }
        Ok(())
    }
}

pub(crate) fn require_authenticated(app: &AppHandle) -> Result<ExternalAccessAdmission, &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    let person_id = identity.authenticated_person_id()?.ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(app, &person_id)?;
    require(app, &person_id, &workspace_id)
}

pub(crate) fn require(app: &AppHandle, person_id: &str, workspace_id: &str)
    -> Result<ExternalAccessAdmission, &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    if identity.authenticated_person_id()?.as_deref() != Some(person_id) {
        return Err("identity.session_changed");
    }
    let personal_workspace_id = identity.authenticated_workspace_id()?.ok_or("identity.authentication_required")?;
    if crate::authenticated_workspace_database_key_for_person(app, person_id)? != workspace_id {
        return Err("identity.session_changed");
    }
    let state = app.state::<DesktopXingshiFormalState>();
    let (locked, token, generation) = observe_metadata(app, person_id, workspace_id, &state)?;
    if locked { return Err(LOCKED); }
    if identity.authenticated_person_id()?.as_deref() != Some(person_id)
        || identity.authenticated_workspace_id()?.as_deref() != Some(personal_workspace_id.as_str()) {
        return Err("identity.session_changed");
    }
    Ok(ExternalAccessAdmission { person_id: person_id.to_owned(), workspace_id: workspace_id.to_owned(),
        personal_workspace_id, generation, token })
}

// Small, independent, read-only lifecycle observation. In particular this is
// not manual_status, a business-store read, or a model-ownership handshake.
fn observe_metadata(app: &AppHandle, person_id: &str, workspace_id: &str,
    state: &DesktopXingshiFormalState) -> Result<(bool, String, u64), &'static str> {
    let generation = state.hot_reload_generation.load(Ordering::Acquire);
    {
        let transition = state.identity_transition_active.try_lock().map_err(|_| UNKNOWN)?;
        if transition.active.is_some() { return Err(UNKNOWN); }
        if state.offline_recovery_active() { return Err("xingshi.offline_recovery_active"); }
    }
    let postgres = app.state::<DesktopPostgresState>();
    if postgres.active_workspace_database_key()?.as_deref() != Some(workspace_id) { return Err(UNKNOWN); }
    let probe = postgres.xingshi_schedule_probe().map_err(|_| UNKNOWN)?;
    let (locked, token) = read_metadata_snapshot(&probe, person_id, workspace_id)?;
    if state.offline_recovery_active() { return Err("xingshi.offline_recovery_active"); }
    {
        let transition = state.identity_transition_active.try_lock().map_err(|_| UNKNOWN)?;
        if transition.active.is_some() { return Err(UNKNOWN); }
    }
    if state.hot_reload_generation.load(Ordering::Acquire) != generation
        || postgres.active_workspace_database_key()?.as_deref() != Some(workspace_id) {
        return Err(UNKNOWN);
    }
    Ok((locked, token, generation))
}

fn read_metadata_snapshot(probe: &PostgresFormalScheduleProbe, person_id: &str, workspace_id: &str)
    -> Result<(bool, String), &'static str> {
    let mut client = probe.client.try_lock().map_err(|_| UNKNOWN)?;
    let mut transaction = client.build_transaction().read_only(true)
        .isolation_level(postgres::IsolationLevel::RepeatableRead).start().map_err(|_| UNKNOWN)?;
    transaction.batch_execute("SET LOCAL statement_timeout='1000ms'; SET LOCAL lock_timeout='100ms'")
        .map_err(|_| UNKNOWN)?;
    let kinds = ORGANIZATION_KINDS.map(str::to_owned).to_vec();
    // Queue times are wall-clock values, not monotonic watermarks. The scalar
    // revision sum detects retries of any old job, including same-ms or clock-
    // regressed retries that start and end between two observations. Normal
    // queue execution retains these rows; offline replacement has separate
    // fencing. Trusted online history-row replacement retains its original
    // restoration/CAS authority, not an atomic guarantee from this observer.
    let row = transaction.query_one(HISTORY_WATERMARK_SQL, &[&workspace_id, &kinds]).map_err(|_| UNKNOWN)?;
    let watermark = HistoryWatermark { run_count: row.get("run_count"),
        run_revision_sum: row.get("run_revision_sum"), run_updated_at: row.get("run_updated_at"),
        job_count: row.get("job_count"), job_revision_sum: row.get("job_revision_sum"),
        job_updated_at: row.get("job_updated_at") };
    if watermark.run_count < 0 || watermark.job_count < 0 || watermark.job_count > watermark.run_count
        || watermark.run_updated_at < 0 || watermark.job_updated_at < 0
        || [&watermark.run_revision_sum, &watermark.job_revision_sum].iter()
            .any(|value| value.is_empty() || value.len() > 64 || !value.bytes().all(|byte| byte.is_ascii_digit())) {
        return Err(UNKNOWN);
    }
    let rows = transaction.query(ACTIVE_METADATA_SQL, &[&workspace_id, &kinds]).map_err(|_| UNKNOWN)?;
    if rows.len() > 64 { return Err(UNKNOWN); }
    let mut locked = false;
    for row in rows {
        let status: String = row.get("status");
        let job_state: Option<String> = row.get("job_state");
        let kind: String = row.get("task_kind");
        let job_revision = row.get::<_, Option<i64>>("job_revision");
        if let Some(job_state) = job_state.as_deref() {
            let job_id: String = row.get("job_id");
            if row.get::<_, Option<String>>("job_workspace").as_deref() != Some(workspace_id)
                || row.get::<_, Option<String>>("record_workspace").as_deref() != Some(workspace_id)
                || row.get::<_, Option<String>>("record_job").as_deref() != Some(job_id.as_str())
                || row.get::<_, Option<String>>("job_owner").as_deref() != Some(person_id)
                || row.get::<_, Option<String>>("job_type").as_deref() != Some(format!("xingshi.formal.{kind}").as_str())
                || !persisted_job_state_matches(row.get::<_, Option<String>>("storage_job_state").as_deref(), job_state)
                || !job_revision.is_some_and(|revision| revision > 0)
                || row.get::<_, Option<Value>>("record_revision").and_then(|value| value.as_i64()) != job_revision {
                return Err(UNKNOWN);
            }
        } else if row.get::<_, Option<String>>("storage_job_state").is_some() {
            return Err(UNKNOWN);
        }
        locked |= lifecycle_active(&status, job_state.as_deref())?;
        let generation: i64 = row.get("generation");
        let revision: i64 = row.get("revision");
        if generation <= 0 || revision <= 0 { return Err(UNKNOWN); }
    }
    // A committed cognition run remains locked while its original job applies
    // downstream reflection/governance. The run's commit is not the final end.
    transaction.commit().map_err(|_| UNKNOWN)?;
    let token = serde_json::to_string(&watermark).map_err(|_| UNKNOWN)?;
    Ok((locked, token))
}

fn persisted_job_state_matches(stored: Option<&str>, logical: &str) -> bool {
    stored == Some(logical) || (stored == Some("running") && matches!(logical, "pause_requested" | "cancel_requested" | "interrupted"))
}

fn lifecycle_active(status: &str, job_state: Option<&str>) -> Result<bool, &'static str> {
    let run_active = match status {
        "pending" | "running" => true,
        "blocked" | "completed" | "completed_noop" | "failed" | "cancelled" => false,
        _ => return Err(UNKNOWN),
    };
    let job_active = match job_state {
        Some("created" | "queued" | "running" | "pause_requested" | "paused" | "cancel_requested" | "interrupted") => true,
        Some("succeeded" | "failed" | "cancelled") | None => false,
        _ => return Err(UNKNOWN),
    };
    Ok(run_active || job_active)
}

#[tauri::command]
pub(crate) fn xingshi_external_access_status(app: AppHandle,
    request: CommandEnvelope<XingshiFormalEmptyRequest>)
    -> Result<CommandResponseEnvelope<XingshiExternalAccessStatus>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.formal.external_access.status")?;
    let identity = app.state::<DesktopIdentityState>();
    let person_id = identity.authenticated_person_id()?.ok_or("identity.authentication_required")?;
    let personal_workspace_id = identity.authenticated_workspace_id()?.ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    let state = app.state::<DesktopXingshiFormalState>();
    let observation = observe_metadata(&app, &person_id, &workspace_id, &state);
    let (access, reason, lifecycle_token, runtime_generation) = match observation {
        Ok((locked, token, generation)) => (if locked { "locked" } else { "available" },
            locked.then_some(LOCKED), Some(token), generation),
        Err(reason) => ("unknown", Some(reason), None, state.hot_reload_generation.load(Ordering::Acquire)),
    };
    if identity.authenticated_person_id()?.as_deref() != Some(person_id.as_str())
        || identity.authenticated_workspace_id()?.as_deref() != Some(personal_workspace_id.as_str())
        || crate::authenticated_workspace_database_key_for_person(&app, &person_id)? != workspace_id {
        return Err("identity.session_changed");
    }
    let result = XingshiExternalAccessStatus { schema_version: 1, state: access, reason,
        observed_at_unix_ms: ipc::unix_time_ms()?, person_id, personal_workspace_id, runtime_generation, lifecycle_token };
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[cfg(test)]
#[path = "xingshi_external_access_pg_tests.rs"]
pub(super) mod postgres_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_access_lifetime_includes_yield_pause_and_cancel_request() {
        for job in ["created", "queued", "running", "pause_requested", "paused", "cancel_requested", "interrupted"] {
            assert!(lifecycle_active("running", Some(job)).unwrap());
            assert!(lifecycle_active("completed", Some(job)).unwrap());
        }
        assert!(lifecycle_active("pending", None).unwrap());
        for status in ["blocked", "completed", "completed_noop", "failed", "cancelled"] {
            assert!(!lifecycle_active(status, Some("succeeded")).unwrap());
        }
        assert_eq!(lifecycle_active("unknown", None), Err(UNKNOWN));
        assert_eq!(lifecycle_active("completed", Some("unknown")), Err(UNKNOWN));
    }

    #[test]
    fn external_access_observation_has_no_execution_or_content_dependency() {
        let source = include_str!("xingshi_external_access.rs");
        let observation = source.split_once("fn observe_metadata(").unwrap().1
            .split_once("fn lifecycle_active(").unwrap().0;
        for forbidden in ["xingshi_formal()", "manual_status", "activate_person", "wake()", "sha256", "checkpoint", "result_json", "review"] {
            assert!(!observation.contains(forbidden), "{forbidden}");
        }
        assert!(observation.contains("try_lock()"));
        assert!(observation.contains("read_only(true)"));
        assert!(observation.contains("HISTORY_WATERMARK_SQL"));
        assert!(!HISTORY_WATERMARK_SQL.contains("record_json"));
        assert!(HISTORY_WATERMARK_SQL.contains("sum(queue.revision)"));
    }

    #[test]
    fn external_access_watermark_changes_even_when_both_snapshots_are_terminal() {
        let before = HistoryWatermark { run_count: 10, run_revision_sum: "30".to_owned(),
            run_updated_at: 200, job_count: 10, job_revision_sum: "40".to_owned(), job_updated_at: 200 };
        let mut after = before.clone();
        after.job_revision_sum = "43".to_owned();
        assert_ne!(serde_json::to_string(&before).unwrap(), serde_json::to_string(&after).unwrap());
        let mut changed = before.clone();
        changed.run_revision_sum = "31".to_owned();
        assert_ne!(serde_json::to_string(&before).unwrap(), serde_json::to_string(&changed).unwrap());
    }

    #[test]
    fn external_access_cognition_commit_keeps_downstream_application_locked() {
        for status in ["completed", "completed_noop"] {
            for downstream in ["running", "queued", "paused", "cancel_requested"] {
                assert!(lifecycle_active(status, Some(downstream)).unwrap());
            }
            for terminal in ["succeeded", "failed", "cancelled"] {
                assert!(!lifecycle_active(status, Some(terminal)).unwrap());
            }
        }
        assert!(persisted_job_state_matches(Some("running"), "pause_requested"));
        assert!(persisted_job_state_matches(Some("running"), "cancel_requested"));
        assert!(persisted_job_state_matches(Some("running"), "interrupted"));
        assert!(!persisted_job_state_matches(Some("paused"), "interrupted"));
        assert!(!persisted_job_state_matches(Some("succeeded"), "running"));
    }
}
