import {
  Activity,
  Cpu,
  ExternalLink,
  MemoryStick,
  RefreshCw,
} from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";

import type {
  JobRecord,
  LlmWorkbenchDefaultRouteSnapshot,
  SystemResourceSnapshot,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";
import {
  type BeichenLlmRoleStatus,
  type BeichenModelRoleStatus,
  beichenRuntime,
} from "../../platform/beichen-runtime.js";
import { jobRuntime } from "../../platform/job-runtime.js";

const MIN_AUTO_REFRESH_SECONDS = 5;
const MAX_AUTO_REFRESH_SECONDS = 3_600;

const jobStateLabels: Readonly<Record<JobRecord["state"], string>> = {
  created: "已创建",
  queued: "排队中",
  running: "运行中",
  pause_requested: "等待暂停",
  paused: "已暂停",
  cancel_requested: "等待取消",
  cancelled: "已取消",
  succeeded: "已完成",
  failed: "失败",
  interrupted: "已中断",
};

const modelRoles = [
  ["primary_chat", "唯一人格对话"],
  ["vision", "视觉模型"],
  ["tts", "语音合成"],
  ["stt", "语音识别"],
  ["embedding", "向量嵌入"],
  ["rerank", "重排序"],
] as const;

export type LlmJobStatusRuntimePort = Readonly<{
  list: typeof jobRuntime.list;
  workbenchDefaultRoute: typeof jobRuntime.workbenchDefaultRoute;
  systemResources: typeof jobRuntime.systemResources;
}>;

export type BeichenRoleStatusRuntimePort = Readonly<{
  llmRoleStatus: typeof beichenRuntime.llmRoleStatus;
}>;

export function LlmJobStatusView({
  runtime = jobRuntime,
  beichen = beichenRuntime,
  presentation = "full",
  onOpenFullPage,
}: Readonly<{
  runtime?: LlmJobStatusRuntimePort;
  beichen?: BeichenRoleStatusRuntimePort;
  presentation?: "sidebar" | "full";
  onOpenFullPage?: () => void;
}>) {
  const [jobs, setJobs] = useState<ReadonlyArray<JobRecord>>([]);
  const [workbenchDefaultRoute, setWorkbenchDefaultRoute] =
    useState<LlmWorkbenchDefaultRouteSnapshot | null>(null);
  const [resources, setResources] = useState<SystemResourceSnapshot | null>(
    null,
  );
  const [beichenStatus, setBeichenStatus] =
    useState<BeichenLlmRoleStatus | null>(null);
  const [loading, setLoading] = useState(true);
  const [errors, setErrors] = useState<ReadonlyArray<string>>([]);
  const [autoRefresh, setAutoRefresh] = useState(false);
  const [autoRefreshSeconds, setAutoRefreshSeconds] = useState(30);
  const loadingRef = useRef(false);

  const load = useCallback(async () => {
    if (loadingRef.current) return;
    loadingRef.current = true;
    setLoading(true);

    const [jobResult, routeResult, resourceResult, beichenResult] =
      await Promise.allSettled([
        runtime.list({ limit: 200 }),
        runtime.workbenchDefaultRoute(),
        runtime.systemResources(),
        beichen.llmRoleStatus(),
      ]);
    const nextErrors: string[] = [];

    if (jobResult.status === "fulfilled") {
      setJobs(jobResult.value.jobs.filter(isLlmJob));
    } else {
      nextErrors.push("易辰作业状态读取失败");
    }
    if (routeResult.status === "fulfilled") {
      setWorkbenchDefaultRoute(routeResult.value);
    } else {
      nextErrors.push("LLM 工作台默认模型读取失败");
    }
    if (resourceResult.status === "fulfilled") {
      setResources(resourceResult.value);
    } else {
      nextErrors.push("系统资源读取失败");
    }
    if (beichenResult.status === "fulfilled") {
      setBeichenStatus(beichenResult.value);
    } else {
      nextErrors.push("北辰中枢状态读取失败");
    }

    setErrors(nextErrors);
    setLoading(false);
    loadingRef.current = false;
  }, [beichen, runtime]);

  useEffect(() => {
    void load();
  }, [load]);

  useEffect(() => {
    if (!autoRefresh) return undefined;
    const intervalId = window.setInterval(
      () => void load(),
      clampRefreshSeconds(autoRefreshSeconds) * 1_000,
    );
    return () => window.clearInterval(intervalId);
  }, [autoRefresh, autoRefreshSeconds, load]);

  const compact = presentation === "sidebar";

  return (
    <section
      className={`llm-job-status llm-job-status--${presentation}${
        errors.length > 0 ? " llm-job-status--has-errors" : ""
      }`}
      aria-labelledby={`llm-jobs-title-${presentation}`}
    >
      <header className="llm-job-status__header">
        <div>
          <Activity size={18} aria-hidden="true" />
          <h2 id={`llm-jobs-title-${presentation}`}>LLM 作业状态</h2>
        </div>
        <div className="llm-job-status__actions">
          {!compact || onOpenFullPage === undefined ? null : (
            <button
              type="button"
              aria-label="打开完整 LLM 作业状态页面"
              data-tooltip="打开完整页面"
              onClick={onOpenFullPage}
              {...effectAttributes("press_feedback")}
            >
              <ExternalLink size={15} aria-hidden="true" />
            </button>
          )}
          <button
            type="button"
            aria-label="刷新 LLM 作业状态"
            data-tooltip="刷新"
            disabled={loading}
            onClick={() => void load()}
            {...effectAttributes("press_feedback")}
          >
            <RefreshCw
              className={loading ? "llm-job-status__refreshing" : undefined}
              size={16}
              aria-hidden="true"
            />
          </button>
        </div>
      </header>

      <ResourceSummary snapshot={resources} compact={compact} />

      <div className="llm-job-status__refresh-policy">
        <label>
          <input
            type="checkbox"
            checked={autoRefresh}
            onChange={(event) => setAutoRefresh(event.currentTarget.checked)}
          />
          自动刷新
        </label>
        <label>
          间隔
          <input
            type="number"
            min={MIN_AUTO_REFRESH_SECONDS}
            max={MAX_AUTO_REFRESH_SECONDS}
            step={1}
            value={autoRefreshSeconds}
            disabled={!autoRefresh}
            onChange={(event) => {
              const parsed = Number.parseInt(event.currentTarget.value, 10);
              if (Number.isFinite(parsed)) setAutoRefreshSeconds(parsed);
            }}
            onBlur={() =>
              setAutoRefreshSeconds(clampRefreshSeconds(autoRefreshSeconds))
            }
            aria-label="自动刷新间隔秒数"
          />
          秒
        </label>
      </div>

      {errors.length === 0 ? null : (
        <p className="llm-job-status__error" role="alert">
          {errors.join("；")}
        </p>
      )}

      <BeichenStatusSection status={beichenStatus} compact={compact} />

      {compact ? (
        <YiChenCompactStatus
          jobs={jobs}
          workbenchDefaultRoute={workbenchDefaultRoute}
          loading={loading}
        />
      ) : (
        <YiChenFullStatus
          jobs={jobs}
          workbenchDefaultRoute={workbenchDefaultRoute}
          loading={loading}
        />
      )}
    </section>
  );
}

function ResourceSummary({
  snapshot,
  compact,
}: Readonly<{
  snapshot: SystemResourceSnapshot | null;
  compact: boolean;
}>) {
  const gpuMemory = snapshot?.gpu_memory;
  const items = [
    {
      key: "cpu",
      label: "CPU",
      value:
        snapshot === null
          ? "--"
          : formatPercent(snapshot.cpu_usage_milli_percent / 1_000),
      icon: Cpu,
    },
    {
      key: "memory",
      label: "内存",
      value:
        snapshot === null
          ? "--"
          : `${formatBytes(snapshot.memory_used_bytes)} / ${formatBytes(snapshot.memory_total_bytes)}`,
      icon: MemoryStick,
    },
    {
      key: "gpu",
      label: "显存",
      value:
        gpuMemory === null || gpuMemory === undefined
          ? "不可用"
          : `${formatBytes(gpuMemory.used_bytes)} / ${formatBytes(gpuMemory.total_bytes)}`,
      icon: Activity,
    },
  ];

  return (
    <section
      className={`llm-resource-strip${compact ? " llm-resource-strip--compact" : ""}`}
      aria-label="系统资源占用"
    >
      {items.map(({ key, label, value, icon: Icon }) => (
        <div className="llm-resource-strip__item" key={key}>
          <Icon size={14} aria-hidden="true" />
          <span>{label}</span>
          <strong>{value}</strong>
        </div>
      ))}
    </section>
  );
}

function BeichenStatusSection({
  status,
  compact,
}: Readonly<{
  status: BeichenLlmRoleStatus | null;
  compact: boolean;
}>) {
  return (
    <section className="llm-job-status__section" aria-label="北辰中枢状态">
      <header className="llm-job-status__section-header">
        <h3>北辰中枢</h3>
        <span>{beichenActivityLabel(status)}</span>
      </header>
      {status === null ? (
        <p className="llm-job-status__empty">尚未取得北辰中枢状态</p>
      ) : (
        <div
          className={`llm-role-list${compact ? " llm-role-list--compact" : ""}`}
        >
          {modelRoles.map(([role, label]) => {
            const roleStatus = status.roles[role];
            return (
              <article className="llm-role-row" key={role}>
                <span>{label}</span>
                <strong title={modelRouteTitle(roleStatus)}>
                  {modelRouteLabel(roleStatus)}
                </strong>
                <StatusBadge status={roleStatusLabel(roleStatus)} />
              </article>
            );
          })}
        </div>
      )}
    </section>
  );
}

function YiChenCompactStatus({
  jobs,
  workbenchDefaultRoute,
  loading,
}: Readonly<{
  jobs: ReadonlyArray<JobRecord>;
  workbenchDefaultRoute: LlmWorkbenchDefaultRouteSnapshot | null;
  loading: boolean;
}>) {
  const runningJobs = jobs.filter((job) => job.state === "running").length;
  return (
    <section
      className="llm-job-status__section"
      aria-label="易辰 LLM 工作台摘要"
    >
      <header className="llm-job-status__section-header">
        <h3>易辰 LLM 工作台</h3>
      </header>
      <div className="llm-workbench-summary">
        <span>记录 {loading ? "--" : jobs.length}</span>
        <span>运行中 {loading ? "--" : runningJobs}</span>
        <span>
          默认模型{" "}
          {loading ? "--" : (workbenchDefaultRoute?.model_id ?? "未选择")}
        </span>
      </div>
    </section>
  );
}

function YiChenFullStatus({
  jobs,
  workbenchDefaultRoute,
  loading,
}: Readonly<{
  jobs: ReadonlyArray<JobRecord>;
  workbenchDefaultRoute: LlmWorkbenchDefaultRouteSnapshot | null;
  loading: boolean;
}>) {
  return (
    <>
      <section className="llm-job-status__section" aria-label="易辰 LLM 作业">
        <header className="llm-job-status__section-header">
          <h3>易辰 LLM 作业</h3>
        </header>
        {loading && jobs.length === 0 ? (
          <p className="llm-job-status__empty">正在读取 LLM 作业...</p>
        ) : null}
        {!loading && jobs.length === 0 ? (
          <p className="llm-job-status__empty">当前没有 LLM 作业</p>
        ) : null}
        {jobs.map((job) => (
          <article className="llm-job-row" key={job.job_id}>
            <div className="job-row__identity">
              <strong>{job.job_type}</strong>
              <small>{job.job_id}</small>
            </div>
            <span>{llmJobStateText(job.state)}</span>
            <progress
              max={job.progress.total_units ?? 1}
              value={job.progress.completed_units}
              aria-label={`${job.job_type} 进度`}
            />
            <span>修订 {job.revision}</span>
          </article>
        ))}
      </section>
      <section
        className="llm-job-status__section"
        aria-label="LLM 工作台默认模型"
      >
        <header className="llm-job-status__section-header">
          <h3>LLM 工作台默认模型</h3>
        </header>
        {!loading && workbenchDefaultRoute === null ? (
          <p className="llm-job-status__empty">尚未取得工作台模型状态</p>
        ) : null}
        {workbenchDefaultRoute === null ? null : (
          <article className="llm-channel-row">
            <div className="job-row__identity">
              <strong>{workbenchDefaultRoute.model_id ?? "未选择"}</strong>
              <small>{workbenchDefaultRoute.channel_id ?? "工作台 V2"}</small>
            </div>
            <span>{workbenchDefaultRoute.availability}</span>
          </article>
        )}
      </section>
    </>
  );
}

function StatusBadge({ status }: Readonly<{ status: string }>) {
  const tone =
    status === "运行中" ? "ready" : status === "无法连接" ? "error" : "idle";
  return (
    <span className={`llm-status-badge llm-status-badge--${tone}`}>
      {status}
    </span>
  );
}

export function isLlmJob(
  job: Readonly<Pick<JobRecord, "job_type" | "steps">>,
): boolean {
  return (
    job.job_type.startsWith("llm.") ||
    job.steps.some(
      (step) =>
        step.operation === "llm.toolbox.execute" ||
        step.operation.startsWith("llm."),
    )
  );
}

export function llmJobStateText(state: JobRecord["state"]): string {
  return jobStateLabels[state];
}

export function roleStatusLabel(status: BeichenModelRoleStatus): string {
  if (status.availability === "unavailable" && status.channel_id === null && status.model_id === null)
    return "配置不可用";
  if (!status.enabled || status.availability === "disabled") return "已关闭";
  if (status.availability === "unconfigured") return "未配置";
  if (status.availability === "unavailable") return "无法连接";
  if (status.loaded === true) return "运行中";
  if (
    status.last_failed_at !== null &&
    (status.last_succeeded_at === null ||
      status.last_failed_at > status.last_succeeded_at)
  ) {
    return "无法连接";
  }
  if (status.last_succeeded_at !== null) return "运行中";
  return "可用";
}

function modelRouteLabel(status: BeichenModelRoleStatus): string {
  return status.model_id ?? "未选择";
}

function modelRouteTitle(status: BeichenModelRoleStatus): string {
  if (status.channel_id === null) return modelRouteLabel(status);
  return `${status.channel_id} / ${modelRouteLabel(status)}`;
}

function beichenActivityLabel(status: BeichenLlmRoleStatus | null): string {
  if (status === null) return "等待刷新";
  if (status.activity.state === "running") {
    const role = modelRoles.find(([key]) => key === status.activity.role)?.[1];
    return role === undefined ? "处理中" : `正在调用 ${role}`;
  }
  if (status.activity.state === "failed") return "最近调用失败";
  return status.runtime.status === "ready" ? "空闲" : status.runtime.status;
}

function clampRefreshSeconds(value: number): number {
  return Math.min(
    MAX_AUTO_REFRESH_SECONDS,
    Math.max(MIN_AUTO_REFRESH_SECONDS, Math.round(value)),
  );
}

function formatPercent(value: number): string {
  return `${value.toFixed(value < 10 ? 1 : 0)}%`;
}

function formatBytes(value: number): string {
  const gibibytes = value / 1_073_741_824;
  if (gibibytes >= 1) return `${gibibytes.toFixed(gibibytes < 10 ? 1 : 0)} GB`;
  return `${Math.round(value / 1_048_576)} MB`;
}
