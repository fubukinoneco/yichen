import assert from "node:assert/strict";
import test from "node:test";
import type {
  StandardTaskControlRequest,
  StandardTaskListResult,
  StandardTaskProjection,
} from "../../../.tmp/yichen-contracts/index.js";

import type {
  SystemJobStatusRuntimePort,
  SystemJobStatusScheduler,
} from "../src/components/jobs/system-job-status-store.js";
import {
  createSystemJobStatusCoordinator,
  createSystemJobStatusCoordinatorRegistry,
} from "../src/components/jobs/system-job-status-store.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import {
  standardTaskReference,
  type LocalStandardTaskRuntimePort,
} from "../src/platform/standard-task-runtime.js";
import { idleSystemActivity } from "./system-activity-fixture.js";

test("system job status subscribers share one refresh and one automatic timer", async () => {
  const calls = {
    list: 0,
    resources: 0,
    beichen: 0,
    route: 0,
    registrySnapshot: 0,
    activity: 0,
  };
  const runtime: SystemJobStatusRuntimePort = {
    activitySnapshot: async () => {
      calls.activity += 1;
      return idleSystemActivity();
    },
    tasks: taskRuntime({
      list: async () => {
        calls.list += 1;
        return taskPage();
      },
    }),
    systemResources: async () => {
      calls.resources += 1;
      return {
        cpu_usage_milli_percent: 12_500,
        memory_used_bytes: 8,
        memory_total_bytes: 16,
        gpu_memory: null,
        application_resources: {
          process_count: 3,
          cpu_usage_milli_percent: 1_000,
          resident_memory_bytes: 2,
          gpu_memory_used_bytes: null,
        },
        sampled_at_unix_ms: 10,
      };
    },
    beichenRoleStatus: async () => {
      calls.beichen += 1;
      return beichenStatus();
    },
    workbenchDefaultRoute: async () => {
      calls.route += 1;
      return {
        channel_id: "openai",
        model_id: "primary",
        availability: "ready",
      };
    },
    capabilityRegistrySnapshot: async () => {
      calls.registrySnapshot += 1;
      return capabilityRegistrySnapshot(false);
    },
  };
  const timers = new Map<number, () => void>();
  let nextTimerId = 1;
  const scheduler: SystemJobStatusScheduler = {
    now: () => 100,
    setInterval(callback) {
      const timerId = nextTimerId;
      nextTimerId += 1;
      timers.set(timerId, callback);
      return timerId;
    },
    clearInterval(timerId) {
      timers.delete(timerId);
    },
    setTimeout: (callback, delayMs) => Number(setTimeout(callback, delayMs)),
    clearTimeout: (timerId) => clearTimeout(timerId),
  };
  const coordinator = createSystemJobStatusCoordinator(runtime, scheduler);
  const unsubscribeSidebar = coordinator.subscribe(() => undefined);
  const unsubscribeFull = coordinator.subscribe(() => undefined);
  await coordinator.refresh();

  assert.deepEqual(calls, {
    list: 1,
    resources: 1,
    beichen: 1,
    route: 1,
    registrySnapshot: 1,
    activity: 1,
  });
  assert.equal(coordinator.getSnapshot().refreshedAtUnixMs, 100);

  coordinator.setAutoRefresh(true);
  assert.equal(timers.size, 1);
  timers.values().next().value?.();
  await coordinator.refresh();
  assert.equal(calls.list, 2);
  assert.equal(calls.registrySnapshot, 2);
  assert.equal(calls.activity, 2);
  assert.equal(timers.size, 1);

  unsubscribeFull();
  assert.equal(timers.size, 1);
  unsubscribeSidebar();
  assert.equal(timers.size, 0);
  assert.equal(coordinator.getSnapshot().resources, null);
});

test("system job status publishes fast sources while one source remains pending", async () => {
  const route = deferred<{
    channel_id: string;
    model_id: string;
    availability: "ready";
  }>();
  let routeCalls = 0;
  const runtime: SystemJobStatusRuntimePort = {
    activitySnapshot: async () => idleSystemActivity(),
    tasks: taskRuntime(),
    systemResources: async () => resourceSnapshot(),
    beichenRoleStatus: async () => beichenStatus(),
    workbenchDefaultRoute: () => {
      routeCalls += 1;
      return route.promise;
    },
    capabilityRegistrySnapshot: async () => capabilityRegistrySnapshot(false),
  };
  const coordinator = createSystemJobStatusCoordinator(
    runtime,
    inertScheduler(),
  );
  const unsubscribeFirst = coordinator.subscribe(() => undefined);
  const firstRefresh = coordinator.refresh();

  await nextTask();
  assert.equal(coordinator.getSnapshot().resources?.memory_total_bytes, 16);
  assert.equal(coordinator.getSnapshot().loading, true);
  assert.equal(coordinator.getSnapshot().refreshedAtUnixMs, null);
  assert.equal(coordinator.getSnapshot().activity?.beichen_active_requests, 0);
  assert.equal(routeCalls, 1);

  unsubscribeFirst();
  const unsubscribeSecond = coordinator.subscribe(() => undefined);
  const reopenedRefresh = coordinator.refresh();
  await nextTask();
  assert.equal(
    routeCalls,
    1,
    "a native request that outlives the first subscriber must be reused",
  );

  route.resolve({
    channel_id: "workbench-v2",
    model_id: "primary",
    availability: "ready",
  });
  await Promise.all([firstRefresh, reopenedRefresh]);
  assert.equal(
    coordinator.getSnapshot().workbenchDefaultRoute?.model_id,
    "primary",
  );
  assert.equal(coordinator.getSnapshot().loading, false);
  assert.equal(coordinator.getSnapshot().refreshedAtUnixMs, 100);
  unsubscribeSecond();
});

test("system job status native flights stay isolated by authenticated runtime session", async () => {
  const firstRegistry =
    deferred<ReturnType<typeof capabilityRegistrySnapshot>>();
  let secondRegistryCalls = 0;
  const registry = createSystemJobStatusCoordinatorRegistry(
    (identityScope) => ({
      activitySnapshot: async () => idleSystemActivity(),
      tasks: taskRuntime(),
      systemResources: async () => resourceSnapshot(),
      beichenRoleStatus: async () => beichenStatus(),
      workbenchDefaultRoute: async () => ({
        channel_id: "openai",
        model_id: "primary",
        availability: "ready",
      }),
      capabilityRegistrySnapshot:
        identityScope === "session-a"
          ? () => firstRegistry.promise
          : async () => {
              secondRegistryCalls += 1;
              return capabilityRegistrySnapshot(true);
            },
    }),
    inertScheduler(),
  );
  const first = registry.forScope("session-a");
  const unsubscribeFirst = first.subscribe(() => undefined);
  const firstRefresh = first.refresh();
  await nextTask();
  unsubscribeFirst();

  assert.equal(
    registry.forScope("session-a"),
    first,
    "the same login session may reuse a request that survives a quick reopen",
  );
  const second = registry.forScope("session-b");
  const unsubscribeSecond = second.subscribe(() => undefined);
  await second.refresh();
  assert.equal(secondRegistryCalls, 1);
  assert.equal(second.getSnapshot().capabilityRegistry?.generation, 1);

  firstRegistry.resolve(capabilityRegistrySnapshot(false));
  await firstRefresh;
  assert.equal(
    second.getSnapshot().capabilityRegistry?.generation,
    1,
    "an earlier login result must never land in the current session snapshot",
  );
  unsubscribeSecond();
});

test("a failed activity read removes the old task snapshot instead of reporting stale idle", async () => {
  let failActivity = false;
  const coordinator = createSystemJobStatusCoordinator(
    {
      activitySnapshot: async () => {
        if (failActivity) throw new Error("busy");
        return idleSystemActivity();
      },
      tasks: taskRuntime(),
      systemResources: async () => resourceSnapshot(),
      beichenRoleStatus: async () => beichenStatus(),
      workbenchDefaultRoute: async () => ({
        channel_id: null,
        model_id: null,
        availability: "unconfigured",
      }),
      capabilityRegistrySnapshot: async () => capabilityRegistrySnapshot(true),
    },
    inertScheduler(),
  );
  const unsubscribe = coordinator.subscribe(() => undefined);
  await coordinator.refresh();
  assert.notEqual(coordinator.getSnapshot().activity, null);
  failActivity = true;
  await coordinator.refresh();
  assert.equal(coordinator.getSnapshot().activity, null);
  assert.match(coordinator.getSnapshot().errors.join("；"), /任务活动读取失败/);
  assert.notEqual(coordinator.getSnapshot().resources, null);
  unsubscribe();
});

test("the real coordinator defers only the shared-lock source and recovers with auto refresh off", async () => {
  const scheduler = manualScheduler();
  const firstRoute = deferred<{
    channel_id: string;
    model_id: string;
    availability: "ready";
  }>();
  let held = false;
  let activityCalls = 0;
  let listCalls = 0;
  const coordinator = createSystemJobStatusCoordinator(
    {
      ...simpleRuntime(),
      tasks: taskRuntime({
        list: async () => {
          listCalls += 1;
          return taskPage();
        },
      }),
      workbenchDefaultRoute: () => {
        held = true;
        return firstRoute.promise.finally(() => {
          held = false;
        });
      },
      activitySnapshot: async () => {
        activityCalls += 1;
        if (!held) return idleSystemActivity();
        const unavailable = idleSystemActivity();
        unavailable.workbench_running = null;
        unavailable.workbench_tasks = null;
        unavailable.errors = [
          { source: "llm_workbench", code: "system_activity.workbench_busy" },
        ];
        return unavailable;
      },
    },
    scheduler,
  );
  const unsubscribe = coordinator.subscribe(() => undefined);
  const refreshed = coordinator.refresh();
  await nextTask();
  assert.equal(coordinator.getSnapshot().autoRefresh, false);
  assert.equal(coordinator.getSnapshot().reads.activity.phase, "deferred");
  assert.equal(
    coordinator.getSnapshot().activity?.workbench_tasks,
    null,
    "busy is unknown, not zero work",
  );
  assert.equal(coordinator.getSnapshot().reads.resources.phase, "fresh");
  firstRoute.resolve({
    channel_id: "workbench-v2",
    model_id: "primary",
    availability: "ready",
  });
  await nextTask();
  scheduler.advance(200);
  await refreshed;
  assert.equal(activityCalls, 2);
  assert.equal(
    listCalls,
    1,
    "a deferred read must not restart successful sources",
  );
  assert.equal(coordinator.getSnapshot().reads.activity.phase, "fresh");
  assert.equal(coordinator.getSnapshot().activity?.errors.length, 0);
  assert.deepEqual(coordinator.getSnapshot().errors, []);
  assert.equal(
    scheduler.pendingTimeouts(),
    0,
    "recovery must not leave an idle poller",
  );
  unsubscribe();
});

test("all six sources get a finite deferred budget, keep honest old snapshots, and do not echo raw errors", async () => {
  const scheduler = manualScheduler();
  let mode: "ready" | "busy" | "invalid" = "ready";
  const calls: Record<string, number> = {};
  const read = async <T>(
    source: string,
    value: T,
    busyCode: string,
  ): Promise<T> => {
    calls[source] = (calls[source] ?? 0) + 1;
    if (mode === "busy")
      throw new DesktopRuntimeError(busyCode, "0".repeat(32));
    if (mode === "invalid")
      throw new DesktopRuntimeError("private.token-value", "0".repeat(32));
    return value;
  };
  const coordinator = createSystemJobStatusCoordinator(
    {
      ...simpleRuntime(),
      tasks: taskRuntime({
        list: () => read("jobs", taskPage(), "system_job_status.jobs_busy"),
      }),
      systemResources: () =>
        read(
          "resources",
          resourceSnapshot(),
          "system_job_status.resources_busy",
        ),
      beichenRoleStatus: () =>
        read("beichen", beichenStatus(), "beichen.llm_role_status_busy"),
      workbenchDefaultRoute: () =>
        read(
          "route",
          {
            channel_id: "workbench-v2",
            model_id: "primary",
            availability: "ready" as const,
          },
          "system_job_status.workbench_timeout",
        ),
      capabilityRegistrySnapshot: () =>
        read(
          "registry",
          capabilityRegistrySnapshot(true),
          "system_job_status.capability_registry_busy",
        ),
      activitySnapshot: () =>
        read(
          "activity",
          idleSystemActivity(),
          "system_job_status.identity_busy",
        ),
    },
    scheduler,
  );
  const unsubscribe = coordinator.subscribe(() => undefined);
  await coordinator.refresh();
  mode = "busy";
  const deferredRefresh = coordinator.refresh();
  await nextTask();
  for (const delay of [200, 600, 1_200]) {
    scheduler.advance(delay);
    await nextTask();
  }
  await deferredRefresh;
  assert.ok(
    Object.values(coordinator.getSnapshot().reads).every(
      (read) => read.phase === "deferred",
    ),
  );
  assert.ok(
    Object.values(coordinator.getSnapshot().reads).every(
      (read) => read.updatedAtUnixMs !== null,
    ),
  );
  assert.equal(
    coordinator.getSnapshot().workbenchDefaultRoute?.model_id,
    "primary",
  );
  assert.ok(
    Object.values(calls).every((count) => count === 5),
    "initial success plus at most four deferred attempts",
  );
  assert.equal(scheduler.pendingTimeouts(), 0);
  scheduler.advance(60_000);
  await nextTask();
  assert.ok(
    Object.values(calls).every((count) => count === 5),
    "automatic refresh remains disabled",
  );
  mode = "invalid";
  await coordinator.refresh();
  assert.ok(
    Object.values(coordinator.getSnapshot().reads).every(
      (read) => read.phase === "failed" && read.errorCode === null,
    ),
  );
  assert.doesNotMatch(
    JSON.stringify(coordinator.getSnapshot()),
    /private\.token-value/,
  );
  unsubscribe();
});

test("a timed-out native source stays singleflight, does not block control, and cannot publish a late result", async () => {
  const scheduler = manualScheduler();
  const route = deferred<{
    channel_id: string;
    model_id: string;
    availability: "ready";
  }>();
  let routeCalls = 0;
  let controlCalls = 0;
  const coordinator = createSystemJobStatusCoordinator(
    {
      ...simpleRuntime(),
      workbenchDefaultRoute: () => {
        routeCalls += 1;
        return route.promise;
      },
      tasks: taskRuntime({
        control: async () => {
          controlCalls += 1;
          return originalTask();
        },
      }),
    },
    scheduler,
  );
  const unsubscribe = coordinator.subscribe(() => undefined);
  const first = coordinator.refresh();
  await nextTask();
  scheduler.advance(5_000);
  await first;
  assert.equal(coordinator.getSnapshot().loading, false);
  assert.equal(
    coordinator.getSnapshot().reads["workbench-default-route"].errorCode,
    "system_job_status.read_pending",
  );
  const second = coordinator.refresh();
  await nextTask();
  assert.equal(routeCalls, 1);
  await coordinator.controlTask(originalTask(), "cancel");
  assert.equal(
    controlCalls,
    1,
    "control returns without waiting for its follow-up observation",
  );
  scheduler.advance(5_000);
  await second;
  route.resolve({ channel_id: "old", model_id: "late", availability: "ready" });
  await nextTask();
  assert.equal(coordinator.getSnapshot().workbenchDefaultRoute, null);
  assert.equal(
    scheduler.pendingTimeouts(),
    0,
    "expired UI observations do not leave timers or a poller",
  );
  unsubscribe();
});

test("user control takes priority over new and deferred observations", async () => {
  const scheduler = manualScheduler();
  const control = deferred<StandardTaskProjection>();
  let listCalls = 0;
  const coordinator = createSystemJobStatusCoordinator(
    {
      ...simpleRuntime(),
      tasks: taskRuntime({
        list: async () => {
          listCalls += 1;
          return taskPage();
        },
        control: () => control.promise,
      }),
    },
    scheduler,
  );
  const unsubscribe = coordinator.subscribe(() => undefined);
  await coordinator.refresh();
  const command = coordinator.controlTask(originalTask(), "pause");
  const refresh = coordinator.refresh();
  await nextTask();
  assert.equal(listCalls, 1);
  assert.ok(
    Object.values(coordinator.getSnapshot().reads).every(
      (read) => read.phase === "deferred",
    ),
  );
  control.resolve(originalTask());
  await command;
  assert.equal(
    listCalls,
    1,
    "command completion does not synchronously start status RPCs",
  );
  scheduler.advance(200);
  await refresh;
  assert.equal(listCalls, 2);
  unsubscribe();
});

test("mode contention is deferred but a disabled Beichen capability remains a real policy failure", async () => {
  const scheduler = manualScheduler();
  let calls = 0;
  let disabled = false;
  const coordinator = createSystemJobStatusCoordinator(
    {
      ...simpleRuntime(),
      beichenRoleStatus: async () => {
        calls += 1;
        if (disabled)
          throw new DesktopRuntimeError(
            "beichen.personal_mode_required",
            "0".repeat(32),
          );
        if (calls === 1)
          throw new DesktopRuntimeError(
            "system_job_status.mode_busy",
            "0".repeat(32),
          );
        return beichenStatus();
      },
    },
    scheduler,
  );
  const unsubscribe = coordinator.subscribe(() => undefined);
  const read = coordinator.refresh();
  await nextTask();
  assert.equal(coordinator.getSnapshot().reads.beichen.phase, "deferred");
  scheduler.advance(200);
  await read;
  assert.equal(coordinator.getSnapshot().reads.beichen.phase, "fresh");
  disabled = true;
  await coordinator.refresh();
  assert.equal(coordinator.getSnapshot().reads.beichen.phase, "failed");
  assert.match(
    coordinator.getSnapshot().errors.join("；"),
    /当前运行模式未启用北辰中枢/,
  );
  assert.equal(
    scheduler.pendingTimeouts(),
    0,
    "a policy rejection is not a deferred retry",
  );
  unsubscribe();
});

test("unmount cancels deferred rereads and preserves refresh policy on the surviving coordinator", async () => {
  const scheduler = manualScheduler();
  let activityCalls = 0;
  const coordinator = createSystemJobStatusCoordinator(
    {
      ...simpleRuntime(),
      activitySnapshot: async () => {
        activityCalls += 1;
        throw new DesktopRuntimeError(
          "system_activity.workbench_busy",
          "0".repeat(32),
        );
      },
    },
    scheduler,
  );
  const unsubscribe = coordinator.subscribe(() => undefined);
  coordinator.setAutoRefresh(true);
  coordinator.setAutoRefreshSeconds(45);
  const refresh = coordinator.refresh();
  await nextTask();
  assert.equal(scheduler.pendingTimeouts(), 1);
  unsubscribe();
  await refresh;
  scheduler.advance(60_000);
  await nextTask();
  assert.equal(activityCalls, 1);
  assert.equal(scheduler.pendingTimeouts(), 0);
  assert.equal(scheduler.pendingIntervals(), 0);
  assert.equal(coordinator.getSnapshot().autoRefresh, true);
  assert.equal(coordinator.getSnapshot().autoRefreshSeconds, 45);
});

for (const lateOutcome of ["page", "error"] as const)
  test(`provider filtering isolates an old ${lateOutcome} and reads only the selected bounded source`, async () => {
    const scheduler = manualScheduler();
    const oldPage = deferred<StandardTaskListResult>();
    const seen: Array<string | null> = [];
    let resources = 0;
    const selected = originalTask({
      provider_id: "yichen.resource_manager",
      type_id: "yichen.resource_manager.stage1",
      task_ref: "stage1-run:original",
      owner_locator: "resource:7",
      available_actions: [],
    });
    const coordinator = createSystemJobStatusCoordinator(
      {
        ...simpleRuntime(),
        tasks: taskRuntime({
          list: (request) => {
            assert.equal(request.limit, 200);
            assert.equal(request.type_id, null);
            seen.push(request.provider_id);
            return request.provider_id === null && seen.length === 1
              ? oldPage.promise
              : Promise.resolve(taskPage([selected]));
          },
        }),
        systemResources: async () => {
          resources += 1;
          return resourceSnapshot();
        },
      },
      scheduler,
    );
    const unsubscribe = coordinator.subscribe(() => undefined);
    const refresh = coordinator.refresh();
    await nextTask();
    coordinator.setTaskProviderFilter("yichen.resource_manager");
    await nextTask();
    assert.deepEqual(
      seen,
      [null],
      "filter changes must not launch a duplicate native scan",
    );
    if (lateOutcome === "page") oldPage.resolve(taskPage([originalTask()]));
    else
      oldPage.reject(
        new DesktopRuntimeError("standard_task.owner_unavailable", ""),
      );
    await nextTask();
    assert.equal(
      coordinator.getSnapshot().tasks,
      null,
      "late all-provider page must not become the selected source",
    );
    assert.equal(
      coordinator.getSnapshot().reads.jobs.errorCode,
      "system_job_status.task_filter_changed",
    );
    scheduler.advance(200);
    await refresh;
    assert.deepEqual(seen, [null, "yichen.resource_manager"]);
    assert.equal(
      coordinator.getSnapshot().tasks?.tasks[0]?.task_ref,
      "stage1-run:original",
    );
    assert.equal(
      resources,
      1,
      "a task filter does not reread unrelated system resources",
    );
    coordinator.setTaskProviderFilter(null);
    await coordinator.refresh();
    assert.equal(resources, 1);
    unsubscribe();
  });

test("a filter selected after the task page settles queues one task-only read behind the surviving status window", async () => {
  const route =
    deferred<
      Awaited<ReturnType<SystemJobStatusRuntimePort["workbenchDefaultRoute"]>>
    >();
  const seen: Array<string | null> = [];
  let resources = 0;
  const coordinator = createSystemJobStatusCoordinator(
    {
      ...simpleRuntime(),
      tasks: taskRuntime({
        list: async (request) => {
          seen.push(request.provider_id);
          return taskPage();
        },
      }),
      systemResources: async () => {
        resources += 1;
        return resourceSnapshot();
      },
      workbenchDefaultRoute: () => route.promise,
    },
    inertScheduler(),
  );
  const unsubscribe = coordinator.subscribe(() => undefined);
  const refresh = coordinator.refresh();
  await nextTask();
  assert.notEqual(coordinator.getSnapshot().tasks, null);
  coordinator.setTaskProviderFilter("yichen.resource_manager");
  route.resolve({
    channel_id: null,
    model_id: null,
    availability: "unconfigured",
  });
  await refresh;
  await nextTask();
  assert.deepEqual(seen, [null, "yichen.resource_manager"]);
  assert.equal(coordinator.getSnapshot().reads.jobs.phase, "fresh");
  assert.equal(resources, 1);
  unsubscribe();
});

test("task controls are singleflight and preserve one bounded owner/source intent key after unknown and view retirement", async () => {
  const requests: StandardTaskControlRequest[] = [];
  const pending = deferred<StandardTaskProjection>();
  let nextControl: "pending" | "unknown" | "ok" = "pending";
  const registry = createSystemJobStatusCoordinatorRegistry(
    (_, workspaceId) => ({
      ...simpleRuntime(),
      tasks: taskRuntime({
        control: async (request) => {
          requests.push(request);
          if (nextControl === "pending") return pending.promise;
          if (nextControl === "unknown")
            throw new DesktopRuntimeError(
              "standard_task.owner_unavailable",
              "",
            );
          return originalTask({
            workspace_id: workspaceId ?? "no-local-source",
          });
        },
      }),
    }),
    inertScheduler(),
  );
  const first = registry.forScope(
    "authenticated-epoch-1",
    "source-a",
    "authenticated-owner-device",
  );
  const unsubscribe = first.subscribe(() => undefined);
  await first.refresh();
  const task = originalTask();
  const a = first.controlTask(task, "cancel");
  const b = first.controlTask(task, "cancel");
  assert.equal(a, b, "two views share the same actual control promise");
  pending.resolve(task);
  await a;
  assert.equal(requests.length, 1);
  nextControl = "unknown";
  await assert.rejects(first.controlTask(task, "cancel"));
  assert.equal(
    requests[0]?.caller_idempotency_key,
    requests[1]?.caller_idempotency_key,
  );
  await first.refresh();
  unsubscribe();
  const reopened = registry.forScope(
    "authenticated-epoch-1",
    "source-a",
    "authenticated-owner-device",
  );
  assert.notEqual(
    reopened,
    first,
    "the retired coordinator does not retain a growing key map",
  );
  const unsubscribeReopened = reopened.subscribe(() => undefined);
  await reopened.refresh();
  nextControl = "ok";
  await reopened.controlTask(task, "cancel");
  assert.equal(
    requests[0]?.caller_idempotency_key,
    requests[2]?.caller_idempotency_key,
  );
  await reopened.controlTask({ ...task, revision: "job:8" }, "cancel");
  assert.notEqual(
    requests[2]?.caller_idempotency_key,
    requests[3]?.caller_idempotency_key,
  );
  const otherSource = registry.forScope(
    "authenticated-epoch-1",
    "source-b",
    "authenticated-owner-device",
  );
  const unsubscribeOther = otherSource.subscribe(() => undefined);
  await otherSource.refresh();
  await otherSource.controlTask(task, "cancel");
  assert.notEqual(
    requests[0]?.caller_idempotency_key,
    requests[4]?.caller_idempotency_key,
  );
  const newRuntime = registry.forScope(
    "authenticated-epoch-2",
    "source-a",
    "authenticated-owner-device",
  );
  const unsubscribeNewRuntime = newRuntime.subscribe(() => undefined);
  await newRuntime.refresh();
  await newRuntime.controlTask(task, "cancel");
  assert.equal(
    requests[0]?.caller_idempotency_key,
    requests[5]?.caller_idempotency_key,
    "an activity fence change must not alter the original owner/device/workspace intent",
  );
  assert.ok(
    requests.every((request) =>
      /^system-panel:v1:[0-9a-f]{64}$/.test(request.caller_idempotency_key),
    ),
  );
  assert.deepEqual(requests[0]?.reference, standardTaskReference(task));
  await Promise.all([
    reopened.refresh(),
    otherSource.refresh(),
    newRuntime.refresh(),
  ]);
  unsubscribeReopened();
  unsubscribeOther();
  unsubscribeNewRuntime();
});

test("closing a view before async hashing finishes rejects the intent without dispatching it into a new source", async () => {
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, "crypto");
  const digest = deferred<ArrayBuffer>();
  let controls = 0;
  Object.defineProperty(globalThis, "crypto", {
    configurable: true,
    value: { subtle: { digest: () => digest.promise } },
  });
  try {
    const registry = createSystemJobStatusCoordinatorRegistry(
      () => ({
        ...simpleRuntime(),
        tasks: taskRuntime({
          control: async () => {
            controls += 1;
            return originalTask();
          },
        }),
      }),
      inertScheduler(),
    );
    const original = registry.forScope("owner-device-a", "source-a");
    const unsubscribe = original.subscribe(() => undefined);
    await original.refresh();
    const command = original.controlTask(originalTask(), "cancel");
    const rejected = assert.rejects(
      command,
      (error) =>
        error instanceof DesktopRuntimeError &&
        error.code === "standard_task.intent_view_detached",
    );
    await nextTask();
    unsubscribe();
    const current = registry.forScope("owner-device-b", "source-b");
    const unsubscribeCurrent = current.subscribe(() => undefined);
    await current.refresh();
    digest.resolve(new ArrayBuffer(32));
    await rejected;
    assert.equal(controls, 0);
    assert.equal(original.getSnapshot().tasks, null);
    unsubscribeCurrent();
  } finally {
    if (descriptor === undefined) Reflect.deleteProperty(globalThis, "crypto");
    else Object.defineProperty(globalThis, "crypto", descriptor);
  }
});

test("closing after control dispatch detaches display only and never cancels, reissues, or polls the accepted command", async () => {
  const scheduler = manualScheduler();
  const control = deferred<StandardTaskProjection>();
  const started = deferred<void>();
  let controls = 0;
  let lists = 0;
  const coordinator = createSystemJobStatusCoordinator(
    {
      ...simpleRuntime(),
      tasks: taskRuntime({
        list: async () => {
          lists += 1;
          return taskPage();
        },
        control: () => {
          controls += 1;
          started.resolve();
          return control.promise;
        },
      }),
    },
    scheduler,
  );
  const unsubscribe = coordinator.subscribe(() => undefined);
  await coordinator.refresh();
  coordinator.setAutoRefresh(true);
  const command = coordinator.controlTask(originalTask(), "cancel");
  await started.promise;
  unsubscribe();
  control.resolve(
    originalTask({
      state: "cancel_requested",
      revision: "job:8",
      available_actions: [],
    }),
  );
  assert.equal((await command).revision, "job:8");
  scheduler.advance(60_000);
  await nextTask();
  assert.equal(controls, 1);
  assert.equal(lists, 1);
  assert.equal(coordinator.getSnapshot().tasks, null);
  assert.equal(scheduler.pendingIntervals(), 0);
  assert.equal(scheduler.pendingTimeouts(), 0);
});

test("detail and original report reads are passive same-reference singleflight and a nonlocal source has no task entry", async () => {
  const task = originalTask({
    provider_id: "yichen.resource_manager",
    type_id: "yichen.resource_manager.stage1",
    task_ref: "stage1-run:original",
    owner_locator: "resource:7",
  });
  const detail = deferred<StandardTaskProjection>();
  const report = deferred<unknown>();
  const reads: unknown[] = [];
  const coordinator = createSystemJobStatusCoordinator(
    {
      ...simpleRuntime(),
      tasks: taskRuntime({
        get: (reference) => {
          reads.push(reference);
          return detail.promise;
        },
        report: (reference) => {
          reads.push(reference);
          return report.promise;
        },
      }),
    },
    inertScheduler(),
  );
  const reference = standardTaskReference(task);
  const a = coordinator.getTask(reference);
  assert.equal(a, coordinator.getTask(reference));
  const b = coordinator.getTaskReport(reference);
  assert.equal(b, coordinator.getTaskReport(reference));
  await nextTask();
  assert.deepEqual(reads, [reference, reference]);
  detail.resolve(task);
  report.resolve({ original_report: true });
  await Promise.all([a, b]);
  assert.equal(
    coordinator.getSnapshot().tasks,
    null,
    "explicit detail reads do not create a second list fact cache",
  );
  const remote = createSystemJobStatusCoordinator(
    { ...simpleRuntime(), tasks: null },
    inertScheduler(),
  );
  const unsubscribe = remote.subscribe(() => undefined);
  await remote.refresh();
  await assert.rejects(
    remote.getTask(reference),
    (error) =>
      error instanceof DesktopRuntimeError &&
      error.code === "standard_task.local_owner_surface_required",
  );
  await assert.rejects(remote.controlTask(task, "cancel"));
  assert.equal(remote.getSnapshot().localTaskSourceAvailable, false);
  assert.equal(remote.getSnapshot().tasks, null);
  unsubscribe();
});

function simpleRuntime(): SystemJobStatusRuntimePort {
  return {
    activitySnapshot: async () => idleSystemActivity(),
    tasks: taskRuntime(),
    systemResources: async () => resourceSnapshot(),
    beichenRoleStatus: async () => beichenStatus(),
    workbenchDefaultRoute: async () => ({
      channel_id: null,
      model_id: null,
      availability: "unconfigured",
    }),
    capabilityRegistrySnapshot: async () => capabilityRegistrySnapshot(true),
  };
}

function taskRuntime(
  overrides: Partial<LocalStandardTaskRuntimePort> = {},
): LocalStandardTaskRuntimePort {
  return {
    list: async () => taskPage(),
    get: async () => {
      throw new Error("unused detail");
    },
    control: async () => {
      throw new Error("unused control");
    },
    report: async () => {
      throw new Error("unused report");
    },
    ...overrides,
  };
}

function taskPage(
  tasks: StandardTaskProjection[] = [],
): StandardTaskListResult {
  return { schema_version: 1, tasks, providers: [] };
}

function originalTask(
  overrides: Partial<StandardTaskProjection> = {},
): StandardTaskProjection {
  return {
    schema_version: 1,
    provider_id: "yichen.framework_jobs",
    type_id: "yichen.framework_jobs.job",
    type_version: 1,
    task_ref: "job:1",
    owner_locator: null,
    revision: "job:7",
    workspace_id: "personal-owner-source",
    title: "Original task",
    state: "running",
    phase: "original-step",
    terminal: false,
    progress: null,
    available_actions: ["pause", "cancel"],
    receipt: null,
    created_at_unix_ms: 10,
    updated_at_unix_ms: 20,
    owner_detail: null,
    ...overrides,
  };
}

function manualScheduler() {
  let now = 100;
  let sequence = 0;
  const timeouts = new Map<number, { callback: () => void; due: number }>();
  const intervals = new Map<number, () => void>();
  return {
    now: () => now,
    setTimeout(callback: () => void, delayMs: number) {
      const id = ++sequence;
      timeouts.set(id, { callback, due: now + delayMs });
      return id;
    },
    clearTimeout: (id: number) => {
      timeouts.delete(id);
    },
    setInterval(callback: () => void) {
      const id = ++sequence;
      intervals.set(id, callback);
      return id;
    },
    clearInterval: (id: number) => {
      intervals.delete(id);
    },
    advance(delayMs: number) {
      now += delayMs;
      for (const [id, timer] of [...timeouts]) {
        if (timer.due > now) continue;
        timeouts.delete(id);
        timer.callback();
      }
    },
    pendingTimeouts: () => timeouts.size,
    pendingIntervals: () => intervals.size,
  };
}

function capabilityRegistrySnapshot(refreshed: boolean) {
  return {
    schema_version: 1 as const,
    generation: refreshed ? 1 : 0,
    catalog_hash: "0".repeat(64),
    refreshed_at_unix_ms: refreshed ? 10 : null,
    sources: [],
    entries: [],
  };
}

function beichenStatus() {
  const role = {
    enabled: true,
    channel_id: "deepseek",
    model_id: "chat",
    availability: "ready" as const,
    loaded: true,
    last_invoked_at: null,
    last_succeeded_at: null,
    last_failed_at: null,
    last_error_code: null,
  };
  return {
    schema_version: "1.0" as const,
    captured_at: "2026-07-19T00:00:00Z",
    runtime: { status: "ready", generation: 1 },
    activity: {
      state: "idle" as const,
      role: null,
      operation: null,
      channel_id: null,
      model_id: null,
      started_at: null,
    },
    roles: {
      primary_chat: role,
      vision: role,
      tts: role,
      stt: role,
      embedding: role,
      rerank: role,
    },
  };
}

function resourceSnapshot() {
  return {
    cpu_usage_milli_percent: 12_500,
    memory_used_bytes: 8,
    memory_total_bytes: 16,
    gpu_memory: null,
    application_resources: {
      process_count: 3,
      cpu_usage_milli_percent: 1_000,
      resident_memory_bytes: 2,
      gpu_memory_used_bytes: null,
    },
    sampled_at_unix_ms: 10,
  };
}

function inertScheduler(): SystemJobStatusScheduler {
  return {
    now: () => 100,
    setInterval: () => 1,
    clearInterval: () => undefined,
    setTimeout: (callback, delayMs) => Number(setTimeout(callback, delayMs)),
    clearTimeout: (timerId) => clearTimeout(timerId),
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((resolvePromise, rejectPromise) => {
    resolve = resolvePromise;
    reject = rejectPromise;
  });
  return { promise, resolve, reject };
}

function nextTask(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}
