function createXingshiManualFixture(mode = "eligibility") {
  const now = Date.parse("2026-10-11T10:00:00+08:00");
  const kinds = ["daily_event", "daily_cognition_and_temporary_knowledge", "daily_relationship_and_organization", "weekly_journal", "monthly_journal", "yearly_journal", "monthly_backup"];
  const periods = ["2026-10-11", "2026-10-11", "2026-10-11", "2026-W40", "2026-09", "2026", "2026-10"];
  const run = (index, state = "running", confirmed = false) => ({
    run_id: `xrun_fixture_${index}`, job_id: `xjob_fixture_${index}`, task_kind: kinds[index], period_key: periods[index], effective_period_key: periods[index],
    status: confirmed ? "completed" : state === "failed" ? "failed" : "running", job_state: confirmed ? "succeeded" : state,
    job_revision: 4, created_at_unix_ms: now - 5000, phase: "xingshi.formal.daily_event",
    progress: { completed_units: 1, total_units: 4 }, error_code: state === "failed" ? "xingshi.formal.fixture_error" : null,
    completion_confirmed: confirmed, completed_at_unix_ms: confirmed ? now - 4 * 3600000 : null,
    source_cutoff_unix_ms: confirmed && index !== 6 ? now - 5 * 3600000 : null, in_flight: !confirmed && state !== "failed",
    can_retry_followup: false,
  });
  const tasks = kinds.map((kind, index) => ({
    task_kind: kind, period_key: periods[index], last_completed_at_unix_ms: null, last_completed_cutoff_unix_ms: null,
    completed_this_period: false, can_start: true, disabled_reason: null, active_run: null, last_attempt: null,
  }));
  if (mode === "eligibility") {
    Object.assign(tasks[1], { last_completed_at_unix_ms: now - 4 * 3600000, last_completed_cutoff_unix_ms: now - 5 * 3600000,
      can_start: false, disabled_reason: "interval_too_short" });
    Object.assign(tasks[2], { active_run: run(2), last_attempt: run(2), can_start: false, disabled_reason: "in_flight" });
    Object.assign(tasks[3], { last_completed_at_unix_ms: now - 4 * 3600000, last_completed_cutoff_unix_ms: now - 5 * 3600000,
      completed_this_period: true, can_start: false, disabled_reason: "period_completed", last_attempt: run(3, "succeeded", true) });
    tasks[4].last_attempt = run(4, "failed");
    Object.assign(tasks[6], { last_completed_at_unix_ms: now - 4 * 3600000, last_completed_cutoff_unix_ms: now - 5 * 3600000,
      completed_this_period: true, last_attempt: run(6, "succeeded", true) });
  }
  const fixture = { now, tasks, calls: [], mode, loseSubmissionResponse: false, loseFollowupResponse: false,
    settings: { enabled: false, timezone_name: "Asia/Hong_Kong", revision: 1 },
    health: { analysis_tasks_ready: true, backup_ready: true, worker_alive: true },
    makeRun: run,
  };
  fixture.hostRequest = async (action, payload = {}) => {
    fixture.calls.push({ action, payload: structuredClone(payload) });
    if (action === "settings_get") return structuredClone(fixture.settings);
    if (action === "health") return structuredClone(fixture.health);
    if (action === "settings_update") {
      if (payload.expected_revision !== fixture.settings.revision) throw new Error("fixture_revision_conflict");
      Object.assign(fixture.settings, { enabled: payload.enabled, revision: fixture.settings.revision + 1 });
      return structuredClone(fixture.settings);
    }
    if (action === "manual_status") {
      if (fixture.mode === "reading_failure") throw new Error("xingshi.manual.status_unavailable");
      if (!payload.run_id) {
        const tasks = structuredClone(fixture.tasks);
        for (const task of tasks) {
          const reasons = [["postgres_ready", "postgres_not_ready"], ["runtime_ready", "runtime_not_ready"],
            ["worker_alive", "worker_not_ready"], ["scheduler_alive", "scheduler_not_ready"],
            ...(task.task_kind === "monthly_backup" ? [] : [["beichen_analysis_ready", "model_not_ready"]])];
          const reason = reasons.find(([field]) => fixture.health[field] === false)?.[1];
          if (task.can_start && reason) Object.assign(task, { can_start: false, disabled_reason: reason });
        }
        return { kind: "overview", schema_version: 1, observed_at_unix_ms: fixture.now,
          timezone_name: fixture.settings.timezone_name, tasks };
      }
      const status = fixture.tasks.flatMap(task => [task.active_run, task.last_attempt]).find(status => status?.run_id === payload.run_id);
      if (!status) throw new Error("fixture_run_not_found");
      return structuredClone({ kind: "run", schema_version: 1, observed_at_unix_ms: fixture.now,
        timezone_name: fixture.settings.timezone_name, run: status });
    }
    if (action === "run_once") {
      const index = kinds.indexOf(payload.task_kind);
      if (index < 0 || payload.period_key !== fixture.tasks[index].period_key) throw new Error("fixture_wrong_task_dispatch");
      const task = fixture.tasks[index];
      if (!task.can_start && !task.active_run) throw new Error(`xingshi.manual.${task.disabled_reason}`);
      const duplicate = Boolean(task.active_run);
      const status = task.active_run || { ...run(index), created_at_unix_ms: fixture.now, job_state: "queued", status: "pending", progress: { completed_units: 0 } };
      Object.assign(task, { active_run: status, last_attempt: status, can_start: false, disabled_reason: "in_flight" });
      if (fixture.loseSubmissionResponse) throw new Error("xingshi.formal_desktop_host_timeout");
      return { run_id: status.run_id, job_id: status.job_id, duplicate };
    }
    if (action === "followup_retry") {
      const task = fixture.tasks.find(task => task.last_attempt?.job_id === payload.job_id);
      const status = task?.last_attempt;
      if (status?.can_retry_followup !== true || status.job_revision !== payload.expected_revision) {
        throw new Error("xingshi.formal_followup_retry_rejected");
      }
      Object.assign(status, { job_state: "queued", job_revision: status.job_revision + 1,
        error_code: null, in_flight: true, can_retry_followup: false });
      Object.assign(task, { active_run: status, can_start: false, disabled_reason: "in_flight" });
      if (fixture.loseFollowupResponse) throw new Error("xingshi.formal_desktop_host_timeout");
      return { job_id: status.job_id, state: "queued", revision: status.job_revision };
    }
    throw new Error(`Unexpected fixture action ${action}`);
  };
  return fixture;
}
