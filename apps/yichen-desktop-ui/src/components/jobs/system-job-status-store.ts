import type {
  LlmWorkbenchDefaultRouteSnapshot,
  StandardTaskAction,
  StandardTaskListResult,
  StandardTaskProjection,
  StandardTaskReference,
  SystemActivitySnapshot,
  SystemResourceSnapshot,
  YichenCapabilityRegistrySnapshot,
} from "../../../../../.tmp/yichen-contracts/index.js";
import type {
  BeichenLlmRoleStatus,
  beichenRuntime,
} from "../../platform/beichen-runtime.js";
import type { capabilityRegistryRuntime } from "../../platform/capability-registry-runtime.js";
import { DesktopRuntimeError } from "../../platform/ipc-client.js";
import { jobRuntime } from "../../platform/job-runtime.js";
import {
  createLocalStandardTaskRuntime,
  type LocalStandardTaskRuntimePort,
  standardTaskControlKey,
  standardTaskReference,
  standardTaskViewKey,
} from "../../platform/standard-task-runtime.js";

const MIN_AUTO_REFRESH_SECONDS = 5;
const MAX_AUTO_REFRESH_SECONDS = 3_600;
const DEFAULT_AUTO_REFRESH_SECONDS = 30;
const SOURCE_WAIT_BUDGET_MS = 5_000;
const DEFERRED_DELAYS_MS = [200, 600, 1_200] as const;

export const systemStatusSourceLabels = {
  jobs: "系统作业",
  resources: "系统资源",
  beichen: "北辰中枢",
  "workbench-default-route": "对话工作台默认模型",
  "capability-registry": "工具注册表",
  activity: "任务活动",
} as const;

export type SystemStatusSource = keyof typeof systemStatusSourceLabels;
export type SystemStatusReadState = Readonly<{
  phase: "unread" | "reading" | "fresh" | "deferred" | "failed";
  updatedAtUnixMs: number | null;
  errorCode: string | null;
}>;

const deferredReadCodes = new Set([
  "system_job_status.identity_busy",
  "system_job_status.mode_busy",
  "system_job_status.jobs_busy",
  "system_job_status.jobs_timeout",
  "system_job_status.resources_busy",
  "system_job_status.capability_registry_busy",
  "system_job_status.beichen_busy",
  "system_job_status.beichen_timeout",
  "system_job_status.workbench_busy",
  "system_job_status.workbench_timeout",
  "beichen.llm_role_status_busy",
  "system_activity.beichen_profile_busy",
  "system_activity.beichen_queue_busy",
  "system_activity.workbench_busy",
  "system_activity.workbench_timeout",
  "system_job_status.task_filter_changed",
]);

const readFailureReasons: Readonly<Record<string, string>> = {
  "identity.authentication_required": "请先登录",
  "identity.session_changed": "登录或工作区已切换",
  "identity.session_unavailable": "登录状态不可用",
  "system_job_status.identity_changed": "登录或工作区已切换",
  "llm.workbench.identity_changed": "工作台身份已切换",
  "llm.workbench.runtime_unavailable": "工作台尚未运行",
  "llm.workbench.not_ready": "工作台尚未就绪",
  "llm.workbench.state_unavailable": "工作台运行状态不可用",
  "system_job_status.workbench_route_unavailable": "默认模型数据无效",
  "system_job_status.workbench_worker_failed": "工作台观测过程异常",
  "system_job_status.beichen_worker_failed": "读取北辰中枢（AI）状态时出错",
  "system_job_status.jobs_unavailable": "作业存储不可用",
  "job.not_initialized": "作业存储尚未初始化",
  "job.storage_unavailable": "作业存储不可用",
  "job.storage_integrity_failed": "作业数据完整性检查失败",
  "system.resources_unavailable": "系统资源采集不可用",
  "capability.registry_state_unavailable": "工具注册表存储不可用",
  "system_activity.worker_failed": "任务活动采集过程异常",
  "beichen.not_running": "北辰中枢（AI）尚未运行",
  "beichen.not_ready": "北辰中枢（AI）尚未就绪",
  "beichen.identity_owner_mismatch": "北辰中枢（AI）档案所属身份已切换",
  "beichen.llm_role_status_unavailable": "暂时无法查看北辰中枢（AI）的状态",
  "beichen.personal_mode_required": "当前运行模式未启用北辰中枢",
  "runtime.mode_state_unavailable": "运行模式状态不可用",
  "beichen.state_unavailable": "北辰中枢（AI）运行状态不可用",
  "beichen.response_invalid": "北辰中枢（AI）返回的状态数据无效",
  "beichen.request_failed": "北辰中枢（AI）拒绝了状态读取",
  "beichen.profile_unavailable": "北辰中枢（AI）档案不可用",
  "standard_task.owner_unavailable": "任务来源暂不可用",
  "standard_task.source_changed": "任务来源已切换",
  "standard_task.local_owner_surface_required": "当前不是本机任务管理入口",
};

export function isDeferredSystemStatusCode(code: string): boolean {
  return deferredReadCodes.has(code);
}

function safeReadErrorCode(code: string | null): string | null {
  return code !== null && Object.hasOwn(readFailureReasons, code) ? code : null;
}

function readFailureReason(code: string | null): string {
  const known = safeReadErrorCode(code);
  return known === null ? "" : `：${readFailureReasons[known]}`;
}

export type SystemJobStatusSnapshot = Readonly<{
  tasks: StandardTaskListResult | null;
  taskProviderFilter: string | null;
  localTaskSourceAvailable: boolean;
  resources: SystemResourceSnapshot | null;
  beichen: BeichenLlmRoleStatus | null;
  workbenchDefaultRoute: LlmWorkbenchDefaultRouteSnapshot | null;
  capabilityRegistry: YichenCapabilityRegistrySnapshot | null;
  activity: SystemActivitySnapshot | null;
  loading: boolean;
  errors: ReadonlyArray<string>;
  autoRefresh: boolean;
  autoRefreshSeconds: number;
  refreshedAtUnixMs: number | null;
  reads: Readonly<Record<SystemStatusSource, SystemStatusReadState>>;
}>;

export type SystemJobStatusRuntimePort = Readonly<{
  tasks: LocalStandardTaskRuntimePort | null;
  systemResources: typeof jobRuntime.systemResources;
  workbenchDefaultRoute: typeof jobRuntime.workbenchDefaultRoute;
  beichenRoleStatus: typeof beichenRuntime.llmRoleStatus;
  capabilityRegistrySnapshot: typeof capabilityRegistryRuntime.snapshot;
  activitySnapshot: typeof jobRuntime.activitySnapshot;
}>;

export type SystemJobStatusScheduler = Readonly<{
  now: () => number;
  setInterval: (callback: () => void, delayMs: number) => number;
  clearInterval: (timerId: number) => void;
  setTimeout: (callback: () => void, delayMs: number) => number;
  clearTimeout: (timerId: number) => void;
}>;

const initialSnapshot = (): SystemJobStatusSnapshot => ({
  tasks: null,
  taskProviderFilter: null,
  localTaskSourceAvailable: false,
  resources: null,
  beichen: null,
  workbenchDefaultRoute: null,
  capabilityRegistry: null,
  activity: null,
  loading: true,
  errors: [],
  autoRefresh: false,
  autoRefreshSeconds: DEFAULT_AUTO_REFRESH_SECONDS,
  refreshedAtUnixMs: null,
  reads: Object.fromEntries(
    Object.keys(systemStatusSourceLabels).map((source) => [
      source,
      { phase: "unread", updatedAtUnixMs: null, errorCode: null },
    ]),
  ) as Record<SystemStatusSource, SystemStatusReadState>,
});

const defaultRuntime: SystemJobStatusRuntimePort = {
  tasks: null,
  systemResources: jobRuntime.observeResources,
  workbenchDefaultRoute: jobRuntime.workbenchDefaultRoute,
  beichenRoleStatus: jobRuntime.observeBeichen,
  capabilityRegistrySnapshot: jobRuntime.observeCapabilityRegistry,
  activitySnapshot: jobRuntime.activitySnapshot,
};

const defaultScheduler: SystemJobStatusScheduler = {
  now: () => Date.now(),
  setInterval: (callback, delayMs) => window.setInterval(callback, delayMs),
  clearInterval: (timerId) => window.clearInterval(timerId),
  setTimeout: (callback, delayMs) => window.setTimeout(callback, delayMs),
  clearTimeout: (timerId) => window.clearTimeout(timerId),
};

export function createSystemJobStatusCoordinator(
  runtime: SystemJobStatusRuntimePort = defaultRuntime,
  scheduler: SystemJobStatusScheduler = defaultScheduler,
  onIdle: () => void = () => undefined,
  controlSourceNamespace = "local-task-runtime",
) {
  let snapshot = {
    ...initialSnapshot(),
    localTaskSourceAvailable: runtime.tasks !== null,
  };
  let subscribers = 0;
  let generation = 0;
  let taskFilterEpoch = 0;
  let pendingTaskFilterRead = false;
  let timerId: number | null = null;
  let inFlight: Promise<void> | null = null;
  const sourceFlights = new Map<string, Promise<unknown>>();
  const listeners = new Set<() => void>();
  const cancelWaiters = new Set<() => void>();
  let controlsInFlight = 0;

  const emit = () => {
    for (const listener of listeners) listener();
  };

  const clearTimer = () => {
    if (timerId === null) return;
    scheduler.clearInterval(timerId);
    timerId = null;
  };

  const syncTimer = () => {
    clearTimer();
    if (!snapshot.autoRefresh || subscribers === 0) return;
    timerId = scheduler.setInterval(
      () => void refresh(),
      snapshot.autoRefreshSeconds * 1_000,
    );
  };

  const refresh = (tasksOnly = false): Promise<void> => {
    if (inFlight !== null) return inFlight;
    if (subscribers === 0) return Promise.resolve();
    pendingTaskFilterRead = false;
    const refreshGeneration = generation;
    snapshot = { ...snapshot, loading: true, errors: [] };
    emit();
    const current = () => refreshGeneration === generation && subscribers > 0;

    const readState = (
      source: SystemStatusSource,
      phase: SystemStatusReadState["phase"],
      errorCode: string | null = null,
      updatedAtUnixMs = snapshot.reads[source].updatedAtUnixMs,
    ) => {
      if (!current()) return;
      snapshot = {
        ...snapshot,
        reads: {
          ...snapshot.reads,
          [source]: { phase, errorCode, updatedAtUnixMs },
        },
      };
      emit();
    };

    const delay = (delayMs: number) =>
      new Promise<boolean>((resolve) => {
        const finish = (active: boolean) => {
          scheduler.clearTimeout(timer);
          cancelWaiters.delete(cancel);
          resolve(active && current());
        };
        const cancel = () => finish(false);
        const timer = scheduler.setTimeout(() => finish(true), delayMs);
        cancelWaiters.add(cancel);
      });

    const waitForSource = <T>(promise: Promise<T>) =>
      new Promise<
        | { kind: "value"; value: T }
        | { kind: "error"; error: unknown }
        | { kind: "pending" }
        | { kind: "cancelled" }
      >((resolve) => {
        let settled = false;
        const finish = (
          result:
            | { kind: "value"; value: T }
            | { kind: "error"; error: unknown }
            | { kind: "pending" }
            | { kind: "cancelled" },
        ) => {
          if (settled) return;
          settled = true;
          scheduler.clearTimeout(timer);
          cancelWaiters.delete(cancel);
          resolve(result);
        };
        const cancel = () => finish({ kind: "cancelled" });
        const timer = scheduler.setTimeout(
          () => finish({ kind: "pending" }),
          SOURCE_WAIT_BUDGET_MS,
        );
        cancelWaiters.add(cancel);
        promise.then(
          (value) => finish({ kind: "value", value }),
          (error: unknown) => finish({ kind: "error", error }),
        );
      });

    const settle = async <T>(
      source: SystemStatusSource,
      operation: () => Promise<T>,
      apply: (value: T) => void,
      errorMessage: string,
      onFailure: () => void = () => undefined,
      partialReadCode: (value: T) => string | null = () => null,
    ) => {
      for (
        let attempt = 0;
        attempt <= DEFERRED_DELAYS_MS.length;
        attempt += 1
      ) {
        if (!current()) return;
        if (controlsInFlight > 0) {
          readState(source, "deferred", "system_job_status.business_busy");
          if (attempt === DEFERRED_DELAYS_MS.length) return;
          if (!(await delay(DEFERRED_DELAYS_MS[attempt] ?? 1_200))) return;
          continue;
        }
        readState(source, "reading");
        const flight = sourceSingleflight(
          sourceFlights,
          source,
          operation,
          () => {
            if (
              subscribers === 0 &&
              sourceFlights.size === 0 &&
              controlsInFlight === 0
            )
              onIdle();
          },
        );
        const result = await waitForSource(flight);
        if (!current() || result.kind === "cancelled") return;
        if (result.kind === "pending") {
          // The native promise retains its singleflight slot. Do not duplicate,
          // cancel, or apply its late projection after this observation window.
          readState(source, "deferred", "system_job_status.read_pending");
          return;
        }
        const errorCode =
          result.kind === "value"
            ? partialReadCode(result.value)
            : result.error instanceof DesktopRuntimeError
              ? result.error.code
              : null;
        if (result.kind === "value") {
          apply(result.value);
          readState(
            source,
            errorCode === null ? "fresh" : "deferred",
            errorCode,
            errorCode === "system_job_status.task_filter_changed"
              ? snapshot.reads[source].updatedAtUnixMs
              : scheduler.now(),
          );
          if (errorCode === null) return;
        }
        if (errorCode !== null && deferredReadCodes.has(errorCode)) {
          readState(source, "deferred", errorCode);
          if (attempt === DEFERRED_DELAYS_MS.length) return;
          if (!(await delay(DEFERRED_DELAYS_MS[attempt] ?? 1_200))) return;
          continue;
        }
        onFailure();
        readState(source, "failed", safeReadErrorCode(errorCode));
        snapshot = {
          ...snapshot,
          errors: [
            ...snapshot.errors,
            `${errorMessage}${readFailureReason(errorCode)}`,
          ],
        };
        emit();
        return;
      }
    };
    const pending = Promise.allSettled([
      ...(runtime.tasks === null
        ? []
        : [
            settle(
              "jobs",
              async () => {
                const providerId = snapshot.taskProviderFilter;
                try {
                  return {
                    providerId,
                    page: await runtime.tasks!.list({
                      schema_version: 1,
                      provider_id: providerId,
                      type_id: null,
                      limit: 200,
                    }),
                  };
                } catch (error) {
                  if (providerId !== snapshot.taskProviderFilter) {
                    throw new DesktopRuntimeError(
                      "system_job_status.task_filter_changed",
                      "",
                    );
                  }
                  throw error;
                }
              },
              (value) => {
                if (value.providerId === snapshot.taskProviderFilter) {
                  pendingTaskFilterRead = false;
                  snapshot = { ...snapshot, tasks: value.page };
                }
              },
              "系统任务读取失败",
              () => {
                pendingTaskFilterRead = false;
                snapshot = { ...snapshot, tasks: null };
              },
              (value) =>
                value.providerId === snapshot.taskProviderFilter
                  ? null
                  : "system_job_status.task_filter_changed",
            ),
          ]),
      ...(tasksOnly
        ? []
        : [
            settle(
              "resources",
              () => runtime.systemResources(),
              (value) => {
                snapshot = { ...snapshot, resources: value };
              },
              "系统资源读取失败",
            ),
            settle(
              "beichen",
              () => runtime.beichenRoleStatus(),
              (value) => {
                snapshot = { ...snapshot, beichen: value };
              },
              "北辰中枢状态读取失败",
            ),
            settle(
              "workbench-default-route",
              () => runtime.workbenchDefaultRoute(),
              (value) => {
                snapshot = { ...snapshot, workbenchDefaultRoute: value };
              },
              "对话工作台默认服务连接读取失败",
            ),
            settle(
              "capability-registry",
              () => runtime.capabilityRegistrySnapshot({}),
              (value) => {
                snapshot = { ...snapshot, capabilityRegistry: value };
              },
              "工具注册表读取失败",
            ),
            settle(
              "activity",
              () => runtime.activitySnapshot(),
              (value) => {
                snapshot = { ...snapshot, activity: value };
              },
              "任务活动读取失败，请重试刷新",
              () => {
                snapshot = { ...snapshot, activity: null };
              },
              (value) =>
                value.errors.find((error) => deferredReadCodes.has(error.code))
                  ?.code ?? null,
            ),
          ]),
    ]).then(() => {
      if (!current()) return;
      snapshot = {
        ...snapshot,
        loading: false,
        refreshedAtUnixMs: scheduler.now(),
      };
      emit();
    });
    const tracked = pending.finally(() => {
      if (inFlight === tracked) {
        inFlight = null;
        if (pendingTaskFilterRead && subscribers > 0) void refresh(true);
      }
    });
    inFlight = tracked;
    return tracked;
  };

  return {
    getSnapshot: () => snapshot,
    subscribe(listener: () => void) {
      listeners.add(listener);
      subscribers += 1;
      if (subscribers === 1) {
        generation += 1;
        void refresh();
        syncTimer();
      }
      let active = true;
      return () => {
        if (!active) return;
        active = false;
        listeners.delete(listener);
        subscribers -= 1;
        if (subscribers === 0) {
          generation += 1;
          clearTimer();
          for (const cancel of [...cancelWaiters]) cancel();
          // Native work cannot be cancelled safely. Keep each source promise so a
          // quick reopen reuses it instead of launching a duplicate request.
          inFlight = null;
          snapshot = {
            ...initialSnapshot(),
            localTaskSourceAvailable: runtime.tasks !== null,
            taskProviderFilter: snapshot.taskProviderFilter,
            autoRefresh: snapshot.autoRefresh,
            autoRefreshSeconds: snapshot.autoRefreshSeconds,
          };
          if (sourceFlights.size === 0 && controlsInFlight === 0) onIdle();
        }
      };
    },
    refresh,
    setAutoRefresh(enabled: boolean) {
      if (snapshot.autoRefresh === enabled) return;
      snapshot = { ...snapshot, autoRefresh: enabled };
      syncTimer();
      emit();
    },
    setAutoRefreshSeconds(seconds: number) {
      const value = clampRefreshSeconds(seconds);
      if (snapshot.autoRefreshSeconds === value) return;
      snapshot = { ...snapshot, autoRefreshSeconds: value };
      syncTimer();
      emit();
    },
    setTaskProviderFilter(providerId: string | null) {
      if (snapshot.taskProviderFilter === providerId) return;
      taskFilterEpoch += 1;
      pendingTaskFilterRead = true;
      snapshot = {
        ...snapshot,
        tasks: null,
        taskProviderFilter: providerId,
        reads: {
          ...snapshot.reads,
          jobs: { phase: "unread", errorCode: null, updatedAtUnixMs: null },
        },
      };
      emit();
      void refresh(true);
    },
    getTask(reference: StandardTaskReference): Promise<StandardTaskProjection> {
      if (runtime.tasks === null)
        return Promise.reject(
          new DesktopRuntimeError(
            "standard_task.local_owner_surface_required",
            "",
          ),
        );
      return sourceSingleflight(
        sourceFlights,
        `task-detail:${standardTaskViewKey(reference)}`,
        () => runtime.tasks!.get(reference),
        () => {
          if (
            subscribers === 0 &&
            sourceFlights.size === 0 &&
            controlsInFlight === 0
          )
            onIdle();
        },
      );
    },
    getTaskReport(reference: StandardTaskReference): Promise<unknown> {
      if (runtime.tasks === null)
        return Promise.reject(
          new DesktopRuntimeError(
            "standard_task.local_owner_surface_required",
            "",
          ),
        );
      return sourceSingleflight(
        sourceFlights,
        `task-report:${standardTaskViewKey(reference)}`,
        () => runtime.tasks!.report(reference),
        () => {
          if (
            subscribers === 0 &&
            sourceFlights.size === 0 &&
            controlsInFlight === 0
          )
            onIdle();
        },
      );
    },
    controlTask(
      task: StandardTaskProjection,
      action: StandardTaskAction,
    ): Promise<StandardTaskProjection> {
      const taskRuntime = runtime.tasks;
      if (taskRuntime === null)
        return Promise.reject(
          new DesktopRuntimeError(
            "standard_task.local_owner_surface_required",
            "",
          ),
        );
      if (subscribers === 0)
        return Promise.reject(
          new DesktopRuntimeError("standard_task.intent_view_detached", ""),
        );
      const reference = standardTaskReference(task);
      const flightKey = `task-control:${JSON.stringify([standardTaskViewKey(reference), task.revision, action])}`;
      const existing = sourceFlights.get(flightKey) as
        | Promise<StandardTaskProjection>
        | undefined;
      if (existing !== undefined) return existing;
      const intentGeneration = generation;
      const intentFilterEpoch = taskFilterEpoch;
      controlsInFlight += 1;
      return sourceSingleflight(
        sourceFlights,
        flightKey,
        async () => {
          try {
            const callerKey = await standardTaskControlKey(
              controlSourceNamespace,
              reference,
              task.revision,
              action,
            );
            if (
              generation !== intentGeneration ||
              taskFilterEpoch !== intentFilterEpoch ||
              subscribers === 0
            ) {
              throw new DesktopRuntimeError(
                "standard_task.intent_view_detached",
                "",
              );
            }
            return await taskRuntime.control({
              reference,
              expected_revision: task.revision,
              caller_idempotency_key: callerKey,
              action,
            });
          } finally {
            controlsInFlight -= 1;
            void refresh();
          }
        },
        () => {
          if (
            subscribers === 0 &&
            sourceFlights.size === 0 &&
            controlsInFlight === 0
          )
            onIdle();
        },
      );
    },
    reportError(message: string) {
      if (snapshot.errors.includes(message)) return;
      snapshot = { ...snapshot, errors: [...snapshot.errors, message] };
      emit();
    },
  };
}

function sourceSingleflight<T>(
  flights: Map<string, Promise<unknown>>,
  source: string,
  operation: () => Promise<T>,
  onSettled: () => void,
): Promise<T> {
  const existing = flights.get(source) as Promise<T> | undefined;
  if (existing !== undefined) return existing;
  let tracked: Promise<T>;
  tracked = Promise.resolve()
    .then(operation)
    .finally(() => {
      if (flights.get(source) === tracked) flights.delete(source);
      onSettled();
    });
  flights.set(source, tracked);
  return tracked;
}

export type SystemJobStatusCoordinator = ReturnType<
  typeof createSystemJobStatusCoordinator
>;

export function createSystemJobStatusCoordinatorRegistry(
  runtimeForScope: (
    runtimeScope: string,
    localWorkspaceId: string | null,
  ) => SystemJobStatusRuntimePort = (_, workspaceId) => ({
    ...defaultRuntime,
    tasks:
      workspaceId === null ? null : createLocalStandardTaskRuntime(workspaceId),
  }),
  scheduler: SystemJobStatusScheduler = defaultScheduler,
) {
  const coordinators = new Map<string, SystemJobStatusCoordinator>();
  return {
    forScope(
      runtimeScope: string,
      localWorkspaceId: string | null = null,
      localTaskOwnerScope = runtimeScope,
    ): SystemJobStatusCoordinator {
      const sourceKey = JSON.stringify([
        runtimeScope,
        localWorkspaceId,
        localTaskOwnerScope,
      ]);
      const existing = coordinators.get(sourceKey);
      if (existing !== undefined) return existing;
      let coordinator: SystemJobStatusCoordinator;
      coordinator = createSystemJobStatusCoordinator(
        runtimeForScope(runtimeScope, localWorkspaceId),
        scheduler,
        () => {
          if (coordinators.get(sourceKey) === coordinator) {
            coordinators.delete(sourceKey);
          }
        },
        JSON.stringify([localTaskOwnerScope, localWorkspaceId]),
      );
      coordinators.set(sourceKey, coordinator);
      return coordinator;
    },
  };
}

export function clampRefreshSeconds(value: number): number {
  if (!Number.isFinite(value)) return DEFAULT_AUTO_REFRESH_SECONDS;
  return Math.min(
    MAX_AUTO_REFRESH_SECONDS,
    Math.max(MIN_AUTO_REFRESH_SECONDS, Math.round(value)),
  );
}

const systemJobStatusCoordinators = createSystemJobStatusCoordinatorRegistry();

export function systemJobStatusCoordinatorFor(
  runtimeScope: string,
  localWorkspaceId: string | null = null,
  localTaskOwnerScope = runtimeScope,
): SystemJobStatusCoordinator {
  return systemJobStatusCoordinators.forScope(
    runtimeScope,
    localWorkspaceId,
    localTaskOwnerScope,
  );
}
