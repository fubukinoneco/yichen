import { Eye, FileText, Pause, Play, Square, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type {
  StandardTaskAction,
  StandardTaskListResult,
  StandardTaskProjection,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";
import { DesktopRuntimeError } from "../../platform/ipc-client.js";
import {
  standardTaskControlAvailable,
  standardTaskReference,
  standardTaskViewKey,
} from "../../platform/standard-task-runtime.js";
import type { SystemJobStatusCoordinator } from "./system-job-status-store.js";
import { standardTaskStateText } from "./standard-task-labels.js";
import "./standard-task-panel.css";

export function standardTaskSourceErrorLabel(code: string | null): string {
  switch (code) {
    case "standard_task.owner_busy":
      return "任务来源忙，请稍后刷新";
    case "standard_task.owner_not_ready":
      return "任务来源尚未就绪";
    case "standard_task.owner_denied":
      return "工作区来源已变化或无访问权限";
    case "standard_task.not_found":
      return "原任务不在当前来源";
    case "standard_task.receipt_unavailable":
      return "原任务报告尚不可用";
    default:
      return "来源不可用";
  }
}

export function standardTaskStateLabel(task: StandardTaskProjection): string {
  if (task.state === "interrupted" && task.terminal === false &&
      task.available_actions.length === 0 && task.owner_detail?.kind === "framework") {
    const { job } = task.owner_detail;
    if (job.state === "interrupted" && job.job_type.startsWith("xingshi.formal.") &&
        job.steps.some(step => step.step_id === job.current_step_id &&
          step.state === "interrupted" && step.operation.startsWith("xingshi.formal.") &&
          step.replay_policy === "non_replayable")) {
      return "模型回执待核对";
    }
  }
  const state =
    task.state === "terminal" && task.receipt !== null
      ? task.receipt.state
      : task.state;
  return standardTaskStateText(state);
}

export function standardTaskInitiatorLabel(task: StandardTaskProjection): string | null {
  const provenance = task.presentation_provenance;
  return provenance?.kind === "server_member_component" ? "服务器成员 " + provenance.member_id : null;
}

export function standardTaskIsActive(task: StandardTaskProjection): boolean {
  return (
    task.terminal !== true &&
    task.state !== "published" &&
    task.state !== "stale"
  );
}

export function summarizeStandardTasks(
  tasks: ReadonlyArray<StandardTaskProjection>,
) {
  return {
    running: tasks.filter((task) =>
      [
        "running",
        "active",
        "publishing",
        "finalizing",
        "preflight",
        "reading",
        "cleaning",
        "structuring",
        "analyzing",
        "validating",
        "committing",
      ].includes(task.state),
    ).length,
    queued: tasks.filter((task) =>
      [
        "created",
        "queued",
        "waiting",
        "waiting_for_beichen",
        "waiting_for_channel",
        "prepared",
        "paused",
      ].includes(task.state),
    ).length,
    failed: tasks.filter(
      (task) =>
        [
          "failed",
          "interrupted",
          "unknown",
          "unavailable",
          "stale",
          "source_changed",
          "unsupported",
        ].includes(task.state) ||
        task.receipt?.state === "failed" ||
        task.receipt?.state === "blocked",
    ).length,
  };
}

export function OriginalTaskProgress({
  task,
}: Readonly<{ task: StandardTaskProjection }>) {
  const progress = task.progress;
  if (
    progress === null ||
    progress.total_units == null ||
    progress.total_units <= 0
  ) {
    return task.terminal === true || task.state === "interrupted" ? (
      <span className="system-job-status__progress-label">
        {task.state === "interrupted" ? standardTaskStateText(task.state) : standardTaskStateLabel(task)}
      </span>
    ) : (
      <progress aria-label={`${task.title}，总量未知`} />
    );
  }
  return (
    <progress
      aria-label={`${task.title} 进度`}
      max={progress.total_units}
      value={progress.completed_units}
    />
  );
}

export function CompactStandardTasks({
  tasks,
}: Readonly<{ tasks: ReadonlyArray<StandardTaskProjection> }>) {
  return (
    <>
      {tasks.map((task) => (
        <article
          className="system-job-status__compact-job"
          key={standardTaskViewKey(standardTaskReference(task))}
        >
          <span>
            <strong>{task.title}</strong>
            <small>{standardTaskStateLabel(task)}</small>
            {standardTaskInitiatorLabel(task) === null ? null : <small>{standardTaskInitiatorLabel(task)}</small>}
          </span>
          <OriginalTaskProgress task={task} />
        </article>
      ))}
    </>
  );
}

type DisplayReport = Readonly<{
  report_ref: string;
  execution_ref: string;
  result_summary: string;
  terminal_disposition: string;
}>;

export function displayReport(
  value: unknown,
  task: StandardTaskProjection,
): DisplayReport {
  if (typeof value !== "object" || value === null)
    throw new Error("invalid original report");
  const report = value as Record<string, unknown>;
  if (
    report.schema_version !== "terminal-report.v1" ||
    report.report_ref !== task.receipt?.receipt_ref ||
    report.execution_ref !== task.task_ref ||
    typeof report.result_summary !== "string" ||
    report.result_summary.length === 0 ||
    report.result_summary.length > 32_768 ||
    report.terminal_disposition !== task.receipt?.state ||
    !["completed", "failed", "blocked", "cancelled"].includes(
      String(report.terminal_disposition),
    )
  ) {
    throw new Error("invalid original report reference");
  }
  return {
    report_ref: report.report_ref as string,
    execution_ref: report.execution_ref as string,
    result_summary: report.result_summary,
    terminal_disposition: report.terminal_disposition as string,
  };
}

export function StandardTaskPanel({
  page,
  providerFilter,
  sourceAvailable,
  activeOnly,
  coordinator,
}: Readonly<{
  page: StandardTaskListResult | null;
  providerFilter: string | null;
  sourceAvailable: boolean;
  activeOnly: boolean;
  coordinator: SystemJobStatusCoordinator;
}>) {
  const [busy, setBusy] = useState<ReadonlySet<string>>(() => new Set());
  const [detail, setDetail] = useState<StandardTaskProjection | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [report, setReport] = useState<DisplayReport | null>(null);
  const displayEpoch = useRef(0);
  const sourceEpoch = useRef(0);
  useEffect(() => {
    sourceEpoch.current += 1;
    displayEpoch.current += 1;
    setBusy(new Set());
    setDetail(null);
    setReport(null);
    setError(null);
    setDetailLoading(false);
    return () => {
      displayEpoch.current += 1;
      sourceEpoch.current += 1;
    };
  }, [coordinator, providerFilter]);

  async function showDetail(task: StandardTaskProjection) {
    const epoch = ++displayEpoch.current;
    setDetailLoading(true);
    setReport(null);
    setError(null);
    setDetail(null);
    try {
      const current = await coordinator.getTask(standardTaskReference(task));
      if (epoch !== displayEpoch.current) return;
      if (
        standardTaskViewKey(standardTaskReference(current)) !==
        standardTaskViewKey(standardTaskReference(task))
      ) {
        throw new Error("changed original reference");
      }
      setDetail(current);
    } catch (failure) {
      if (epoch === displayEpoch.current)
        setError(
          failure instanceof DesktopRuntimeError
            ? failure.code === "standard_task.owner_not_ready"
              ? "当前详情证据未核"
              : standardTaskSourceErrorLabel(failure.code)
            : "任务详情读取失败，请刷新后重试",
        );
    } finally {
      if (epoch === displayEpoch.current) setDetailLoading(false);
    }
  }

  async function control(
    task: StandardTaskProjection,
    action: StandardTaskAction,
  ) {
    const epoch = sourceEpoch.current;
    const key = standardTaskViewKey(standardTaskReference(task));
    setBusy((current) => new Set(current).add(key));
    setError(null);
    try {
      const current = await coordinator.controlTask(task, action);
      if (epoch !== sourceEpoch.current) return;
      setDetail((selected) =>
        selected !== null &&
        standardTaskViewKey(standardTaskReference(selected)) === key
          ? current
          : selected,
      );
    } catch {
      if (epoch === sourceEpoch.current)
        setError("控制结果未确认，请刷新原任务状态");
    } finally {
      if (epoch === sourceEpoch.current)
        setBusy((current) => {
          const next = new Set(current);
          next.delete(key);
          return next;
        });
    }
  }

  async function readReport(task: StandardTaskProjection) {
    const epoch = displayEpoch.current;
    setDetailLoading(true);
    setError(null);
    try {
      const value = await coordinator.getTaskReport(
        standardTaskReference(task),
      );
      if (epoch === displayEpoch.current) setReport(displayReport(value, task));
    } catch (failure) {
      if (epoch === displayEpoch.current)
        setError(
          failure instanceof DesktopRuntimeError
            ? standardTaskSourceErrorLabel(failure.code)
            : "原任务报告读取失败，请重试",
        );
    } finally {
      if (epoch === displayEpoch.current) setDetailLoading(false);
    }
  }

  const tasks =
    page?.tasks.filter((task) => !activeOnly || standardTaskIsActive(task)) ??
    [];
  return (
    <div className="system-job-status__standard-tasks" role="tabpanel">
      <div className="system-job-status__task-filter">
        <label>
          <span>来源</span>
          <select
            aria-label="任务来源"
            value={providerFilter ?? ""}
            disabled={!sourceAvailable}
            onChange={(event) =>
              coordinator.setTaskProviderFilter(
                event.currentTarget.value || null,
              )
            }
          >
            <option value="">全部来源</option>
            {providerFilter !== null &&
            !page?.providers.some(
              (provider) => provider.provider_id === providerFilter,
            ) ? (
              <option value={providerFilter}>{providerFilter}</option>
            ) : null}
            {page?.providers.map((provider) => (
              <option key={provider.provider_id} value={provider.provider_id}>
                {provider.display_name}
              </option>
            ))}
          </select>
        </label>
        <small>
          {page === null
            ? "尚未取得任务状态"
            : `${tasks.length} 项${page.providers.some((provider) => provider.has_more) ? "，还有记录" : ""}`}
        </small>
      </div>
      {page?.providers
        .filter((provider) => !provider.available)
        .map((provider) => (
          <p
            className="system-job-status__error"
            role="status"
            key={provider.provider_id}
          >
            {provider.display_name}：
            {standardTaskSourceErrorLabel(provider.error_code)}
          </p>
        ))}
      {error !== null ? (
        <p className="system-job-status__error" role="alert">
          {error}
        </p>
      ) : null}
      {tasks.length === 0 ? (
        <p className="system-job-status__empty">
          {!sourceAvailable
            ? "本机工作区任务不可用"
            : page === null
              ? "尚未取得任务状态"
              : activeOnly
                ? "当前页没有进行中的任务"
                : "当前页没有任务记录"}
        </p>
      ) : (
        <div className="system-job-status__jobs">
          {tasks.map((task) => {
            const key = standardTaskViewKey(standardTaskReference(task));
            const provider = page?.providers.find(
              (source) => source.provider_id === task.provider_id,
            );
            return (
              <article key={key} data-state={task.state}>
                <div>
                  <strong>{task.title}</strong>
                  <small>
                    {provider?.display_name ?? task.provider_id} /{" "}
                    {provider?.task_types.find(
                      (type) => type.type_id === task.type_id,
                    )?.display_name ?? task.type_id}
                  </small>
                  {task.phase === null ? null : (
                    <small>{standardTaskStateText(task.phase)}</small>
                  )}
                  {standardTaskInitiatorLabel(task) === null ? null : <small>{standardTaskInitiatorLabel(task)}</small>}
                  {task.provider_id === "yichen.resource_manager" &&
                  task.owner_detail === null ? (
                    <small>运行记录 / 发布证据未核</small>
                  ) : null}
                </div>
                <span className="system-job-status__state">
                  {standardTaskStateLabel(task)}
                </span>
                <OriginalTaskProgress task={task} />
                <div className="system-job-status__job-actions">
                  <button
                    type="button"
                    title="任务详情"
                    aria-label={`查看 ${task.title} 详情`}
                    onClick={() => void showDetail(task)}
                    {...effectAttributes("press_feedback")}
                  >
                    <Eye size={15} aria-hidden="true" />
                  </button>
                  <OriginalTaskActions
                    task={task}
                    busy={busy.has(key)}
                    onControl={control}
                  />
                </div>
              </article>
            );
          })}
        </div>
      )}
      {detailLoading || detail !== null ? (
        <section
          className="system-job-status__task-detail"
          aria-label="原任务详情"
          aria-busy={detailLoading}
        >
          <header>
            <h2>{detail?.title ?? "任务详情"}</h2>
            <button
              type="button"
              title="关闭详情"
              aria-label="关闭任务详情"
              onClick={() => {
                displayEpoch.current += 1;
                setDetail(null);
                setReport(null);
                setDetailLoading(false);
              }}
              {...effectAttributes("press_feedback")}
            >
              <X size={16} aria-hidden="true" />
            </button>
          </header>
          {detail === null ? (
            <p>读取中</p>
          ) : (
            <>
              <dl>
                <div>
                  <dt>任务引用</dt>
                  <dd>{detail.task_ref}</dd>
                </div>
                <div>
                  <dt>状态</dt>
                  <dd>{standardTaskStateLabel(detail)}</dd>
                </div>
                <div>
                  <dt>原版本</dt>
                  <dd>{detail.revision}</dd>
                </div>
                {standardTaskInitiatorLabel(detail) === null ? null : (
                  <div><dt>发起来源</dt><dd>{standardTaskInitiatorLabel(detail)}</dd></div>
                )}
                {detail.created_at_unix_ms === null ? null : (
                  <div>
                    <dt>创建时间</dt>
                    <dd>
                      {new Date(detail.created_at_unix_ms).toLocaleString()}
                    </dd>
                  </div>
                )}
                {detail.updated_at_unix_ms === null ? null : (
                  <div>
                    <dt>更新时间</dt>
                    <dd>
                      {new Date(detail.updated_at_unix_ms).toLocaleString()}
                    </dd>
                  </div>
                )}
              </dl>
              <OriginalOwnerDetail task={detail} />
              <div className="system-job-status__job-actions">
                <OriginalTaskActions
                  task={detail}
                  busy={busy.has(
                    standardTaskViewKey(standardTaskReference(detail)),
                  )}
                  onControl={control}
                />
                {detail.receipt === null ? null : (
                  <button
                    type="button"
                    title="读取原任务报告"
                    aria-label="读取原任务报告"
                    disabled={detailLoading}
                    onClick={() => void readReport(detail)}
                    {...effectAttributes("press_feedback")}
                  >
                    <FileText size={16} aria-hidden="true" />
                  </button>
                )}
              </div>
              {report === null ? null : (
                <section aria-label="原任务报告">
                  <h3>
                    {standardTaskStateText(report.terminal_disposition)}
                  </h3>
                  <p className="system-job-status__report-summary">
                    {report.result_summary}
                  </p>
                  <small>{report.report_ref}</small>
                </section>
              )}
            </>
          )}
        </section>
      ) : null}
    </div>
  );
}

function OriginalTaskActions({
  task,
  busy,
  onControl,
}: Readonly<{
  task: StandardTaskProjection;
  busy: boolean;
  onControl: (
    task: StandardTaskProjection,
    action: StandardTaskAction,
  ) => Promise<void>;
}>) {
  const actions = {
    pause: { label: "暂停", icon: Pause },
    resume: { label: "继续", icon: Play },
    cancel: { label: "取消", icon: Square },
  } as const;
  const controlAvailable = standardTaskControlAvailable();
  return (
    <>
      {task.available_actions.map((action) => {
        const { label, icon: Icon } = actions[action];
        return (
          <button
            key={action}
            type="button"
            title={
              controlAvailable ? label : "本机加密接口不可用，无法发送控制"
            }
            aria-label={`${label} ${task.title}`}
            disabled={busy || !controlAvailable}
            onClick={() => void onControl(task, action)}
            {...effectAttributes("press_feedback")}
          >
            <Icon size={15} aria-hidden="true" />
          </button>
        );
      })}
    </>
  );
}

export function OriginalOwnerDetail({
  task,
}: Readonly<{ task: StandardTaskProjection }>) {
  const detail = task.owner_detail;
  if (detail === null) return null;
  if (detail.kind === "resource") {
    const source = detail.task;
    return (
      <dl>
        <div>
          <dt>资源</dt>
          <dd>{source.resource_id}</dd>
        </div>
        <div>
          <dt>原来源</dt>
          <dd>
            {source.source_kind} / {source.source_id}
          </dd>
        </div>
        <div>
          <dt>来源版本 / 代</dt>
          <dd>
            {source.source_revision} / {source.generation}
          </dd>
        </div>
        <div>
          <dt>来源校验</dt>
          <dd>{source.source_fence.verification}</dd>
        </div>
        <div>
          <dt>关注状态</dt>
          <dd>{source.attention}</dd>
        </div>
        <div>
          <dt>依赖</dt>
          <dd>
            {source.dependency.kind === "independent"
              ? source.dependency.kind
              : source.dependency.state}
          </dd>
        </div>
        {source.error_code === null ? null : (
          <div>
            <dt>原错误码</dt>
            <dd>{source.error_code}</dd>
          </div>
        )}
      </dl>
    );
  }
  const job = detail.job;
  return (
    <>
      <dl>
        <div>
          <dt>原作业类型</dt>
          <dd>{job.job_type}</dd>
        </div>
        <div>
          <dt>原工作区</dt>
          <dd>{job.workspace_id}</dd>
        </div>
        <div>
          <dt>发起人</dt>
          <dd>{job.created_by}</dd>
        </div>
      </dl>
      <div className="system-job-status__task-steps">
        <table>
          <thead>
            <tr>
              <th>步骤</th>
              <th>状态</th>
              <th>尝试</th>
            </tr>
          </thead>
          <tbody>
            {job.steps.map((step) => (
              <tr key={step.step_id}>
                <td>{step.operation}</td>
                <td>{standardTaskStateText(step.state)}</td>
                <td>
                  {step.attempt} / {step.max_attempts}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </>
  );
}
