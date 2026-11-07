import {
  Activity,
  Bell,
  Bot,
  CheckCircle2,
  Clock3,
  Cpu,
  ExternalLink,
  MemoryStick,
  Play,
  RefreshCw,
  TriangleAlert,
} from "lucide-react";
import { useEffect, useMemo, useState, useSyncExternalStore } from "react";

import type {
  LlmWorkbenchDefaultRouteSnapshot,
  StandardTaskProjection,
  SystemActivitySnapshot,
  SystemResourceSnapshot,
  YichenCapabilityRegistryEntry,
  YichenCapabilityRegistrySnapshot,
} from "../../../../../.tmp/yichen-contracts/index.js";
import {
  activityReadErrorText,
  beichenTaskText,
  systemActivityReadErrors,
  workbenchTaskText,
} from "../../core/exit-view.js";
import { effectAttributes } from "../../design/effects.js";
import {
  acknowledgeNotification,
  getNotificationSnapshot,
  type SystemNotification,
  subscribeNotifications,
} from "../../notifications/notification-center.js";
import type { BeichenLlmRoleStatus } from "../../platform/beichen-runtime.js";
import { FullPageTerminal } from "../terminal/read-only-terminal.js";
import { isLlmJob, roleStatusLabel } from "./llm-job-status-view.js";
import {
  CompactStandardTasks,
  StandardTaskPanel,
  standardTaskIsActive,
  summarizeStandardTasks,
} from "./standard-task-panel.js";
import {
  isDeferredSystemStatusCode,
  type SystemJobStatusCoordinator,
  type SystemJobStatusSnapshot,
  type SystemStatusReadState,
  type SystemStatusSource,
  systemJobStatusCoordinatorFor,
  systemStatusSourceLabels,
} from "./system-job-status-store.js";

type SystemJobTab = "active" | "all" | "llm" | "tools" | "notifications";

const roleLabels = {
  primary_chat: "唯一人格对话",
  vision: "视觉模型",
  tts: "语音合成",
  stt: "语音识别",
  embedding: "向量嵌入",
  rerank: "重排序",
} as const;

const workbenchRoleLabels: Record<string, string> = {
  chat: "默认对话",
  vision: "视觉模型",
  embedding: "向量嵌入",
  rerank: "重排序",
};

export function SystemJobStatusView({
  runtimeScope,
  localTaskWorkspaceId = null,
  localTaskOwnerScope = runtimeScope,
  presentation = "full",
  sidebarMode = "job_status",
  onOpenFullPage,
}: Readonly<{
  runtimeScope: string;
  localTaskWorkspaceId?: string | null;
  localTaskOwnerScope?: string;
  presentation?: "sidebar" | "full";
  sidebarMode?: "job_status" | "quick_status";
  onOpenFullPage?: () => void;
}>) {
  const [tab, setTab] = useState<SystemJobTab>("active");
  const coordinator = useMemo(
    () =>
      systemJobStatusCoordinatorFor(
        runtimeScope,
        localTaskWorkspaceId,
        localTaskOwnerScope,
      ),
    [runtimeScope, localTaskWorkspaceId, localTaskOwnerScope],
  );
  const status = useSyncExternalStore(
    coordinator.subscribe,
    coordinator.getSnapshot,
    coordinator.getSnapshot,
  );
  const notifications = useSyncExternalStore(
    subscribeNotifications,
    getNotificationSnapshot,
    getNotificationSnapshot,
  );

  const tasks = status.tasks?.tasks ?? [];
  const summary = {
    ...summarizeStandardTasks(tasks),
    attention: notifications.filter(notificationNeedsAttention).length,
  };
  const llmTasks = tasks.filter((task) =>
    task.owner_detail?.kind === "framework"
      ? isLlmJob(task.owner_detail.job)
      : status.tasks?.providers.some(
          (provider) =>
            provider.provider_id === task.provider_id &&
            provider.task_types.some(
              (type) =>
                type.type_id === task.type_id &&
                type.owner_adapter === "workbench.component.v2",
            ),
        ),
  );
  const compact = presentation === "sidebar";
  const quickStatus = compact && sidebarMode === "quick_status";
  const taskPageKnown =
    status.tasks !== null &&
    status.tasks.providers.every((provider) => provider.available);
  const title = quickStatus ? "系统工作状态" : "系统作业状态";
  const errorNotice =
    status.errors.length === 0 ? null : (
      <p className="system-job-status__error" role="alert">
        {status.errors.join("；")}
      </p>
    );

  return (
    <section
      className={`system-job-status system-job-status--${presentation}`}
      aria-labelledby={`system-job-status-title-${presentation}`}
    >
      <header className="system-job-status__header">
        <div>
          <Activity size={19} aria-hidden="true" />
          <span>
            <h1 id={`system-job-status-title-${presentation}`}>{title}</h1>
            <small>
              {status.loading
                ? quickStatus
                  ? "正在同步本机资源与模型接口"
                  : "正在同步"
                : quickStatus
                  ? "本机资源与模型接口"
                  : "持续作业、LLM 与提醒"}
            </small>
          </span>
        </div>
        <div className="system-job-status__header-actions">
          {compact && onOpenFullPage !== undefined ? (
            <button
              type="button"
              title="打开完整页面"
              aria-label="打开完整系统作业状态页面"
              onClick={onOpenFullPage}
              {...effectAttributes("press_feedback")}
            >
              <ExternalLink size={15} aria-hidden="true" />
            </button>
          ) : null}
          <button
            type="button"
            title="刷新"
            aria-label="刷新系统作业状态"
            aria-busy={status.loading}
            disabled={status.loading}
            onClick={() => void coordinator.refresh()}
            {...effectAttributes("press_feedback")}
          >
            <RefreshCw
              className={
                status.loading ? "system-job-status__spinning" : undefined
              }
              size={16}
              aria-hidden="true"
            />
          </button>
        </div>
      </header>

      <div className="system-job-status__refresh-section">
        <RefreshPolicy coordinator={coordinator} snapshot={status} />
        <SystemReadStatusPanel
          reads={status.reads}
          sources={
            Object.keys(systemStatusSourceLabels).filter(
              (source) =>
                !(compact && source === "capability-registry") &&
                !(
                  source === "jobs" &&
                  (quickStatus || !status.localTaskSourceAvailable)
                ),
            ) as SystemStatusSource[]
          }
        />
      </div>

      {quickStatus ? null : (
        <fieldset className="system-job-status__summary">
          <legend className="visually-hidden">状态摘要</legend>
          <StatusMetric
            icon={Play}
            label="运行"
            value={
              status.reads.jobs.updatedAtUnixMs === null || !taskPageKnown
                ? null
                : summary.running
            }
          />
          <StatusMetric
            icon={Clock3}
            label="排队"
            value={
              status.reads.jobs.updatedAtUnixMs === null || !taskPageKnown
                ? null
                : summary.queued
            }
          />
          <StatusMetric
            icon={TriangleAlert}
            label="异常"
            value={
              status.reads.jobs.updatedAtUnixMs === null || !taskPageKnown
                ? null
                : summary.failed
            }
            {...(summary.failed > 0 ? { tone: "warning" as const } : {})}
          />
          <StatusMetric
            icon={Bell}
            label="提醒"
            value={summary.attention}
            {...(summary.attention > 0 ? { tone: "attention" as const } : {})}
          />
        </fieldset>
      )}

      {compact ? (
        <>
          {errorNotice}
          {quickStatus
            ? null
            : status.tasks?.providers
                .filter((provider) => !provider.available)
                .map((provider) => (
                  <p
                    key={provider.provider_id}
                    className="system-job-status__error"
                    role="status"
                  >
                    {provider.display_name}：来源不可用
                  </p>
                ))}
          <CompactSystemStatus
            tasks={tasks}
            notifications={notifications}
            resources={status.resources}
            beichen={status.beichen}
            workbenchDefaultRoute={status.workbenchDefaultRoute}
            showActivity={!quickStatus}
            jobsKnown={
              status.reads.jobs.updatedAtUnixMs !== null && taskPageKnown
            }
          />
        </>
      ) : (
        <div className="system-job-status__full-content">
          {errorNotice}
          <div className="system-job-status__full-body">
            <nav className="system-job-status__tabs" aria-label="作业状态分类">
              <TabButton id="active" current={tab} onSelect={setTab}>
                进行中
              </TabButton>
              <TabButton id="all" current={tab} onSelect={setTab}>
                全部作业
              </TabButton>
              <TabButton id="llm" current={tab} onSelect={setTab}>
                LLM 与资源
              </TabButton>
              <TabButton id="tools" current={tab} onSelect={setTab}>
                工具注册表
              </TabButton>
              <TabButton id="notifications" current={tab} onSelect={setTab}>
                提醒
              </TabButton>
            </nav>
            {tab === "active" ? (
              <StandardTaskPanel
                key={JSON.stringify([
                  runtimeScope,
                  localTaskWorkspaceId,
                  localTaskOwnerScope,
                  status.taskProviderFilter,
                ])}
                page={status.tasks}
                providerFilter={status.taskProviderFilter}
                sourceAvailable={status.localTaskSourceAvailable}
                activeOnly
                coordinator={coordinator}
              />
            ) : null}
            {tab === "all" ? (
              <StandardTaskPanel
                key={JSON.stringify([
                  runtimeScope,
                  localTaskWorkspaceId,
                  localTaskOwnerScope,
                  status.taskProviderFilter,
                ])}
                page={status.tasks}
                providerFilter={status.taskProviderFilter}
                sourceAvailable={status.localTaskSourceAvailable}
                activeOnly={false}
                coordinator={coordinator}
              />
            ) : null}
            {tab === "llm" ? (
              <LlmAndResourceView
                tasks={llmTasks}
                resources={status.resources}
                beichen={status.beichen}
                workbenchDefaultRoute={status.workbenchDefaultRoute}
                jobsKnown={
                  status.reads.jobs.updatedAtUnixMs !== null && taskPageKnown
                }
              />
            ) : null}
            {tab === "tools" ? (
              <ToolRegistryPanel snapshot={status.capabilityRegistry} />
            ) : null}
            {tab === "notifications" ? (
              <NotificationList notifications={notifications} />
            ) : null}
          </div>
        </div>
      )}
      <SystemActivityPanel
        snapshot={status.activity}
        readState={status.reads.activity}
      />
      {quickStatus ? <FullPageTerminal trigger="status_summary" /> : null}
    </section>
  );
}

export function SystemReadStatusPanel({
  reads,
  sources,
}: Readonly<{
  reads: Readonly<Record<SystemStatusSource, SystemStatusReadState>>;
  sources?: ReadonlyArray<SystemStatusSource>;
}>) {
  const pending = Object.entries(reads).filter(
    ([source, read]) =>
      read.phase !== "fresh" &&
      (sources === undefined || sources.includes(source as SystemStatusSource)),
  );
  if (pending.length === 0) return null;
  return (
    <ul
      className="system-job-status__read-status"
      aria-label="状态读取进度"
      aria-live="polite"
    >
      {pending.map(([source, read]) => (
        <li key={source} data-phase={read.phase}>
          <span>{systemStatusSourceLabels[source as SystemStatusSource]}</span>
          <small>
            {read.phase === "deferred"
              ? read.errorCode === "system_job_status.read_pending"
                ? "读取尚未完成"
                : "延后读取"
              : read.phase === "failed"
                ? "读取失败"
                : read.phase === "reading"
                  ? "读取中"
                  : "尚未读取"}
            {read.updatedAtUnixMs === null
              ? "，状态未知"
              : `，沿用 ${formatRefreshTime(read.updatedAtUnixMs)} 快照`}
          </small>
        </li>
      ))}
    </ul>
  );
}

export function SystemActivityPanel({
  snapshot,
  readState,
}: Readonly<{
  snapshot: SystemActivitySnapshot | null;
  readState?: SystemStatusReadState;
}>) {
  const deferredMessages = new Set(
    readState?.phase === "deferred"
      ? snapshot?.errors
          .filter((error) => isDeferredSystemStatusCode(error.code))
          .map(activityReadErrorText)
      : [],
  );
  const errors =
    snapshot === null
      ? []
      : systemActivityReadErrors(snapshot).filter(
          (message) => !deferredMessages.has(message),
        );
  const running = (value: boolean | null | undefined) =>
    value === true ? "运行中" : value === false ? "未运行" : "尚未取得";
  return (
    <section
      className="system-job-status__activity"
      aria-label="模块与任务活动"
    >
      <header>
        <h2>模块与任务活动</h2>
        <small>
          {snapshot === null ||
          !Number.isSafeInteger(snapshot.observed_at_unix_ms)
            ? "尚未读取"
            : `更新于 ${formatRefreshTime(snapshot.observed_at_unix_ms)}`}
        </small>
      </header>
      <dl>
        <div>
          <dt>北辰中枢</dt>
          <dd>
            <span>服务：{running(snapshot?.beichen_running)}</span>
            <span>
              {snapshot === null ? "任务尚未读取" : beichenTaskText(snapshot)}
            </span>
          </dd>
        </div>
        <div>
          <dt>LLM 工作台</dt>
          <dd>
            <span>服务：{running(snapshot?.workbench_running)}</span>
            <span>
              {snapshot === null ? "任务尚未读取" : workbenchTaskText(snapshot)}
            </span>
          </dd>
        </div>
      </dl>
      {errors.length > 0 ? (
        <p className="system-job-status__error" role="alert">
          {errors.join("；")}
        </p>
      ) : null}
    </section>
  );
}

function RefreshPolicy({
  coordinator,
  snapshot,
}: Readonly<{
  coordinator: SystemJobStatusCoordinator;
  snapshot: SystemJobStatusSnapshot;
}>) {
  const [intervalDraft, setIntervalDraft] = useState(() =>
    String(snapshot.autoRefreshSeconds),
  );
  useEffect(() => {
    setIntervalDraft(String(snapshot.autoRefreshSeconds));
  }, [snapshot.autoRefreshSeconds]);

  function commitInterval() {
    const seconds = Number.parseInt(intervalDraft, 10);
    if (Number.isFinite(seconds)) {
      coordinator.setAutoRefreshSeconds(seconds);
      setIntervalDraft(String(coordinator.getSnapshot().autoRefreshSeconds));
      return;
    }
    setIntervalDraft(String(snapshot.autoRefreshSeconds));
  }

  return (
    <div className="system-job-status__refresh-policy">
      <label>
        <input
          type="checkbox"
          checked={snapshot.autoRefresh}
          onChange={(event) =>
            coordinator.setAutoRefresh(event.currentTarget.checked)
          }
        />
        <span>自动刷新</span>
      </label>
      <label>
        <span>间隔</span>
        <input
          type="number"
          min={5}
          max={3_600}
          step={1}
          value={intervalDraft}
          disabled={!snapshot.autoRefresh}
          aria-label="系统作业状态自动刷新间隔秒数"
          onChange={(event) => setIntervalDraft(event.currentTarget.value)}
          onBlur={commitInterval}
          onKeyDown={(event) => {
            if (event.key === "Enter") event.currentTarget.blur();
          }}
        />
        <span>秒</span>
      </label>
      <small>
        {snapshot.refreshedAtUnixMs === null
          ? "尚未刷新"
          : `更新于 ${formatRefreshTime(snapshot.refreshedAtUnixMs)}`}
      </small>
    </div>
  );
}

function StatusMetric({
  icon: Icon,
  label,
  value,
  tone,
}: Readonly<{
  icon: typeof Activity;
  label: string;
  value: number | null;
  tone?: "warning" | "attention";
}>) {
  return (
    <span data-tone={tone}>
      <Icon size={15} aria-hidden="true" />
      <small>{label}</small>
      <strong>{value ?? "--"}</strong>
    </span>
  );
}

function CompactSystemStatus({
  tasks,
  notifications,
  resources,
  beichen,
  workbenchDefaultRoute,
  showActivity,
  jobsKnown,
}: Readonly<{
  tasks: ReadonlyArray<StandardTaskProjection>;
  notifications: ReadonlyArray<SystemNotification>;
  resources: SystemResourceSnapshot | null;
  beichen: BeichenLlmRoleStatus | null;
  workbenchDefaultRoute: LlmWorkbenchDefaultRouteSnapshot | null;
  showActivity: boolean;
  jobsKnown: boolean;
}>) {
  const active = tasks.filter(standardTaskIsActive).slice(0, 4);
  const alerts = notifications.filter(notificationNeedsAttention).slice(0, 3);
  return (
    <div className="system-job-status__compact-body">
      <section>
        <header>
          <h2>资源占用</h2>
          <span>本机 / 易辰</span>
        </header>
        <ResourceComparison snapshot={resources} compact />
      </section>
      <section>
        <header>
          <h2>模型接口</h2>
          <span>{beichenActivityLabel(beichen)}</span>
        </header>
        <DefaultRouteOverview
          workbench={workbenchDefaultRoute}
          beichen={beichen}
          compact
        />
      </section>
      {showActivity ? (
        <>
          <section>
            <header>
              <h2>持续作业</h2>
              <span>{jobsKnown ? active.length : "--"}</span>
            </header>
            {active.length === 0 ? (
              <p className="system-job-status__empty">
                {jobsKnown ? "当前页没有持续作业" : "尚未取得完整作业状态"}
              </p>
            ) : (
              <CompactStandardTasks tasks={active} />
            )}
          </section>
          <section>
            <header>
              <h2>近期提醒</h2>
              <span>{alerts.length}</span>
            </header>
            {alerts.length === 0 ? (
              <p className="system-job-status__empty">暂无需要关注的提醒</p>
            ) : (
              alerts.map((notification) => (
                <article
                  className="system-job-status__compact-alert"
                  data-level={notification.level}
                  key={notification.id}
                >
                  <strong>{notification.source}</strong>
                  <span>{notification.message}</span>
                </article>
              ))
            )}
          </section>
        </>
      ) : null}
    </div>
  );
}

function TabButton({
  id,
  current,
  onSelect,
  children,
}: Readonly<{
  id: SystemJobTab;
  current: SystemJobTab;
  onSelect: (tab: SystemJobTab) => void;
  children: string;
}>) {
  return (
    <button
      type="button"
      role="tab"
      aria-selected={current === id}
      onClick={() => onSelect(id)}
      {...effectAttributes("press_feedback")}
    >
      {children}
    </button>
  );
}

function LlmAndResourceView({
  tasks,
  resources,
  beichen,
  workbenchDefaultRoute,
  jobsKnown,
}: Readonly<{
  tasks: ReadonlyArray<StandardTaskProjection>;
  resources: SystemResourceSnapshot | null;
  beichen: BeichenLlmRoleStatus | null;
  workbenchDefaultRoute: LlmWorkbenchDefaultRouteSnapshot | null;
  jobsKnown: boolean;
}>) {
  return (
    <div className="system-job-status__llm" role="tabpanel">
      <ResourceComparison snapshot={resources} />
      <DefaultRouteOverview
        workbench={workbenchDefaultRoute}
        beichen={beichen}
      />
      <div className="system-job-status__llm-grid">
        <section>
          <header>
            <h2>北辰中枢</h2>
            <span>{beichenActivityLabel(beichen)}</span>
          </header>
          {beichen === null ? (
            <p className="system-job-status__empty">尚未取得模型状态</p>
          ) : (
            Object.entries(roleLabels).map(([role, label]) => {
              const status = beichen.roles[role as keyof typeof roleLabels];
              return (
                <article className="system-job-status__role" key={role}>
                  <span>{label}</span>
                  <strong>{status.model_id ?? "未选择"}</strong>
                  <small>{roleStatusLabel(status)}</small>
                </article>
              );
            })
          )}
        </section>
        <section>
          <header>
            <h2>LLM 工作台模型</h2>
            <span>
              {workbenchDefaultRoute === null
                ? "未取得"
                : (workbenchDefaultRoute.roles ?? []).length}
            </span>
          </header>
          {workbenchDefaultRoute === null ? (
            <p className="system-job-status__empty">尚未取得工作台模型状态</p>
          ) : (
            (workbenchDefaultRoute.roles ?? []).map((role) => (
              <article className="system-job-status__role" key={role.role}>
                <span>{workbenchRoleLabels[role.role] ?? role.role}</span>
                <strong>{role.model_id ?? "未选择"}</strong>
                <small>{role.availability}</small>
              </article>
            ))
          )}
        </section>
      </div>
      <section className="system-job-status__llm-jobs">
        <header>
          <h2>LLM 作业</h2>
          <span>{jobsKnown ? tasks.length : "--"}</span>
        </header>
        {tasks.length === 0 ? (
          <p className="system-job-status__empty">
            {jobsKnown ? "当前没有 LLM 作业" : "尚未取得作业状态"}
          </p>
        ) : (
          <CompactStandardTasks tasks={tasks.slice(0, 20)} />
        )}
      </section>
    </div>
  );
}

export function ResourceComparison({
  snapshot,
  compact = false,
}: Readonly<{
  snapshot: SystemResourceSnapshot | null;
  compact?: boolean;
}>) {
  const application = snapshot?.application_resources;
  const memoryPercent =
    snapshot === null
      ? null
      : (snapshot.memory_used_bytes / snapshot.memory_total_bytes) * 100;
  const gpuPercent =
    snapshot?.gpu_memory == null
      ? null
      : (snapshot.gpu_memory.used_bytes / snapshot.gpu_memory.total_bytes) *
        100;
  const rows = [
    {
      key: "cpu",
      label: "CPU",
      icon: Cpu,
      machine:
        snapshot === null
          ? "--"
          : formatPercent(snapshot.cpu_usage_milli_percent / 1_000),
      application:
        application === undefined
          ? "--"
          : formatPercent(application.cpu_usage_milli_percent / 1_000),
    },
    {
      key: "memory",
      label: "内存",
      icon: MemoryStick,
      machine:
        snapshot === null
          ? "--"
          : compact
            ? formatPercent(memoryPercent ?? 0)
            : `${formatBytes(snapshot.memory_used_bytes)} / ${formatBytes(snapshot.memory_total_bytes)}`,
      application:
        application === undefined
          ? "--"
          : compact
            ? formatBytes(application.resident_memory_bytes)
            : `${formatBytes(application.resident_memory_bytes)} · ${formatPercent(
                (application.resident_memory_bytes /
                  (snapshot?.memory_total_bytes ?? 1)) *
                  100,
              )}`,
    },
    {
      key: "gpu",
      label: "显存",
      icon: Activity,
      machine:
        snapshot === null
          ? "--"
          : snapshot.gpu_memory == null
            ? "不可用"
            : compact
              ? formatPercent(gpuPercent ?? 0)
              : `${formatBytes(snapshot.gpu_memory.used_bytes)} / ${formatBytes(snapshot.gpu_memory.total_bytes)}`,
      application:
        application === undefined
          ? "--"
          : application.gpu_memory_used_bytes == null
            ? "不可用"
            : formatBytes(application.gpu_memory_used_bytes),
    },
  ] as const;
  return (
    <section
      className={`system-job-status__resource-comparison${compact ? " system-job-status__resource-comparison--compact" : ""}`}
      aria-label="本机与易辰资源占用"
    >
      <div aria-hidden="true">
        <span>指标</span>
        <span>本机</span>
        <span>易辰</span>
      </div>
      {rows.map(
        ({ key, label, icon: Icon, machine, application: appValue }) => (
          <article key={key}>
            <span>
              <Icon size={14} aria-hidden="true" />
              <strong>{label}</strong>
            </span>
            <span title={`本机${label}占用`}>{machine}</span>
            <span title={`易辰${label}占用`}>{appValue}</span>
          </article>
        ),
      )}
      {application === undefined ? null : (
        <small>{application.process_count} 个易辰相关进程</small>
      )}
    </section>
  );
}

export function DefaultRouteOverview({
  workbench,
  beichen,
  compact = false,
}: Readonly<{
  workbench: LlmWorkbenchDefaultRouteSnapshot | null;
  beichen: BeichenLlmRoleStatus | null;
  compact?: boolean;
}>) {
  const beichenRoute = beichen?.roles.primary_chat;
  return (
    <section
      className={`system-job-status__default-routes${compact ? " system-job-status__default-routes--compact" : ""}`}
      aria-label="LLM 默认渠道"
    >
      <DefaultRouteRow
        icon={Cpu}
        label="LLM 工作台"
        channelId={workbench?.channel_id ?? null}
        modelId={workbench?.model_id ?? null}
        state={workbench?.availability ?? "unknown"}
      />
      <DefaultRouteRow
        icon={Bot}
        label="北辰中枢"
        channelId={beichenRoute?.channel_id ?? null}
        modelId={beichenRoute?.model_id ?? null}
        state={beichenRoute?.availability ?? "unknown"}
      />
      {workbench?.roles?.map((role) => (
        <DefaultRouteRow
          key={role.role}
          icon={Cpu}
          label={`LLM 工作台 · ${workbenchRoleLabels[role.role] ?? role.role}`}
          channelId={role.channel_id ?? null}
          modelId={role.model_id ?? null}
          state={role.availability}
        />
      ))}
    </section>
  );
}

function DefaultRouteRow({
  icon: Icon,
  label,
  channelId,
  modelId,
  state,
}: Readonly<{
  icon: typeof Activity;
  label: string;
  channelId: string | null;
  modelId: string | null;
  state: string;
}>) {
  const waiting = state === "unknown";
  const channelLabel = waiting ? "等待刷新" : (channelId ?? "未配置");
  const modelLabel = waiting ? "尚未读取" : (modelId ?? "未选择模型");
  return (
    <article data-state={state}>
      <Icon size={14} aria-hidden="true" />
      <span>
        <small>{label}</small>
        <strong title={channelLabel}>{channelLabel}</strong>
      </span>
      <span>
        <small title={modelLabel}>{modelLabel}</small>
        <em>{defaultRouteStateLabel(state)}</em>
      </span>
    </article>
  );
}

export function ToolRegistryPanel({
  snapshot,
}: Readonly<{ snapshot: YichenCapabilityRegistrySnapshot | null }>) {
  if (snapshot === null) {
    return (
      <p className="system-job-status__empty" role="tabpanel">
        尚未取得工具注册表状态
      </p>
    );
  }
  if (snapshot.refreshed_at_unix_ms === null) {
    return (
      <p className="system-job-status__empty" role="tabpanel">
        工具注册表尚未生成快照
      </p>
    );
  }
  return (
    <div className="system-job-status__tool-registry" role="tabpanel">
      <header>
        <span>
          <strong>易辰框架工具</strong>
          <small>
            第 {snapshot.generation} 代 · {snapshot.entries.length} 项
          </small>
        </span>
        <span className="system-job-status__tool-sources">
          {snapshot.sources.map((source) => (
            <small key={source.kind} data-state={source.state}>
              {capabilityKindLabel(source.kind)}{" "}
              {capabilitySourceStateLabel(source.state)}
            </small>
          ))}
        </span>
      </header>
      {snapshot.entries.length === 0 ? (
        <p className="system-job-status__empty">当前注册表没有登记项</p>
      ) : (
        <div className="system-job-status__tool-list">
          {snapshot.entries.map((entry) => (
            <ToolRegistryRow entry={entry} key={entry.entry_id} />
          ))}
        </div>
      )}
    </div>
  );
}

function ToolRegistryRow({
  entry,
}: Readonly<{ entry: YichenCapabilityRegistryEntry }>) {
  const detail =
    entry.tool_package_ids.length === 0
      ? "界面能力"
      : `${entry.tool_package_ids.length} 个工具包`;
  return (
    <article data-availability={entry.availability}>
      <span>
        <strong>{entry.display_name}</strong>
        <small>{entry.source_id}</small>
      </span>
      <small>{capabilityKindLabel(entry.kind)}</small>
      <small>{detail}</small>
      <em>{capabilityAvailabilityLabel(entry.availability)}</em>
    </article>
  );
}

function NotificationList({
  notifications,
}: Readonly<{ notifications: ReadonlyArray<SystemNotification> }>) {
  if (notifications.length === 0) {
    return <p className="system-job-status__empty">暂无通知</p>;
  }
  return (
    <div className="system-job-status__notifications" role="tabpanel">
      {notifications.map((notification) => (
        <article key={notification.id} data-level={notification.level}>
          {notification.level === "success" ? (
            <CheckCircle2 size={16} aria-hidden="true" />
          ) : notification.level === "warning" ||
            notification.level === "error" ? (
            <TriangleAlert size={16} aria-hidden="true" />
          ) : (
            <Bell size={16} aria-hidden="true" />
          )}
          <span>
            <strong>{notification.source}</strong>
            <small>
              {formatNotificationTime(notification.createdAtUnixMs)}
            </small>
          </span>
          <p>{notification.message}</p>
          {notification.dismissal === "acknowledge" &&
          notification.acknowledgedAtUnixMs === null ? (
            <button
              {...effectAttributes("press_feedback")}
              type="button"
              className="system-job-status__notification-acknowledge"
              onClick={() => void acknowledgeNotification(notification.id)}
            >
              <CheckCircle2 size={15} aria-hidden="true" />
              确认
            </button>
          ) : notification.dismissal === "acknowledge" ? (
            <small className="system-job-status__notification-state">
              已确认
            </small>
          ) : null}
        </article>
      ))}
    </div>
  );
}

function notificationNeedsAttention(item: SystemNotification): boolean {
  return item.dismissal === "acknowledge" && item.acknowledgedAtUnixMs === null;
}

function beichenActivityLabel(status: BeichenLlmRoleStatus | null): string {
  if (status === null) return "等待刷新";
  if (status.activity.state === "running") return "正在处理";
  if (status.activity.state === "failed") return "最近失败";
  return status.runtime.status === "ready" ? "空闲" : status.runtime.status;
}

function defaultRouteStateLabel(state: string): string {
  if (state === "ready") return "已就绪";
  if (state === "disabled") return "已停用";
  if (state === "unconfigured") return "未配置";
  if (state === "unknown") return "等待刷新";
  return "暂不可用";
}

function capabilityKindLabel(kind: string): string {
  if (kind === "module") return "模块";
  return "组件";
}

function capabilitySourceStateLabel(state: string): string {
  if (state === "fresh") return "已更新";
  if (state === "stale") return "沿用快照";
  if (state === "unavailable") return "不可用";
  return "未读取";
}

function capabilityAvailabilityLabel(state: string): string {
  if (state === "available") return "可用";
  if (state === "disabled") return "已停用";
  return "不可用";
}

function formatPercent(value: number): string {
  return `${Math.max(0, value).toFixed(1)}%`;
}

function formatBytes(value: number): string {
  const gib = value / 1_073_741_824;
  return gib >= 1
    ? `${gib.toFixed(gib < 10 ? 1 : 0)} GB`
    : `${Math.round(value / 1_048_576)} MB`;
}

function formatNotificationTime(value: number): string {
  return new Intl.DateTimeFormat("zh-CN", {
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  }).format(value);
}

function formatRefreshTime(value: number): string {
  return new Intl.DateTimeFormat("zh-CN", {
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    hour12: false,
  }).format(value);
}
