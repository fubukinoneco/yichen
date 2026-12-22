const XINGSHI_MANUAL_CHAINS = Object.freeze([
  { kind: "daily_event", title: "事件整理", about: "提炼重要经历，保留可回看的事件与来源。" },
  { kind: "daily_cognition_and_temporary_knowledge", title: "认知与临时知识整理", about: "形成或修正认知，整理当前仍有用的临时知识。" },
  { kind: "daily_relationship_and_organization", title: "关系与组织整理", about: "梳理人物关系、社会组织及成员关系。" },
  { kind: "weekly_journal", title: "周记", about: "回看上周真实发生的事，留下这一周的记录。" },
  { kind: "monthly_journal", title: "月记", about: "总结上月经历，留下对接下来一个月的期待。" },
  { kind: "yearly_journal", title: "年记", about: "回顾上一年，表达对新一年的期待与心愿。" },
]);
let xingshiManualViewCleanup = null;
let xingshiManualObservationContext = null;

function xingshiManualTimestamp(value, timezone) {
  if (!Number.isSafeInteger(value) || value <= 0) return "尚未成功整理";
  return new Intl.DateTimeFormat("zh-CN", {
    timeZone: timezone, year: "numeric", month: "2-digit", day: "2-digit",
    hour: "2-digit", minute: "2-digit", hour12: false,
  }).format(new Date(value));
}

function xingshiManualPeriodLabel(kind, period) {
  if (kind === "weekly_journal") {
    const match = /^(\d{4})-W(\d{2})$/.exec(period);
    return match ? `${match[1]}年第${Number(match[2])}周` : period;
  }
  if (kind === "monthly_journal") {
    const match = /^(\d{4})-(\d{2})$/.exec(period);
    return match ? `${match[1]}年${Number(match[2])}月` : period;
  }
  if (kind === "yearly_journal") return `${period}年年记，回顾${Number(period) - 1}年`;
  return "";
}

function xingshiManualReason(row, timezone = "Asia/Hong_Kong") {
  if (!row) return "未能核对整理状态";
  if (row.disabled_reason === "in_flight") return "已有后台任务";
  if (row.disabled_reason === "interval_too_short") return "间隔太短";
  if (row.disabled_reason === "period_completed") {
    return row.task_kind === "yearly_journal" ? "本年度已整理" : "本期已整理";
  }
  if (row.disabled_reason === "no_memory_yet") return "尚无记忆，暂不能整理";
  if (row.disabled_reason === "before_first_memory_period") {
    return Number.isSafeInteger(row.earliest_available_at_unix_ms) && row.earliest_available_at_unix_ms > 0
      ? `${xingshiManualTimestamp(row.earliest_available_at_unix_ms, timezone)} 起可整理首期${row.task_kind === "weekly_journal" ? "周记" : "月记"}`
      : "首条记忆所在周期尚未结束";
  }
  const runtimeReasons = {
    postgres_not_ready: "星识数据库尚未就绪，请核对运行状态",
    runtime_not_ready: "整理流程尚未就绪，请核对流程绑定",
    worker_not_ready: "整理执行器未运行，请核对后台状态",
    scheduler_not_ready: "调度器未就绪或心跳过期，请核对后台状态",
    model_not_ready: "整理模型尚未就绪，请核对模型服务连接",
  };
  if (runtimeReasons[row.disabled_reason]) return runtimeReasons[row.disabled_reason];
  return row.can_start ? "可以整理" : "当前不可整理";
}

function xingshiManualReadinessReason(health, kind) {
  if (!health) return "未能核对后台状态，请刷新后重试";
  if (health.postgres_ready === false) return "星识数据库尚未就绪，请核对运行状态";
  if (health.runtime_ready === false) return "整理流程尚未就绪，请核对流程绑定";
  if (health.worker_alive === false) return "整理执行器未运行，请核对后台状态";
  if (health.scheduler_alive === false) return "调度器未就绪或心跳过期，请核对后台状态";
  if (kind !== "monthly_backup" && health.beichen_analysis_ready === false) return "整理模型尚未就绪，请核对模型服务连接";
  if ((kind === "monthly_backup" ? health.backup_ready : health.analysis_tasks_ready) === true) return null;
  return "后台就绪状态尚未确认，请刷新后重试";
}

function xingshiManualAdmissionMessage(error) {
  const messages = {
    "xingshi.manual.in_flight": "同类任务仍在进行，本次未建立新任务。请刷新查看原任务。",
    "xingshi.manual.interval_too_short": "距上次成功整理尚未超过22小时，本次未建立任务。",
    "xingshi.manual.period_completed": "本期已完成整理，本次未建立任务。",
    "xingshi.manual.no_memory_yet": "记忆库尚无记忆，本次未建立周记或月记任务。",
    "xingshi.manual.before_first_memory_period": "本期早于首条记忆所在周期，本次未建立任务。请等首个记忆周期结束后再整理。",
    "xingshi.manual.period_not_closed": "本期尚未结束，本次未建立任务。",
    "xingshi.formal.yearly_period_conflict": "年记的历史周期与本期冲突，本次未建立任务。请检查原年记任务，不要重复提交。",
    "xingshi.manual.completion_evidence_unavailable": "上次完成凭据尚未核对，本次未建立任务。请刷新或检查系统日志。",
    "xingshi.manual.job_state_unavailable": "同类任务的后台状态尚未核对，本次未建立新任务。请刷新或检查系统日志。",
    "xingshi.manual.postgres_not_ready": "星识数据库尚未就绪，本次未建立任务。",
    "xingshi.manual.runtime_not_ready": "整理流程尚未就绪，本次未建立任务。",
    "xingshi.manual.worker_not_ready": "整理执行器未运行，本次未建立任务。",
    "xingshi.manual.scheduler_not_ready": "调度器尚未就绪，本次未建立任务。",
    "xingshi.manual.model_not_ready": "整理模型尚未就绪，本次未建立任务。",
    "xingshi.formal_followup_retry_rejected": "原任务的后续状态已经变化或不可重试，请刷新核对；认知结果仍已保存。",
    "xingshi.formal_followup_completion_unconfirmed": "暂不能核对原任务的保存凭据，未重试后续。请刷新或检查系统日志。",
    "beichen.personal_mode_required": "当前模式不能执行北辰中枢（AI）的个人任务，本次未提交。请回到个人模式核对原任务。",
  };
  return messages[String(error?.code || error?.message || error)] || null;
}

function xingshiManualPhaseLabel(run) {
  const phases = {
    "xingshi.formal.preflight": "核对任务",
    "xingshi.formal.source_manifest": "读取来源",
    "xingshi.formal.daily_event": "整理事件",
    "xingshi.formal.daily_cognition_and_temporary_knowledge": "整理认知与临时知识",
    "xingshi.formal.daily_relationship_and_organization": "整理关系与组织",
    "xingshi.formal.weekly_journal_write": "填写周记",
    "xingshi.formal.monthly_journal_write": "填写月记",
    "xingshi.formal.yearly_journal_write": "填写年记",
    "xingshi.formal.commit": "保存整理结果",
    "xingshi.formal.backup": "备份数据",
    "xingshi.formal.finalize": "确认完成状态",
  };
  return phases[run?.phase] || "";
}

function xingshiManualRunPresentation(run) {
  if (!run) return { text: "", progress: null, tone: "", state: "", phase: "" };
  const phase = xingshiManualPhaseLabel(run);
  const waitingRetry = run.job_state === "queued" && run.phase_attempt > 0;
  const present = (text, state, tone = "") => ({ text, progress: null, tone, state, phase });
  if (run.completion_confirmed) {
    if (run.task_kind === "daily_cognition_and_temporary_knowledge" && run.job_state !== "succeeded") {
      const followupStates = {
        created: "等待反思后续", queued: "反思后续等待执行或重试", running: "正在处理反思后续",
        pause_requested: "反思后续正在暂停", paused: "反思后续已暂停",
        cancel_requested: "反思后续取消请求已接受，等待后台结束", interrupted: "反思后续中断，等待恢复",
        failed: "反思后续失败", cancelled: "反思后续已取消，已有结果保留",
      };
      return present("认知已整理并保存；" + (waitingRetry ? "反思后续等待重试"
        : followupStates[run.job_state] || "后续状态待确认") + xingshiManualRunProblem(run),
      waitingRetry ? "retrying" : run.job_state,
      ["failed", "cancelled", "interrupted"].includes(run.job_state) ? "warning" : "");
    }
    if (run.task_kind !== "monthly_backup" && run.job_state !== "succeeded") {
      const closingStates = {
        created: "等待后续收尾", queued: "后续收尾等待执行", running: "正在完成后续收尾",
        pause_requested: "后续收尾正在暂停", paused: "后续收尾已暂停",
        cancel_requested: "后续收尾取消请求已接受，等待后台结束", interrupted: "后续收尾中断，等待恢复",
        failed: "后续收尾失败", cancelled: "后续收尾已取消",
      };
      return present("结果已保存，" + (waitingRetry ? "后续收尾等待重试"
        : closingStates[run.job_state] || "后续收尾状态待确认") + xingshiManualRunProblem(run),
      waitingRetry ? "retrying" : run.job_state,
      ["failed", "cancelled", "interrupted"].includes(run.job_state) ? "warning" : "");
    }
    return present(run.task_kind === "monthly_backup" ? "备份已完成" : "已整理并保存", "completed", "success");
  }
  const states = {
    created: "任务已建立", queued: "等待后台执行", pause_requested: "正在暂停",
    paused: "已由用户暂停", cancel_requested: "取消请求已接受，等待后台结束", cancelled: "已取消，未提交结果已撤回",
    failed: "整理失败，未推进整理时间", interrupted: "任务中断，等待后台恢复",
  };
  if (states[run.job_state]) {
    return present((waitingRetry ? "等待重试" : states[run.job_state]) + xingshiManualRunProblem(run),
      waitingRetry ? "retrying" : run.job_state,
      ["failed", "cancelled", "interrupted"].includes(run.job_state) ? "warning" : "");
  }
  if (["failed", "cancelled"].includes(run.status)) {
    return present((run.status === "failed" ? "整理失败，未推进整理时间" : "已取消，未提交结果已撤回")
      + xingshiManualRunProblem(run), run.status, "warning");
  }
  // A job step or elapsed time cannot measure the model's completed work.
  return present(run.job_state === "succeeded" ? "结果待确认，等待保存凭据"
    : phase ? `正在${phase}` : "后台处理中，具体阶段待确认",
  run.job_state === "succeeded" ? "confirming" : "running");
}

function xingshiManualRunProblem(run) {
  if (!run.error_code && !run.error_cause_code) return "";
  if (String(run.error_code).startsWith("xingshi.formal.cancel.") || run.error_code === "xingshi.formal_cancelled") return "";
  const stage = run.completion_confirmed && run.task_kind === "daily_cognition_and_temporary_knowledge" ? "反思后续"
    : run.phase === "xingshi.formal.source_manifest" ? "来源读取" : run.phase === "xingshi.formal.commit" ? "结果保存"
    : run.phase === "xingshi.formal.finalize" ? "完成确认" : run.phase === "xingshi.formal.preflight" ? "任务核对"
    : xingshiManualPhaseLabel(run) || "认知整理";
  const code = String(run.error_cause_code || run.error_code).toLowerCase();
  const reason = code === "hub-agent-tool-failure-limit" ? "工具调用连续失败，已达到本次任务的失败上限"
    : /timeout/.test(code) ? "响应超时" : /model|provider|channel/.test(code) ? "模型服务连接当前无法使用"
    : /source|memory/.test(code) ? "来源未能完整核对" : /hash|integrity|contract|output/.test(code) ? "结果完整性未通过核对"
    : /storage|database|postgres/.test(code) ? "存储暂不可用" : "处理未成功";
  return `；${stage}：${reason}`;
}

function xingshiManualRunIsOlder(run, previous) {
  if (!run || !previous) return false;
  if (run.run_id !== previous.run_id) return run.created_at_unix_ms < previous.created_at_unix_ms;
  if (Number.isSafeInteger(run.job_revision) && Number.isSafeInteger(previous.job_revision)
    && run.job_revision !== previous.job_revision) return run.job_revision < previous.job_revision;
  if (previous.completion_confirmed && !run.completion_confirmed) return true;
  return Number.isSafeInteger(run.updated_at_unix_ms) && Number.isSafeInteger(previous.updated_at_unix_ms)
    && run.updated_at_unix_ms < previous.updated_at_unix_ms;
}

function xingshiManualSettleRow(row, run, observedAt) {
  if (xingshiManualRunIsOlder(run, row.active_run || row.last_attempt)) return false;
  row.last_attempt = run;
  row.active_run = run.in_flight ? run : null;
  if (run.completion_confirmed) {
    row.last_completed_at_unix_ms = run.completed_at_unix_ms;
    row.last_completed_cutoff_unix_ms = run.source_cutoff_unix_ms;
    if ((run.effective_period_key || run.period_key) === row.period_key) row.completed_this_period = true;
  }
  if (run.in_flight) {
    row.can_start = false;
    row.disabled_reason = "in_flight";
    return;
  }
  if (["no_memory_yet", "before_first_memory_period"].includes(row.disabled_reason)) {
    if (row.completed_this_period) row.disabled_reason = "period_completed";
    row.can_start = false;
    return;
  }
  if (["postgres_not_ready", "runtime_not_ready", "worker_not_ready", "scheduler_not_ready", "model_not_ready"].includes(row.disabled_reason)) {
    row.can_start = false;
    return;
  }
  if (row.task_kind.startsWith("daily_")) {
    row.disabled_reason = row.last_completed_at_unix_ms !== null
      && observedAt - row.last_completed_at_unix_ms <= 22 * 60 * 60 * 1000 ? "interval_too_short" : null;
  } else {
    row.disabled_reason = row.task_kind !== "monthly_backup" && row.completed_this_period ? "period_completed" : null;
  }
  row.can_start = row.disabled_reason === null;
}

function validateXingshiManualSnapshot(value) {
  const expected = [...XINGSHI_MANUAL_CHAINS.map(chain => chain.kind), "monthly_backup"];
  if (value?.kind !== "overview" || value.schema_version !== 1
    || !Number.isSafeInteger(value.observed_at_unix_ms) || !Array.isArray(value.tasks)
    || value.tasks.length !== expected.length
    || expected.some(kind => value.tasks.filter(task => task.task_kind === kind).length !== 1)
    || value.tasks.some(task => typeof task.period_key !== "string" || typeof task.can_start !== "boolean"
      || typeof task.completed_this_period !== "boolean"
      || ![null, "in_flight", "interval_too_short", "period_completed", "postgres_not_ready",
        "runtime_not_ready", "worker_not_ready", "scheduler_not_ready", "model_not_ready",
        "no_memory_yet", "before_first_memory_period"].includes(task.disabled_reason)
      || (task.earliest_available_at_unix_ms !== undefined && task.earliest_available_at_unix_ms !== null
        && (!Number.isSafeInteger(task.earliest_available_at_unix_ms) || task.earliest_available_at_unix_ms <= 0))
      || (["no_memory_yet", "before_first_memory_period"].includes(task.disabled_reason)
        && !["weekly_journal", "monthly_journal"].includes(task.task_kind))
      || (task.disabled_reason === "before_first_memory_period"
        && (!Number.isSafeInteger(task.earliest_available_at_unix_ms) || task.earliest_available_at_unix_ms <= 0))
      || (task.disabled_reason === "no_memory_yet" && task.earliest_available_at_unix_ms != null)
      || task.can_start !== (task.disabled_reason === null)
      || ![task.last_completed_at_unix_ms, task.last_completed_cutoff_unix_ms].every(time => time === null || (Number.isSafeInteger(time) && time > 0)))) {
    throw new Error("xingshi.manual.invalid_status");
  }
  for (const task of value.tasks) {
    if (task.active_run) validateXingshiManualRun(task.active_run);
    if (task.last_attempt) validateXingshiManualRun(task.last_attempt);
  }
  new Intl.DateTimeFormat("zh-CN", { timeZone: value.timezone_name });
  return value;
}

function validateXingshiManualRun(run) {
  const optionalTime = value => value === undefined || value === null || (Number.isSafeInteger(value) && value > 0);
  if (!run || typeof run.run_id !== "string" || typeof run.job_id !== "string"
    || typeof run.completion_confirmed !== "boolean" || typeof run.in_flight !== "boolean"
    || (run.phase_state !== undefined && run.phase_state !== null && typeof run.phase_state !== "string")
    || (run.phase_attempt !== undefined && run.phase_attempt !== null
      && (!Number.isSafeInteger(run.phase_attempt) || run.phase_attempt < 0))
    || (run.phase_max_attempts !== undefined && run.phase_max_attempts !== null
      && (!Number.isSafeInteger(run.phase_max_attempts) || run.phase_max_attempts <= 0
        || run.phase_attempt > run.phase_max_attempts))
    || ![run.phase_started_at_unix_ms, run.updated_at_unix_ms, run.retry_at_unix_ms].every(optionalTime)
    || (run.error_cause_code !== undefined && run.error_cause_code !== null && typeof run.error_cause_code !== "string")
    || (run.can_retry_followup !== undefined && typeof run.can_retry_followup !== "boolean")
    || (run.can_retry_followup === true && (run.task_kind !== "daily_cognition_and_temporary_knowledge"
      || !run.completion_confirmed || run.job_state !== "failed" || run.in_flight
      || !Number.isSafeInteger(run.job_revision) || run.job_revision <= 0))
    || !Number.isSafeInteger(run.created_at_unix_ms)
    || (run.task_kind === "yearly_journal" && !/^\d{4}$/.test(run.effective_period_key || ""))
    || (run.completion_confirmed && (!['completed', 'completed_noop'].includes(run.status)
      || !Number.isSafeInteger(run.completed_at_unix_ms) || run.completed_at_unix_ms <= 0
      || (run.task_kind !== "monthly_backup"
        && (!Number.isSafeInteger(run.source_cutoff_unix_ms) || run.source_cutoff_unix_ms <= 0))))) {
    throw new Error("xingshi.manual.invalid_status");
  }
  return run;
}

async function loadXingshiManualOverview() {
  const view = typeof captureSettingsView === "function" ? captureSettingsView() : null;
  if (xingshiManualViewCleanup) xingshiManualViewCleanup();
  if (!embedded || window.parent === window) return renderXingshiDesktopHostRequired("认知整理");
  await xingshiFormalWaitForReady();
  if (view && !view.isCurrent()) return;
  let active = true, snapshot = null, settings = null, health = null, timer = null, reading = false, settingsBusy = false, overviewEpoch = 0;
  let nextDiscovery = 0, discoveryFailures = 0, observationStale = false, monitoring = false;
  let renderedPageNotice = null;
  const pending = new Set(), followupPending = new Set(), errors = new Map(), monitored = new Set(), retries = new Map();
  const unavailable = new Map(), renderedStates = new Map(), cancelPending = new Set(), cancelRefreshRequired = new Map();
  const scope = JSON.stringify(xingshiFormalDisplayScope);
  if (xingshiManualObservationContext?.scope !== scope) xingshiManualObservationContext = { scope, uncertain: new Map() };
  const uncertain = xingshiManualObservationContext.uncertain;
  const isCurrent = () => active && (!view || view.isCurrent()) && JSON.stringify(xingshiFormalDisplayScope) === scope;
  const viewHidden = () => typeof document !== "undefined" && document.hidden;
  const cleanup = () => {
    active = false;
    clearTimeout(timer);
    window.removeEventListener("pagehide", cleanup);
    window.removeEventListener("xingshi-formal-display-scope", scopeChanged);
    if (typeof document !== "undefined") document.removeEventListener("visibilitychange", visibilityChanged);
    if (xingshiManualViewCleanup === cleanup) xingshiManualViewCleanup = null;
  };
  const scopeChanged = () => {
    if (!isCurrent()) {
      cleanup();
      app.innerHTML = '<div class="pageShell"><p role="status">身份或后台实例已经变化，请重新进入此页核对状态。</p></div>';
    }
  };
  const visibilityChanged = () => {
    clearTimeout(timer);
    if (!viewHidden() && isCurrent()) { nextDiscovery = 0; monitor(); }
  };
  xingshiManualViewCleanup = cleanup;
  view?.onCleanup(cleanup);
  view?.onBeforeLeave?.(() => pending.size || settingsBusy
    ? { kind: "block", message: "星识操作尚未确认，请等待结果后再切换页面。" }
    : null);
  window.addEventListener("pagehide", cleanup, { once: true });
  window.addEventListener("xingshi-formal-display-scope", scopeChanged);
  if (typeof document !== "undefined") document.addEventListener("visibilitychange", visibilityChanged);
  const debug = (event, run) => console.debug("xingshi.manual", {
    event, run_id: run?.run_id || null, job_id: run?.job_id || null,
    state: run?.status || null, job_state: run?.job_state || null, error_code: run?.error_code || null,
  });
  const currentRow = kind => snapshot?.tasks.find(task => task.task_kind === kind);
  const readiness = kind => currentRow(kind)?.can_start === true;
  const reconcileIntent = (kind, run) => {
    const refreshRequired = cancelRefreshRequired.get(kind);
    if (run && refreshRequired?.run_id === run.run_id
      && (run.job_revision > refreshRequired.expected_revision || !run.in_flight)) cancelRefreshRequired.delete(kind);
    const intent = uncertain.get(kind);
    if (!intent || !run) return;
    if (intent.action === "cancel") {
      if (run.run_id === intent.run_id && (["cancel_requested", "cancelled"].includes(run.job_state) || !run.in_flight)) {
        uncertain.delete(kind);
      }
    } else if (intent.action === "followup_retry") {
      if (run.run_id === intent.run_id && run.job_revision > intent.expected_revision) uncertain.delete(kind);
    } else if (run.task_kind === kind && run.period_key === intent.period_key
      && (intent.run_id ? run.run_id === intent.run_id : run.created_at_unix_ms >= intent.observed_at_unix_ms)) uncertain.delete(kind);
  };
  const runMarkup = (run, kind) => {
    const display = xingshiManualRunPresentation(run);
    if (!display.text) return "";
    const timezone = snapshot.timezone_name;
    const metadata = [];
    const addTime = (label, value) => {
      if (Number.isSafeInteger(value) && value > 0) metadata.push([label, xingshiManualTimestamp(value, timezone)]);
    };
    if (display.phase && display.state !== "completed") metadata.push(["阶段", display.phase]);
    if (Number.isSafeInteger(run.phase_attempt) && display.state !== "completed") {
      metadata.push(["阶段尝试", `${run.phase_attempt}${run.phase_max_attempts ? ` / ${run.phase_max_attempts}` : ""} 次`]);
    }
    addTime("任务建立", run.created_at_unix_ms);
    if (display.state === "retrying") addTime("重试安排", run.retry_at_unix_ms);
    else if (display.state !== "completed") addTime("本次阶段开始", run.phase_started_at_unix_ms);
    if (run.completion_confirmed) addTime("结果保存", run.completed_at_unix_ms);
    addTime("后台更新", run.updated_at_unix_ms);
    const detail = [
      ["任务", run.run_id], ["后台作业", run.job_id],
      ["阶段标识", run.phase], ["错误代码", run.error_code], ["原始原因", run.error_cause_code],
    ].filter(([, value]) => value);
    const observation = unavailable.get(kind) || (observationStale
      ? "状态连接暂时中断；保留上次已确认状态，正在重新连接。" : "");
    return `<div class="xingshiManualRun ${display.tone}" data-manual-run-state="${escapeHtml(observation ? "observation_unavailable" : display.state)}"><span class="xingshiManualRunStatus" role="status">${escapeHtml(display.text)}</span>${observation ? `<p class="xingshiManualObservation" role="status">${escapeHtml(observation)}</p>` : ""}<dl class="xingshiManualRunMeta">${metadata.map(([label, value]) => `<div><dt>${escapeHtml(label)}</dt><dd>${escapeHtml(value)}</dd></div>`).join("")}</dl><details class="xingshiManualRunDetails" data-manual-run-details="${escapeHtml(run.run_id)}"><summary>任务详情</summary><dl>${detail.map(([label, value]) => `<div><dt>${escapeHtml(label)}</dt><dd><code>${escapeHtml(value)}</code></dd></div>`).join("")}</dl></details></div>`;
  };
  const bindFollowupRetries = () => app.querySelectorAll("[data-manual-followup-retry]").forEach(button => {
    button.onclick = () => retryFollowup(button.dataset.manualFollowupRetry);
  });
  const rowParts = chain => {
    const row = currentRow(chain.kind);
    const busy = pending.has(chain.kind), intent = uncertain.get(chain.kind), unknown = Boolean(intent);
    const activeRun = row?.active_run?.in_flight ? row.active_run : null;
    const reason = busy ? cancelPending.has(chain.kind) ? "正在发送取消请求"
      : followupPending.has(chain.kind) ? "正在重试后续" : "正在建立任务"
      : unknown ? intent.action === "cancel" ? "取消结果尚未确认"
        : !intent.action && intent.run_id ? "任务已建立，正在核对进度" : "提交结果尚未确认"
      : cancelRefreshRequired.has(chain.kind) ? "取消未提交，等待更新原任务状态"
      : observationStale ? "整理状态暂不可用" : !row ? "正在读取整理状态"
      : xingshiManualReason(row, snapshot?.timezone_name);
    const disabled = activeRun ? busy || unknown || cancelRefreshRequired.has(chain.kind) || activeRun.job_state === "cancel_requested"
      || !Number.isSafeInteger(activeRun.job_revision) || activeRun.job_revision <= 0
      : !row?.can_start || busy || unknown || observationStale || !readiness(chain.kind);
    const period = row ? xingshiManualPeriodLabel(chain.kind, row.period_key) : "";
    const cutoff = row?.last_completed_cutoff_unix_ms;
    const last = Number.isSafeInteger(cutoff) && cutoff > 0
      ? `上次整理时间截至 ${xingshiManualTimestamp(cutoff, snapshot.timezone_name)}` : "尚未成功整理";
    const error = errors.get(chain.kind);
    const run = row?.active_run || row?.last_attempt;
    const retry = run?.can_retry_followup === true
      ? `<button data-manual-followup-retry="${chain.kind}" ${busy || unknown || observationStale ? "disabled" : ""}>${followupPending.has(chain.kind) ? "正在重试后续" : "重试反思后续"}</button>` : "";
    return {
      identity: `<h4>${escapeHtml(chain.title)}</h4>${period ? `<span>${escapeHtml(period)}</span>` : ""}`,
      state: `<p>${escapeHtml(last)}</p><span class="xingshiManualEligibility ${row?.can_start && !disabled ? "available" : ""}">${escapeHtml(reason)}</span>${runMarkup(run, chain.kind)}${retry}${error ? `<p class="xingshiManualError" role="alert">${escapeHtml(error)}</p>` : ""}`,
      disabled, label: cancelPending.has(chain.kind) || activeRun?.job_state === "cancel_requested" ? "正在取消"
        : intent?.action === "cancel" ? "取消待确认" : activeRun ? activeRun.completion_confirmed ? "取消后续" : "取消整理"
        : busy ? followupPending.has(chain.kind) ? "后台处理中" : "正在建立"
        : row?.last_attempt && ["failed", "cancelled"].includes(row.last_attempt.status) ? "重新整理" : "开始整理",
    };
  };
  const rowMarkup = chain => {
    const parts = rowParts(chain);
    renderedStates.set(chain.kind, parts.state);
    return `<li class="xingshiManualRow" data-manual-row="${chain.kind}"><div class="xingshiManualIdentity">${parts.identity}</div><div class="xingshiManualState">${parts.state}</div><button class="xingshiManualStart" data-manual-start="${chain.kind}" ${parts.disabled ? "disabled" : ""}>${parts.label}</button></li>`;
  };
  const backupParts = () => {
    const row = currentRow("monthly_backup"), busy = pending.has("monthly_backup"), unknown = uncertain.has("monthly_backup");
    const accepted = Boolean(uncertain.get("monthly_backup")?.run_id);
    const reason = observationStale ? "整理状态暂不可用" : row?.can_start ? null
      : !row ? "正在读取整理状态" : xingshiManualReason(row, snapshot?.timezone_name);
    return {
      disabled: !row?.can_start || busy || unknown || observationStale || !readiness("monthly_backup"), label: busy ? "正在建立" : "立即备份",
      state: `<p>最近备份时间：${row?.last_completed_at_unix_ms ? xingshiManualTimestamp(row.last_completed_at_unix_ms, snapshot.timezone_name) : "尚无成功备份"}</p>${reason ? `<p role="status">${escapeHtml(reason)}</p>` : ""}${runMarkup(row?.active_run || row?.last_attempt, "monthly_backup")}${unknown ? `<p role="status">${accepted ? "任务已建立，正在核对进度" : "提交结果尚未确认，请刷新状态核对。"}</p>` : ""}${errors.has("monthly_backup") ? `<p class="xingshiManualError" role="alert">${escapeHtml(errors.get("monthly_backup"))}</p>` : ""}`,
    };
  };
  const patchRow = kind => {
    if (!isCurrent()) return;
    const button = app.querySelector(`[data-manual-start="${kind}"]`);
    if (!button) return;
    const parts = kind === "monthly_backup" ? backupParts() : rowParts(XINGSHI_MANUAL_CHAINS.find(chain => chain.kind === kind));
    const row = app.querySelector(`[data-manual-row="${kind}"]`);
    const state = row ? row.querySelector(".xingshiManualState") : byId("xingshiManualBackupState");
    const openDetails = state.querySelector?.(".xingshiManualRunDetails[open]")?.dataset.manualRunDetails;
    const focusedDetails = typeof document !== "undefined"
      ? document.activeElement?.closest?.("[data-manual-run-details]")?.dataset.manualRunDetails : null;
    if (row) {
      const identity = row.querySelector(".xingshiManualIdentity");
      if (identity.innerHTML !== parts.identity) identity.innerHTML = parts.identity;
    }
    if (renderedStates.get(kind) !== parts.state) {
      state.innerHTML = parts.state;
      renderedStates.set(kind, parts.state);
      const details = state.querySelector?.(".xingshiManualRunDetails");
      if (details && details.dataset.manualRunDetails === openDetails) details.open = true;
      if (details && details.dataset.manualRunDetails === focusedDetails) details.querySelector("summary")?.focus();
    }
    button.disabled = parts.disabled;
    button.textContent = parts.label;
    bindFollowupRetries();
  };
  const render = (notice = renderedPageNotice) => {
    if (!isCurrent()) return;
    renderedPageNotice = notice;
    const noticeAttrs = notice?.waiting ? 'class="xingshiManualWaiting" role="status"' : 'class="xingshiManualError" role="alert"';
    const backup = backupParts(), detailsOpen = app.querySelector(".xingshiManualDetails")?.open;
    renderedStates.set("monthly_backup", backup.state);
    const openRunDetails = new Set([...app.querySelectorAll("[data-manual-run-details]")]
      .filter(detail => detail.open).map(detail => detail.dataset.manualRunDetails));
    const focused = typeof document !== "undefined" ? document.activeElement : null;
    const focusedKind = focused?.dataset?.manualStart, focusedId = focused?.id;
    const scrollY = window.scrollY;
    app.innerHTML = `<div class="pageShell xingshiManualPage"><header class="settings-page-actions">${refreshToolbarMarkup()}</header>
      <section class="settings-group xingshiManualGuide"><header class="settings-group-head"><h3>从经历到认知</h3><a href="${v3Href("xingshi-canvas")}">认知流程图</a></header><div class="settings-group-body"><dl>${XINGSHI_MANUAL_CHAINS.map(chain => `<div><dt>${escapeHtml(chain.title)}</dt><dd>${escapeHtml(chain.about)}</dd></div>`).join("")}</dl><p class="xingshiManualInterval">前三项与上次成功整理须相隔超过22小时，为新经历留出积累时间。周记、月记分别整理上周、上月；年记回顾上一年，对应本年度的总结与展望，不重复整理已完成的期间。</p></div></section>
      <section class="settings-group"><header class="settings-group-head"><h3>整理任务</h3>${snapshot ? `<span class="xingshiManualZone">${escapeHtml(snapshot.timezone_name)}</span>` : ""}</header><div class="settings-group-body">${notice ? `<p ${noticeAttrs}>${escapeHtml(notice.message)}</p>` : ""}<ul class="xingshiManualList">${XINGSHI_MANUAL_CHAINS.map(rowMarkup).join("")}</ul></div></section>
      <section class="settings-group"><header class="settings-group-head"><h3>自动整理记忆与认知</h3><label class="toggleOption"><input id="xingshiManualAutomation" type="checkbox" ${settings?.enabled ? "checked" : ""} ${settings && !settingsBusy ? "" : "disabled"}>启用自动整理</label></header><div class="settings-group-body"><p class="xingshiManualQuiet">关闭后不再启动新的定期整理。后台已接手的任务会继续，已获准的手动整理不受影响。</p><details class="xingshiManualDetails" ${detailsOpen ? "open" : ""}><summary>定期安排与运行状态</summary><dl><div><dt>每日整理</dt><dd>00:05，整理原定触发日00:00之前尚未整理的经历</dd></div><div><dt>周记 / 月记 / 年记</dt><dd>周一00:10 / 每月1日00:20 / 每年1月1日00:30</dd></div><div><dt>自动备份</dt><dd>每月2日02:00，不调用模型</dd></div><div><dt>后台</dt><dd>${health?.worker_alive === true ? "运行中" : "还不能确认是否在运行"}</dd></div></dl></details><p id="xingshiManualSettingsState" class="status" role="status">${settingsBusy ? "正在保存" : ""}</p></div></section>
      <section class="settings-group xingshiManualBackup"><header class="settings-group-head"><h3>备份星识数据</h3><button data-manual-start="monthly_backup" ${backup.disabled ? "disabled" : ""}>${backup.label}</button></header><div class="settings-group-body" id="xingshiManualBackupState">${backup.state}</div></section></div>`;
    app.querySelectorAll("[data-manual-start]").forEach(button => {
      button.onclick = () => currentRow(button.dataset.manualStart)?.active_run?.in_flight
        && button.dataset.manualStart !== "monthly_backup" ? cancelTask(button.dataset.manualStart) : start(button.dataset.manualStart);
    });
    app.querySelectorAll("[data-manual-run-details]").forEach(detail => {
      if (openRunDetails.has(detail.dataset.manualRunDetails)) detail.open = true;
    });
    bindFollowupRetries();
    byId("xingshiManualAutomation").onchange = updateSettings;
    createRefreshController({ refresh: read }).bind(app);
    mountV3PageFrame();
    if (focusedKind) app.querySelector(`[data-manual-start="${focusedKind}"]`)?.focus();
    else if (focusedId && app.querySelector(`#${focusedId}`)) byId(focusedId).focus();
    if (Number.isFinite(scrollY)) window.scrollTo({ top: scrollY });
  };
  const adoptSnapshot = fresh => {
    for (const row of fresh.tasks) {
      const previous = currentRow(row.task_kind), activeRun = previous?.active_run;
      const observed = row.active_run || row.last_attempt;
      if (xingshiManualRunIsOlder(observed, previous?.active_run || previous?.last_attempt)) {
        Object.assign(row, previous);
        continue;
      }
      const hasNewerAttempt = observed && observed.created_at_unix_ms > activeRun?.created_at_unix_ms;
      const hasTerminal = observed && observed.run_id === activeRun?.run_id && !observed.in_flight;
      if (activeRun?.in_flight && !row.active_run && !hasTerminal && !hasNewerAttempt) {
        // An omitted observation is not evidence that an active task ended.
        row.active_run = activeRun;
        row.last_attempt = previous.last_attempt;
        row.can_start = false;
        row.disabled_reason = "in_flight";
        row.last_completed_at_unix_ms = previous.last_completed_at_unix_ms;
        row.last_completed_cutoff_unix_ms = previous.last_completed_cutoff_unix_ms;
        row.completed_this_period = previous.completed_this_period;
        unavailable.set(row.task_kind, "暂未取得该任务的新状态；保留上次已确认状态，正在重新连接。");
      } else unavailable.delete(row.task_kind);
    }
    snapshot = fresh;
  };
  const monitor = () => {
    clearTimeout(timer);
    if (!isCurrent() || reading || monitoring || pending.size || settingsBusy || viewHidden()) return;
    timer = setTimeout(async () => {
      if (!isCurrent() || reading || monitoring || pending.size || settingsBusy || viewHidden()) return;
      monitoring = true;
      try {
      if (Date.now() >= nextDiscovery) {
        const epoch = overviewEpoch;
        try {
          const fresh = validateXingshiManualSnapshot(await xingshiFormalHostRequest("manual_status", {}));
          if (!isCurrent() || viewHidden()) return;
          if (epoch === overviewEpoch) {
            const firstSnapshot = !snapshot;
            adoptSnapshot(fresh);
            observationStale = false;
            attachSnapshot();
            if (firstSnapshot || renderedPageNotice) render(null);
            else for (const row of snapshot.tasks) patchRow(row.task_kind);
          }
          discoveryFailures = 0;
        } catch (error) {
          if (!isCurrent() || epoch !== overviewEpoch) return;
          discoveryFailures = Math.min(discoveryFailures + 1, 4);
          observationStale = true;
          for (const row of snapshot?.tasks || []) {
            patchRow(row.task_kind);
          }
        }
        nextDiscovery = Date.now() + Math.min(60000, 15000 * (2 ** discoveryFailures));
      }
      for (const runId of [...monitored]) {
        if (!isCurrent() || reading || pending.size || settingsBusy || viewHidden()) return;
        const requestEpoch = overviewEpoch;
        if ((retries.get(runId)?.nextAt || 0) > Date.now()) continue;
        try {
          const result = await xingshiFormalHostRequest("manual_status", { run_id: runId });
          if (!isCurrent()) return;
          if (requestEpoch !== overviewEpoch) continue;
          if (result?.kind !== "run" || result.schema_version !== 1 || result.run?.run_id !== runId
            || !Number.isSafeInteger(result.observed_at_unix_ms) || result.observed_at_unix_ms <= 0) throw new Error("xingshi.manual.invalid_status");
          validateXingshiManualRun(result.run);
          retries.delete(runId);
          const row = currentRow(result.run.task_kind);
          if (!row) throw new Error("xingshi.manual.invalid_status");
          if (xingshiManualRunIsOlder(result.run, row.active_run || row.last_attempt)) continue;
          reconcileIntent(row.task_kind, result.run);
          if ((row.active_run && row.active_run.run_id !== runId)
            || (row.last_attempt && row.last_attempt.created_at_unix_ms > result.run.created_at_unix_ms)) {
            monitored.delete(runId);
            continue;
          }
          overviewEpoch += 1;
          xingshiManualSettleRow(row, result.run, result.observed_at_unix_ms);
          unavailable.delete(row.task_kind);
          if (!result.run.in_flight) {
            monitored.delete(runId);
            debug(result.run.completion_confirmed ? "completion_confirmed" : "terminal_without_completion", result.run);
          }
          if (!uncertain.has(row.task_kind)) errors.delete(row.task_kind);
          patchRow(row.task_kind);
        } catch (error) {
          if (!isCurrent()) return;
          if (requestEpoch !== overviewEpoch) continue;
          const attempt = Math.min((retries.get(runId)?.attempt || 0) + 1, 5);
          retries.set(runId, { attempt, nextAt: Date.now() + Math.min(30000, 2000 * (2 ** attempt)) });
          const row = snapshot?.tasks.find(task => task.active_run?.run_id === runId);
          if (row) unavailable.set(row.task_kind, error.code === "xingshi.formal.storage_busy"
            ? "星识数据库正忙；保留上次已确认状态，正在重新连接。"
            : "状态连接暂时中断；保留上次已确认状态，正在重新连接。");
          console.debug("xingshi.manual", { event: "observation_failed", run_id: runId, error_code: String(error.message || "status_unavailable") });
          if (row) patchRow(row.task_kind);
        }
      }
      } finally { monitoring = false; monitor(); }
    }, monitored.size ? 2000 : Math.max(250, nextDiscovery - Date.now()));
  };
  const attachSnapshot = () => {
    for (const row of snapshot.tasks) {
      if (row.active_run) {
        monitored.add(row.active_run.run_id);
      }
      const intent = uncertain.get(row.task_kind);
      reconcileIntent(row.task_kind, row.active_run || row.last_attempt);
      if (uncertain.has(row.task_kind) && intent?.run_id) monitored.add(intent.run_id);
      if (!uncertain.has(row.task_kind)) errors.delete(row.task_kind);
    }
  };
  const read = async () => {
    if (!isCurrent() || reading || pending.size || settingsBusy) return;
    reading = true;
    const requestEpoch = ++overviewEpoch;
    clearTimeout(timer);
    try {
      const results = await Promise.allSettled([
        xingshiFormalHostRequest("manual_status", {}), xingshiFormalHostRequest("settings_get", {}),
        xingshiFormalHostRequest("health", {}),
      ]);
      if (!isCurrent() || requestEpoch !== overviewEpoch) return;
      settings = results[1].status === "fulfilled" ? results[1].value : null;
      health = results[2].status === "fulfilled" ? results[2].value : null;
      if (results[0].status !== "fulfilled") throw results[0].reason;
      adoptSnapshot(validateXingshiManualSnapshot(results[0].value));
      observationStale = false;
      monitored.clear();
      attachSnapshot();
      nextDiscovery = Date.now() + 15000;
      render(null);
    } catch (error) {
      if (!isCurrent() || requestEpoch !== overviewEpoch) return;
      observationStale = true;
      console.debug("xingshi.manual", { event: "snapshot_failed", error_code: String(error.message || "status_unavailable") });
      render(error.code === "xingshi.formal.diagnostics_not_bound"
        ? { waiting: true, message: "整理状态暂未就绪，页面会自动重试；暂不建立新任务，已有状态仍保留。" }
        : error.code === "xingshi.formal.storage_busy"
        ? { waiting: true, message: "星识数据库正忙，暂不能核对整理状态。页面会自动重试，后台任务仍在继续。" }
        : { waiting: false, message: "未能核对整理状态，暂不建立任务。请刷新状态后重试。" });
    } finally { reading = false; if (isCurrent()) monitor(); }
  };
  const start = async kind => {
    if (!isCurrent() || observationStale || !currentRow(kind)?.can_start || pending.has(kind) || uncertain.has(kind) || !readiness(kind)) return;
    pending.add(kind);
    overviewEpoch += 1;
    let submissionIntent = null;
    errors.delete(kind);
    patchRow(kind);
    try {
      const current = currentRow(kind);
      submissionIntent = { period_key: current.period_key, observed_at_unix_ms: Date.now() };
      uncertain.set(kind, submissionIntent);
      const result = await xingshiFormalHostRequest("run_once", { task_kind: kind, period_key: current.period_key });
      if (!isCurrent()) return;
      if (typeof result?.run_id !== "string" || typeof result.job_id !== "string") throw new Error("xingshi.manual.invalid_submission_result");
      submissionIntent.run_id = result.run_id;
      monitored.add(result.run_id);
      const status = await xingshiFormalHostRequest("manual_status", { run_id: result.run_id });
      if (!isCurrent()) return;
      if (status?.kind !== "run" || status.schema_version !== 1 || status.run?.run_id !== result.run_id
        || !Number.isSafeInteger(status.observed_at_unix_ms) || status.observed_at_unix_ms <= 0) throw new Error("xingshi.manual.invalid_status");
      validateXingshiManualRun(status.run);
      overviewEpoch += 1;
      const latestRow = currentRow(kind);
      if (!latestRow) throw new Error("xingshi.manual.status_unavailable");
      xingshiManualSettleRow(latestRow, status.run, status.observed_at_unix_ms);
      uncertain.delete(kind);
      if (!status.run.in_flight) monitored.delete(result.run_id);
      debug(result.duplicate ? "reattached_after_submit" : "submitted", status.run);
    } catch (error) {
      if (!isCurrent()) return;
      const rejected = submissionIntent?.run_id ? null : xingshiManualAdmissionMessage(error);
      if (rejected) uncertain.delete(kind);
      if (submissionIntent && !rejected) uncertain.set(kind, submissionIntent);
      errors.set(kind, rejected || (submissionIntent?.run_id ? "任务已建立，进度暂不可读；正在核对原任务，不会重复建立。"
        : submissionIntent ? "提交结果尚未确认，请刷新状态核对；不会自动重复建立任务。" : "未能核对最新状态，本次没有建立任务。请刷新后重试。"));
      console.debug("xingshi.manual", { event: submissionIntent?.run_id ? "accepted_observation_unavailable" : "submission_unconfirmed", task_kind: kind, run_id: submissionIntent?.run_id || null, error_code: String(error.message || "submission_unavailable") });
    } finally {
      pending.delete(kind);
      if (isCurrent()) { patchRow(kind); monitor(); }
    }
  };
  const retryFollowup = async kind => {
    const run = currentRow(kind)?.last_attempt;
    if (!isCurrent() || observationStale || pending.has(kind) || uncertain.has(kind)
      || run?.can_retry_followup !== true) return;
    const intent = { action: "followup_retry", run_id: run.run_id, expected_revision: run.job_revision };
    pending.add(kind);
    followupPending.add(kind);
    uncertain.set(kind, intent);
    overviewEpoch += 1;
    errors.delete(kind);
    monitored.add(run.run_id);
    patchRow(kind);
    try {
      const job = await xingshiFormalHostRequest("followup_retry", { job_id: run.job_id, expected_revision: run.job_revision });
      if (!isCurrent()) return;
      if (job?.job_id !== run.job_id) throw new Error("xingshi.manual.invalid_submission_result");
      const status = await xingshiFormalHostRequest("manual_status", { run_id: run.run_id });
      if (!isCurrent()) return;
      if (status?.kind !== "run" || status.schema_version !== 1 || status.run?.run_id !== run.run_id
        || !Number.isSafeInteger(status.observed_at_unix_ms) || status.observed_at_unix_ms <= 0) throw new Error("xingshi.manual.invalid_status");
      validateXingshiManualRun(status.run);
      const row = currentRow(kind);
      if (!row || status.run.job_revision <= run.job_revision) {
        throw new Error("xingshi.manual.snapshot_changed");
      }
      if (row.last_attempt?.run_id !== run.run_id) {
        uncertain.delete(kind);
        monitored.delete(run.run_id);
        nextDiscovery = 0;
        return;
      }
      overviewEpoch += 1;
      xingshiManualSettleRow(row, status.run, status.observed_at_unix_ms);
      uncertain.delete(kind);
      if (!status.run.in_flight) monitored.delete(run.run_id);
      debug("followup_retried", status.run);
    } catch (error) {
      if (!isCurrent()) return;
      const rejected = xingshiManualAdmissionMessage(error);
      if (rejected) { uncertain.delete(kind); monitored.delete(run.run_id); }
      errors.set(kind, rejected || "后续重试结果尚未确认，请刷新核对；认知结果已保存，不会自动重新整理。");
    } finally {
      pending.delete(kind);
      followupPending.delete(kind);
      if (isCurrent()) { patchRow(kind); monitor(); }
    }
  };
  const cancelTask = async kind => {
    const run = currentRow(kind)?.active_run;
    if (!isCurrent() || !XINGSHI_MANUAL_CHAINS.some(chain => chain.kind === kind) || !run?.in_flight
      || !Number.isSafeInteger(run.job_revision) || run.job_revision <= 0 || run.job_state === "cancel_requested"
      || pending.has(kind) || uncertain.has(kind) || cancelRefreshRequired.has(kind)) return;
    const intent = { action: "cancel", run_id: run.run_id, expected_revision: run.job_revision };
    pending.add(kind);
    cancelPending.add(kind);
    uncertain.set(kind, intent);
    monitored.add(run.run_id);
    overviewEpoch += 1;
    errors.delete(kind);
    patchRow(kind);
    try {
      const job = await xingshiFormalHostRequest("cancel", { job_id: run.job_id, expected_revision: run.job_revision });
      if (!isCurrent()) return;
      if (job?.job_id !== run.job_id) throw new Error("xingshi.manual.invalid_submission_result");
      const status = await xingshiFormalHostRequest("manual_status", { run_id: run.run_id });
      if (!isCurrent()) return;
      if (status?.kind !== "run" || status.schema_version !== 1 || status.run?.run_id !== run.run_id
        || status.run.job_id !== run.job_id || status.run.task_kind !== kind
        || !Number.isSafeInteger(status.observed_at_unix_ms) || status.observed_at_unix_ms <= 0) throw new Error("xingshi.manual.invalid_status");
      validateXingshiManualRun(status.run);
      const row = currentRow(kind);
      reconcileIntent(kind, status.run);
      if (!row || (row.active_run && row.active_run.run_id !== run.run_id)
        || (row.last_attempt && row.last_attempt.created_at_unix_ms > status.run.created_at_unix_ms)) {
        nextDiscovery = 0;
        return;
      }
      overviewEpoch += 1;
      xingshiManualSettleRow(row, status.run, status.observed_at_unix_ms);
      unavailable.delete(kind);
      if (!status.run.in_flight) monitored.delete(run.run_id);
      if (uncertain.has(kind)) throw new Error("xingshi.manual.cancel_unconfirmed");
      debug("cancel_observed", status.run);
    } catch (error) {
      if (!isCurrent()) return;
      const code = String(error?.code || error?.message || error);
      if (["xingshi.formal.cancel_revision_conflict", "xingshi.formal.cancel_not_active"].includes(code)) {
        uncertain.delete(kind);
        cancelRefreshRequired.set(kind, intent);
        errors.set(kind, "原任务状态已经变化，本次未提交取消请求。请刷新核对后再决定是否取消。");
      } else errors.set(kind, "取消结果尚未确认，正在继续观察原任务；不会自动重发取消或建立新任务。");
      console.debug("xingshi.manual", { event: "cancel_unconfirmed", run_id: run.run_id,
        error_code: String(error.message || "cancel_unavailable") });
    } finally {
      pending.delete(kind);
      cancelPending.delete(kind);
      if (isCurrent()) { patchRow(kind); monitor(); }
    }
  };
  const updateSettings = async event => {
    const input = event.target, previous = settings, desired = input.checked;
    if (!previous || !isCurrent() || settingsBusy) return;
    settingsBusy = true;
    overviewEpoch += 1;
    clearTimeout(timer);
    input.disabled = true;
    const state = byId("xingshiManualSettingsState");
    state.textContent = "正在保存";
    try {
      await xingshiFormalHostRequest("settings_update", { enabled: desired, timezone_name: previous.timezone_name, expected_revision: previous.revision });
      const confirmed = await xingshiFormalHostRequest("settings_get", {});
      if (!isCurrent()) return;
      if (confirmed.enabled !== desired || confirmed.revision <= previous.revision) throw new Error("settings_not_confirmed");
      settings = confirmed;
      byId("xingshiManualSettingsState").textContent = desired ? "自动整理已开启" : "自动整理已关闭";
    } catch (error) {
      if (!isCurrent()) return;
      byId("xingshiManualAutomation").checked = previous.enabled;
      byId("xingshiManualSettingsState").textContent = "未能确认设置，请刷新状态核对。";
      console.debug("xingshi.manual", { event: "settings_unconfirmed", error_code: String(error.message || "settings_unavailable") });
    } finally {
      settingsBusy = false;
      if (isCurrent()) { byId("xingshiManualAutomation").disabled = false; monitor(); }
    }
  };
  if (!app.firstElementChild) render();
  await read();
}
