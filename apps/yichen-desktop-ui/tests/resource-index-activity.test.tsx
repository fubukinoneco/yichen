import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";

import {
  aggregateResourceIndexSnapshot,
  ResourceIndexActivityPanel,
  resolveResourceIndexActivitySelection,
  resourceIndexActivityControlAvailability,
  resourceIndexActivityStateLabel,
  resourceIndexClassificationErrorLabel,
  resourceIndexControlErrorLabel,
  resourceIndexControlResultLabel,
  resourceIndexFeedbackLabel,
} from "../src/components/resources/resource-index-activity-panel.js";
import { resourceRunProgressByEntry } from "../src/components/resources/resource-manager-view.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import {
  createResourceIndexActivityStore,
  type ResourceIndexActivityScheduler,
  resourceIndexActivityFingerprint,
  resourceIndexActivityIsLive,
  resourceIndexActivityNotice,
  resourceIndexActivityNotices,
  resourceIndexActivityStoreFor,
  resourceIndexActivityTerminalStatus,
} from "../src/platform/resource-index-activity-store.js";
import type {
  ResourceManagerIndexActivityLoadResult,
  ResourceManagerIndexBatchActivity,
  ResourceManagerIndexClassificationConfirmationRequest,
  ResourceManagerIndexControlRequest,
  ResourceManagerIndexControlResult,
} from "../src/platform/resource-manager-runtime.js";

class VirtualScheduler implements ResourceIndexActivityScheduler {
  private nextId = 1;
  private readonly timers = new Map<
    number,
    Readonly<{ callback: () => void; delayMs: number }>
  >();

  setTimeout(callback: () => void, delayMs: number): unknown {
    const id = this.nextId;
    this.nextId += 1;
    this.timers.set(id, { callback, delayMs });
    return id;
  }

  clearTimeout(timerId: unknown): void {
    this.timers.delete(timerId as number);
  }

  delays(): number[] {
    return [...this.timers.values()].map((timer) => timer.delayMs);
  }

  runNext(): void {
    const first = [...this.timers.entries()].sort(
      ([left], [right]) => left - right,
    )[0];
    if (first === undefined) return;
    this.timers.delete(first[0]);
    first[1].callback();
  }
}

test("ambiguous paid submission feedback explains the fail-closed boundary", () => {
  assert.equal(
    resourceIndexFeedbackLabel("resource.index_accepted_invocation_not_found"),
    "已接收的模型任务在重启后无法恢复；为避免重复计费，系统已停止自动重提",
  );
  assert.equal(
    resourceIndexFeedbackLabel("resource.index_ambiguous_submission_not_found"),
    "模型任务在提交回执前中断；为避免重复计费，系统已停止自动重提",
  );
  assert.equal(
    resourceIndexFeedbackLabel("resource.index_completed_with_gaps"),
    "索引文档已写入，但仍有当前索引深度未能确认的字段",
  );
  assert.equal(
    resourceIndexFeedbackLabel("resource.index_model_invocation_timed_out"),
    "模型任务超过本次调用总时限，系统将按本阶段重试预算继续处理",
  );
  assert.equal(
    resourceIndexFeedbackLabel(
      "resource.index_external_evidence_invocation_timed_out",
    ),
    "外部信息任务超过本次调用总时限，系统将按本阶段重试预算继续处理",
  );
});

test("resource index controls distinguish stale state from storage integrity", () => {
  assert.equal(
    resourceIndexControlErrorLabel(
      new DesktopRuntimeError(
        "resource.manager_catalog_stale",
        "trace-control-stale",
      ),
    ),
    "任务状态已变化，正在同步最新状态后请重试",
  );
  assert.equal(
    resourceIndexControlErrorLabel(
      new DesktopRuntimeError(
        "resource.manager_storage_integrity_failed",
        "trace-control-integrity",
      ),
    ),
    "索引任务状态不一致，已保留当前任务快照，请同步后重试",
  );
});

test("classification confirmation preserves structured runtime errors", () => {
  assert.equal(
    resourceIndexClassificationErrorLabel(
      new DesktopRuntimeError(
        "resource.manager_storage_integrity_failed",
        "trace-classification-integrity",
      ),
    ),
    "索引任务状态不一致，分类确认尚未完成，请先同步任务状态",
  );
  assert.equal(
    resourceIndexClassificationErrorLabel(
      new DesktopRuntimeError(
        "resource.manager_unknown_confirmation_failure",
        "trace-classification-unknown",
      ),
    ),
    "分类确认未完成（resource.manager_unknown_confirmation_failure）",
  );
});

test("resource index activity stores isolate workspace scope without losing same-scope single-flight", async () => {
  const firstWorkspaceLoad = deferred<ResourceManagerIndexActivityLoadResult>();
  let calls = 0;
  const runtime = {
    loadIndexActivity() {
      calls += 1;
      if (calls === 1) return firstWorkspaceLoad.promise;
      return Promise.resolve({
        ...activityResult(terminalActivityFixture(), 22),
        loaded_at_unix_ms: 222,
      });
    },
    controlIndex() {
      throw new Error("not used");
    },
    confirmIndexClassification() {
      throw new Error("not used");
    },
  };
  const firstWorkspace = resourceIndexActivityStoreFor(runtime, "workspace-a");
  const sameWorkspace = resourceIndexActivityStoreFor(runtime, "workspace-a");
  const secondWorkspace = resourceIndexActivityStoreFor(runtime, "workspace-b");
  assert.equal(firstWorkspace, sameWorkspace);
  assert.notEqual(firstWorkspace, secondWorkspace);

  const firstAttachment = firstWorkspace.attach(() => undefined, true);
  assert.equal(calls, 1);
  assert.equal(secondWorkspace.getSnapshot().result, null);
  const secondAttachment = secondWorkspace.attach(() => undefined, true);
  await settlePromises();
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.equal(calls, 2);
  assert.equal(secondWorkspace.getSnapshot().result?.loaded_at_unix_ms, 222);

  firstWorkspaceLoad.resolve({
    ...activityResult(terminalActivityFixture(), 11),
    loaded_at_unix_ms: 111,
  });
  await settlePromises();
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.equal(secondWorkspace.getSnapshot().result?.loaded_at_unix_ms, 222);
  firstAttachment.dispose();
  secondAttachment.dispose();
});

test("resource index activity store shares one in-flight read and preserves unchanged data", async () => {
  const scheduler = new VirtualScheduler();
  const first = deferred<ResourceManagerIndexActivityLoadResult>();
  const requests: Array<{
    terminal_limit: number;
    after_revision: number | null;
  }> = [];
  let calls = 0;
  const active = activityFixture();
  const runtime = {
    loadIndexActivity(request: {
      terminal_limit: number;
      after_revision: number | null;
    }) {
      requests.push(request);
      calls += 1;
      if (calls === 1) return first.promise;
      return Promise.resolve({
        activities: [],
        snapshot_revision: 9,
        unchanged: true,
        has_active_work: true,
        recommended_poll_after_ms: 3_000,
        loaded_at_unix_ms: 200,
      });
    },
    controlIndex() {
      throw new Error("not used");
    },
    confirmIndexClassification() {
      throw new Error("not used");
    },
  };
  const store = createResourceIndexActivityStore(runtime, scheduler);
  const firstAttachment = store.attach(() => undefined, true);
  const secondAttachment = store.attach(() => undefined, true);

  assert.equal(calls, 1);
  first.resolve(activityResult(active));
  await settlePromises();

  assert.deepEqual(requests[0], {
    terminal_limit: 8,
    after_revision: null,
  });
  assert.deepEqual(scheduler.delays(), [2_000]);
  scheduler.runNext();
  await settlePromises();

  assert.equal(calls, 2);
  assert.equal(requests[1]?.after_revision, 9);
  assert.equal(store.getSnapshot().result?.activities.length, 1);
  assert.equal(
    store.getSnapshot().result?.activities[0]?.batch.batch_id,
    "batch-1",
  );
  firstAttachment.dispose();
  secondAttachment.dispose();
  assert.deepEqual(scheduler.delays(), []);
});

test("resource index activity store stops polling without a visible subscriber", async () => {
  const scheduler = new VirtualScheduler();
  let calls = 0;
  const runtime = {
    loadIndexActivity() {
      calls += 1;
      return Promise.resolve(activityResult(activityFixture()));
    },
    controlIndex() {
      throw new Error("not used");
    },
    confirmIndexClassification() {
      throw new Error("not used");
    },
  };
  const store = createResourceIndexActivityStore(runtime, scheduler);
  const attachment = store.attach(() => undefined, false);

  assert.equal(calls, 0);
  attachment.setVisible(true);
  await settlePromises();
  assert.equal(calls, 1);
  assert.deepEqual(scheduler.delays(), [2_000]);

  attachment.setVisible(false);
  assert.deepEqual(scheduler.delays(), []);
  scheduler.runNext();
  await settlePromises();
  assert.equal(calls, 1);
  attachment.dispose();
});

test("resource index activity store slows paused work and stops terminal work", async () => {
  const scheduler = new VirtualScheduler();
  let nextActivity = activityFixture({ controlState: "paused" });
  const runtime = {
    loadIndexActivity() {
      return Promise.resolve(activityResult(nextActivity));
    },
    controlIndex() {
      throw new Error("not used");
    },
    confirmIndexClassification() {
      throw new Error("not used");
    },
  };
  const store = createResourceIndexActivityStore(runtime, scheduler);
  const attachment = store.attach(() => undefined, true);
  await settlePromises();

  assert.deepEqual(scheduler.delays(), [5_000]);

  nextActivity = terminalActivityFixture();
  scheduler.runNext();
  await settlePromises();
  assert.deepEqual(scheduler.delays(), []);
  attachment.dispose();
});

test("resource index activity status errors preserve the runtime code", async () => {
  const scheduler = new VirtualScheduler();
  const runtime = {
    loadIndexActivity() {
      return Promise.reject(
        new DesktopRuntimeError(
          "resource.manager_storage_unavailable",
          "trace-resource-activity",
        ),
      );
    },
    controlIndex() {
      throw new Error("not used");
    },
    confirmIndexClassification() {
      throw new Error("not used");
    },
  };
  const store = createResourceIndexActivityStore(runtime, scheduler);
  const attachment = store.attach(() => undefined, true);
  await settlePromises();

  assert.equal(
    store.getSnapshot().error,
    "索引任务状态读取失败，将自动重试（resource.manager_storage_unavailable）",
  );
  assert.deepEqual(scheduler.delays(), [5_000]);
  attachment.dispose();
});

test("resource index activity polling keeps the same error mounted until recovery", async () => {
  const scheduler = new VirtualScheduler();
  let shouldFail = true;
  const runtime = {
    loadIndexActivity() {
      return shouldFail
        ? Promise.reject(
            new DesktopRuntimeError(
              "resource.manager_storage_unavailable",
              "trace-resource-activity",
            ),
          )
        : Promise.resolve(activityResult(terminalActivityFixture()));
    },
    controlIndex() {
      throw new Error("not used");
    },
    confirmIndexClassification() {
      throw new Error("not used");
    },
  };
  const store = createResourceIndexActivityStore(runtime, scheduler);
  const attachment = store.attach(() => undefined, true);
  await settlePromises();

  const failureMessage =
    "索引任务状态读取失败，将自动重试（resource.manager_storage_unavailable）";
  assert.equal(store.getSnapshot().error, failureMessage);
  scheduler.runNext();
  assert.equal(store.getSnapshot().error, failureMessage);
  await settlePromises();
  assert.equal(store.getSnapshot().error, failureMessage);

  shouldFail = false;
  scheduler.runNext();
  assert.equal(store.getSnapshot().error, failureMessage);
  await settlePromises();
  assert.equal(store.getSnapshot().error, null);
  attachment.dispose();
});

test("resource index activity control uses the visible CAS revision and reconciles once", async () => {
  const scheduler = new VirtualScheduler();
  const requests: ResourceManagerIndexControlRequest[] = [];
  const paused = activityFixture({
    controlState: "paused",
    controlRevision: 4,
  });
  const runtime = {
    loadIndexActivity() {
      return Promise.resolve(activityResult(paused, 12));
    },
    controlIndex(request: ResourceManagerIndexControlRequest) {
      requests.push(request);
      return Promise.resolve(controlResult(paused));
    },
    confirmIndexClassification() {
      throw new Error("not used");
    },
  };
  const store = createResourceIndexActivityStore(runtime, scheduler);

  const result = await store.control({
    batch_id: "batch-1",
    expected_control_revision: 3,
    action: "pause",
  });

  assert.equal(result.control.state, "paused");
  assert.deepEqual(requests, [
    {
      batch_id: "batch-1",
      expected_control_revision: 3,
      action: "pause",
    },
  ]);
  assert.equal(
    store.getSnapshot().result?.activities[0]?.progress.control.revision,
    4,
  );
});

test("an acknowledged control does not await a blocked activity reconciliation", async () => {
  const scheduler = new VirtualScheduler();
  const blockedRead = deferred<ResourceManagerIndexActivityLoadResult>();
  const active = activityFixture({ controlRevision: 3 });
  const cancelling = activityFixture({
    controlState: "cancel_requested",
    controlRevision: 4,
  });
  let reads = 0;
  const runtime = {
    loadIndexActivity() {
      reads += 1;
      return reads === 1
        ? Promise.resolve(activityResult(active, 11))
        : blockedRead.promise;
    },
    controlIndex() {
      return Promise.resolve(controlResult(cancelling));
    },
    confirmIndexClassification() {
      throw new Error("not used");
    },
  };
  const store = createResourceIndexActivityStore(runtime, scheduler);
  const attachment = store.attach(() => undefined, true);
  await settlePromises();

  const result = await store.control({
    batch_id: "batch-1",
    expected_control_revision: 3,
    action: "cancel",
  });

  assert.equal(result.control.state, "cancel_requested");
  assert.equal(store.getSnapshot().controllingBatchId, null);
  assert.equal(
    store.getSnapshot().result?.activities[0]?.progress.control.state,
    "cancel_requested",
  );
  assert.equal(reads, 2);

  blockedRead.resolve(activityResult(cancelling, 12));
  await settlePromises();
  attachment.dispose();
});

test("stale paused cancellation rebases once to the latest control revision", async () => {
  const scheduler = new VirtualScheduler();
  const requests: ResourceManagerIndexControlRequest[] = [];
  const paused = activityFixture({
    controlState: "paused",
    controlRevision: 4,
  });
  const cancelling = activityFixture({
    controlState: "cancel_requested",
    controlRevision: 5,
  });
  const runtime = {
    loadIndexActivity() {
      return Promise.resolve(activityResult(paused, 12));
    },
    controlIndex(request: ResourceManagerIndexControlRequest) {
      requests.push(request);
      if (requests.length === 1) {
        return Promise.reject(
          new DesktopRuntimeError(
            "resource.manager_catalog_stale",
            "trace-cancel-stale",
          ),
        );
      }
      return Promise.resolve(controlResult(cancelling));
    },
    confirmIndexClassification() {
      throw new Error("not used");
    },
  };
  const store = createResourceIndexActivityStore(runtime, scheduler);

  const result = await store.control({
    batch_id: "batch-1",
    expected_control_revision: 3,
    action: "cancel",
  });

  assert.equal(result.control.state, "cancel_requested");
  assert.deepEqual(requests, [
    {
      batch_id: "batch-1",
      expected_control_revision: 3,
      action: "cancel",
    },
    {
      batch_id: "batch-1",
      expected_control_revision: 4,
      action: "cancel",
    },
  ]);
});

test("a second stale cancellation stops after one rebase and releases control state", async () => {
  const scheduler = new VirtualScheduler();
  const requests: ResourceManagerIndexControlRequest[] = [];
  const paused = activityFixture({
    controlState: "paused",
    controlRevision: 4,
  });
  const runtime = {
    loadIndexActivity() {
      return Promise.resolve(activityResult(paused, 12));
    },
    controlIndex(request: ResourceManagerIndexControlRequest) {
      requests.push(request);
      return Promise.reject(
        new DesktopRuntimeError(
          "resource.manager_catalog_stale",
          `trace-cancel-stale-${requests.length}`,
        ),
      );
    },
    confirmIndexClassification() {
      throw new Error("not used");
    },
  };
  const store = createResourceIndexActivityStore(runtime, scheduler);

  await assert.rejects(
    store.control({
      batch_id: "batch-1",
      expected_control_revision: 3,
      action: "cancel",
    }),
    (error: unknown) =>
      error instanceof DesktopRuntimeError &&
      error.code === "resource.manager_catalog_stale",
  );

  assert.deepEqual(
    requests.map((request) => request.expected_control_revision),
    [3, 4],
  );
  assert.equal(store.getSnapshot().controllingBatchId, null);
});

test("failed controls preserve the live activity read error", async () => {
  const scheduler = new VirtualScheduler();
  const storageError = new DesktopRuntimeError(
    "resource.manager_storage_unavailable",
    "trace-activity-storage",
  );
  const runtime = {
    loadIndexActivity() {
      return Promise.reject(storageError);
    },
    controlIndex() {
      return Promise.reject(
        new DesktopRuntimeError(
          "resource.manager_catalog_stale",
          "trace-control-stale",
        ),
      );
    },
    confirmIndexClassification() {
      throw new Error("not used");
    },
  };
  const store = createResourceIndexActivityStore(runtime, scheduler);
  const attachment = store.attach(() => undefined, true);
  await settlePromises();

  await assert.rejects(
    store.control({
      batch_id: "batch-1",
      expected_control_revision: 3,
      action: "pause",
    }),
    (error: unknown) =>
      error instanceof DesktopRuntimeError &&
      error.code === "resource.manager_catalog_stale",
  );

  assert.equal(
    store.getSnapshot().error,
    "索引任务状态读取失败，将自动重试（resource.manager_storage_unavailable）",
  );
  attachment.dispose();
});

test("an older activity read cannot overwrite an acknowledged control mutation", async () => {
  const scheduler = new VirtualScheduler();
  const staleRead = deferred<ResourceManagerIndexActivityLoadResult>();
  const active = activityFixture({ controlRevision: 3 });
  const paused = activityFixture({
    controlState: "paused",
    controlRevision: 4,
  });
  let loads = 0;
  const runtime = {
    loadIndexActivity() {
      loads += 1;
      if (loads === 1) return Promise.resolve(activityResult(active, 10));
      if (loads === 2) return staleRead.promise;
      return Promise.reject(
        new Error("reconciliation temporarily unavailable"),
      );
    },
    controlIndex() {
      return Promise.resolve(controlResult(paused));
    },
    confirmIndexClassification() {
      throw new Error("not used");
    },
  };
  const store = createResourceIndexActivityStore(runtime, scheduler);
  const attachment = store.attach(() => undefined, true);
  await settlePromises();

  const pendingRead = store.refresh();
  await settlePromises();
  const pendingControl = store.control({
    batch_id: "batch-1",
    expected_control_revision: 3,
    action: "pause",
  });
  await settlePromises();
  staleRead.resolve(activityResult(active, 11));
  await pendingRead;
  await pendingControl;

  const visibleControl =
    store.getSnapshot().result?.activities[0]?.progress.control;
  assert.equal(visibleControl?.state, "paused");
  assert.equal(visibleControl?.revision, 4);
  attachment.dispose();
});

test("classification confirmation forwards both visible CAS revisions and refreshes", async () => {
  const scheduler = new VirtualScheduler();
  const requests: ResourceManagerIndexClassificationConfirmationRequest[] = [];
  const activity = classificationConfirmationActivityFixture();
  const runProgress = activity.run_progress[0];
  const pipeline =
    activity.pending_classification_confirmations[0]?.pipeline_options[0];
  assert.ok(runProgress);
  assert.ok(pipeline);
  let loads = 0;
  const runtime = {
    loadIndexActivity() {
      loads += 1;
      return Promise.resolve(activityResult(activity, 13));
    },
    controlIndex() {
      throw new Error("not used");
    },
    confirmIndexClassification(
      request: ResourceManagerIndexClassificationConfirmationRequest,
    ) {
      requests.push(request);
      return Promise.resolve({
        batch_id: request.batch_id,
        run_id: request.run_id,
        confirmed_item_count: request.selections.length,
        progress: {
          ...runProgress,
          last_feedback_code: "resource.index_classification_confirmed",
          waiting_reason: "resource.index_waiting_for_worker",
          revision: 8,
        },
        control: activity.progress.control,
      });
    },
  };
  const store = createResourceIndexActivityStore(runtime, scheduler);
  const request: ResourceManagerIndexClassificationConfirmationRequest = {
    batch_id: "batch-1",
    run_id: "run-1",
    expected_progress_revision: 7,
    expected_control_revision: 3,
    selections: [
      {
        item_id: "item-1",
        pipeline,
      },
    ],
  };

  const result = await store.confirmClassification(request);

  assert.equal(result.confirmed_item_count, 1);
  assert.deepEqual(requests, [request]);
  assert.equal(loads, 1);
  assert.equal(store.getSnapshot().confirmingRunId, null);
});

test("resource index activity panel presents real progress, wait, error, and controls", () => {
  const activity = activityFixture({
    waitingReason: "resource.index_waiting_for_channel",
    exactErrorPath: "software/basic_information/search",
  });
  const html = renderToStaticMarkup(
    <ResourceIndexActivityPanel
      snapshot={{
        result: activityResult(activity),
        loading: false,
        refreshing: false,
        controllingBatchId: null,
        confirmingRunId: null,
        error: null,
      }}
      entryNames={new Map([["entry-1", "CPU-Z"]])}
      onControl={async () => controlResult(activity)}
      onConfirmClassification={async () => {
        throw new Error("not used");
      }}
    />,
  );

  assert.match(html, />索引任务</);
  assert.match(html, /<progress[^>]*value="3200"/);
  assert.match(html, /32%/);
  assert.match(html, /当前资源包：[^<]*CPU-Z/);
  assert.match(html, /联网基本信息/);
  assert.match(html, /批次管道：Software indexing \(builtin\.software v1\)/);
  assert.match(html, /冻结渠道：默认模型解析结果 · channel-a \/ model-a/);
  assert.match(html, /本任务沿用创建时冻结的模型/);
  assert.match(html, /已持续：/);
  assert.doesNotMatch(html, /节点指定模型/);
  assert.match(
    html,
    /恢复检查点：run run-1 · step attempt-1-network-basic-information · 已完成 2 步/,
  );
  assert.match(html, /模型调用 1\/4/);
  assert.match(html, /等待可用模型渠道/);
  assert.match(html, /错误位置：software\/basic_information\/search/);
  assert.match(html, /aria-label="暂停索引"/);
  assert.match(html, /aria-label="取消索引"/);
  assert.match(html, /aria-label="展开任务详情"/);
  assert.doesNotMatch(html, /任务已停在确定点/);
});

test("resource index aggregate is rebuilt from the complete refreshed run snapshot", () => {
  const activity = activityFixture();
  const first = activity.run_progress[0];
  assert.ok(first);
  const second = {
    ...first,
    run_id: "run-2",
    entry_id: "entry-2",
    status: "completed",
    completed_steps: first.total_steps,
    progress_basis_points: 10_000,
  } as const;
  activity.batch = { ...activity.batch, resource_count: 2 };
  activity.progress = {
    ...activity.progress,
    total_count: 2,
    completed_count: 0,
    active_count: 2,
    progress_basis_points: 9_999,
  };
  activity.run_progress = [{ ...first, progress_basis_points: 2_000 }, second];

  assert.deepEqual(aggregateResourceIndexSnapshot(activity), {
    totalCount: 2,
    completedCount: 1,
    failedCount: 0,
    cancelledCount: 0,
    activeCount: 1,
    waitingCount: 0,
    progressBasisPoints: 6_000,
  });
});

test("resource packages append durable item progress without inventing hidden items", () => {
  const activity = {
    ...activityFixture(),
    item_progress_total_count: 2,
    item_progress: [
      {
        run_id: "run-1",
        entry_id: "entry-1",
        ordinal: 0,
        item_id: null,
        display_name: "",
        relative_path: null,
        containing_group: null,
        status: "queued",
        current_stage_id: "queued",
        current_stage_label: "等待执行",
        total_steps: 5,
        completed_steps: 0,
        progress_basis_points: 0,
        waiting_reason: "resource.index_queued",
        last_feedback_code: null,
        exact_error_path: null,
        updated_at_unix_ms: 119,
      },
      {
        run_id: "run-1",
        entry_id: "entry-1",
        ordinal: 1,
        item_id: "item-readme",
        display_name: "README.md",
        relative_path: "docs/README.md",
        containing_group: "Documentation",
        status: "running",
        current_stage_id: "fact-research",
        current_stage_label: "事实研究",
        total_steps: 5,
        completed_steps: 2,
        progress_basis_points: 4_600,
        waiting_reason: null,
        last_feedback_code: "resource.index_attempt_running",
        exact_error_path: null,
        updated_at_unix_ms: 120,
      },
    ],
  } as ResourceManagerIndexBatchActivity;

  const html = renderActivityPanel(activity);

  assert.match(html, /资源项进度显示 2 \/ 共 2/);
  assert.match(html, />资源项 1<\/strong>/);
  assert.match(html, /aria-label="资源项 1 进度 0%"/);
  assert.match(html, /README\.md/);
  assert.match(html, /docs\/README\.md · 归属 Documentation/);
  assert.match(html, /title="docs\/README\.md · 归属 Documentation"/);
  assert.match(html, /aria-label="item-readme 进度 46%"/);
  assert.match(html, /事实研究/);
});

test("representative snapshot renders four package rows and one nested item group", () => {
  const activity = activityFixture();
  const baseRun = activity.run_progress[0];
  assert.ok(baseRun);
  const statuses = [
    "running",
    "waiting_for_channel",
    "completed",
    "queued",
  ] as const;
  activity.batch = { ...activity.batch, resource_count: 4 };
  activity.progress = {
    ...activity.progress,
    total_count: 4,
    completed_count: 1,
    active_count: 1,
    waiting_count: 2,
  };
  activity.run_progress = statuses.map((status, index) => ({
    ...baseRun,
    run_id: `run-${index + 1}`,
    entry_id: `entry-${index + 1}`,
    status,
    progress_basis_points:
      status === "completed" ? 10_000 : status === "running" ? 4_300 : 0,
    waiting_reason:
      index === 1 ? "resource.index_model_still_processing" : null,
  }));
  activity.item_progress_total_count = 3;
  activity.item_progress = [1, 2, 3].map((ordinal) => ({
    run_id: "run-1",
    entry_id: "entry-1",
    ordinal,
    item_id: `item-${ordinal}`,
    display_name: `资源项 ${ordinal}`,
    relative_path: `docs/item-${ordinal}.md`,
    containing_group: "文档",
    status: ordinal === 1 ? "completed" : "running",
    current_stage_id: "fact-research",
    current_stage_label: ordinal === 1 ? "已写入" : "事实研究",
    total_steps: 5,
    completed_steps: ordinal === 1 ? 5 : 2,
    progress_basis_points: ordinal === 1 ? 10_000 : 4_000,
    waiting_reason: null,
    last_feedback_code: null,
    exact_error_path: null,
    updated_at_unix_ms: 120 + ordinal,
  }));

  const html = renderActivityPanel(activity);

  assert.equal(
    [...html.matchAll(/class="resource-index-activity__package"/g)].length,
    4,
  );
  assert.equal(
    [...html.matchAll(/class="resource-index-activity__item-name"/g)].length,
    3,
  );
  assert.equal(
    [...html.matchAll(/class="resource-index-activity__items"/g)].length,
    1,
  );
  assert.doesNotMatch(html, /resource-index-activity__feedback/);
});

test("normal model generation is a quiet status without retry countdown announcements", () => {
  const activity = activityFixture({
    waitingReason: "resource.index_model_still_processing",
  });
  const html = renderActivityPanel(activity);

  assert.match(html, /模型正在生成完整输出，完成后会自动更新/);
  assert.doesNotMatch(html, /工作台任务尚未返回完整输出/);
  assert.doesNotMatch(html, /下次恢复/);
  assert.doesNotMatch(html, /预计[^<]*再次尝试/);
  assert.doesNotMatch(html, /aria-live="polite"/);
});

test("direct Stage 1 progress reuses the parent activity without warning notices", () => {
  const stages = [
    ["resource.stage1_direct.boundary", "识别资源边界"],
    ["resource.stage1_direct.research", "研究资源事实"],
    ["resource.stage1_direct.verification", "独立核查事实"],
    ["resource.stage1_direct.review_ready", "等待人工审核"],
  ] as const;

  for (const [feedbackCode, expectedLabel] of stages) {
    const activity = activityFixture({ waitingReason: feedbackCode });
    const html = renderActivityPanel(activity);

    assert.match(html, new RegExp(expectedLabel));
    assert.equal(resourceIndexActivityNotice(activity), null);
    assert.match(html, /aria-label="暂停索引"/);
    assert.match(html, /aria-label="取消索引"/);
  }
});

test("pause guidance follows the current control state and suppresses stale waiting text", () => {
  const paused = activityFixture({
    controlState: "paused",
    waitingReason: "resource.index_model_still_processing",
  });
  const pausedHtml = renderActivityPanel(paused);
  const activeHtml = renderActivityPanel(activityFixture());

  assert.match(pausedHtml, /任务已停在确定点/);
  assert.doesNotMatch(pausedHtml, /模型正在生成完整输出/);
  assert.doesNotMatch(activeHtml, /任务已停在确定点/);
});

test("model call labels use each run's frozen attempt limit", () => {
  const activity = activityFixture();
  const run = activity.run_progress[0];
  assert.ok(run);
  activity.run_progress[0] = { ...run, max_attempts: 3 };
  const html = renderToStaticMarkup(
    <ResourceIndexActivityPanel
      snapshot={{
        result: activityResult(activity),
        loading: false,
        refreshing: false,
        controllingBatchId: null,
        confirmingRunId: null,
        error: null,
      }}
      onControl={async () => controlResult(activity)}
      onConfirmClassification={async () => {
        throw new Error("not used");
      }}
    />,
  );

  assert.match(html, /模型调用 1\/3/);
  assert.doesNotMatch(html, /模型调用 1\/4/);
});

test("missing model checkpoints distinguish queued work from attempted work", () => {
  const activity = activityFixture();
  const queued = {
    ...activity,
    batch: { ...activity.batch, status: "queued" },
    progress: {
      ...activity.progress,
      status: "queued",
      active_count: 0,
      waiting_count: 1,
      progress_basis_points: 0,
    },
    run_progress: activity.run_progress.map((run) => ({
      ...run,
      status: "queued",
      completed_steps: 0,
      progress_basis_points: 0,
      attempt_count: 0,
    })),
    run_checkpoints: [],
  } as ResourceManagerIndexBatchActivity;

  const queuedHtml = renderActivityPanel(queued);

  assert.match(queuedHtml, /当前执行：尚未生成模型调用检查点/);
  assert.match(queuedHtml, /恢复检查点：等待首个可执行节点/);
  assert.match(queuedHtml, /模型调用 尚未开始/);

  const attempted = {
    ...activity,
    run_checkpoints: [],
  } as ResourceManagerIndexBatchActivity;

  const attemptedHtml = renderActivityPanel(attempted);

  assert.match(attemptedHtml, /当前执行：模型调用检查点不可用/);
  assert.match(attemptedHtml, /恢复检查点：检查点不可用/);
  assert.match(attemptedHtml, /模型调用 调用检查点不可用/);
  assert.doesNotMatch(attemptedHtml, /模型调用 尚未开始/);
  assert.doesNotMatch(attemptedHtml, /等待首个可执行节点/);

  const direct = {
    ...attempted,
    batch: {
      ...attempted.batch,
      engine_selector: "stage1_direct_v1",
    },
  } as ResourceManagerIndexBatchActivity;
  const directHtml = renderActivityPanel(direct);

  assert.match(directHtml, /当前执行：由 LLM 工作台智能体执行/);
  assert.match(directHtml, /执行详情：请在 LLM 工作台智能体中查看/);
  assert.match(directHtml, /智能体运行 工作台处理中/);
  assert.doesNotMatch(directHtml, /调用检查点不可用/);
});

test("terminal activity prefers failure feedback over a stale waiting reason", () => {
  const activity = activityFixture();
  const failed = {
    ...activity,
    batch: { ...activity.batch, status: "failed" },
    progress: {
      ...activity.progress,
      status: "failed",
      failed_count: 1,
      active_count: 0,
      current_run_id: null,
      current_entry_id: null,
      current_stage_id: null,
      current_stage_label: null,
      waiting_reason: null,
      last_feedback_code: "resource.index_storage_unavailable",
    },
    run_progress: activity.run_progress.map((run) => ({
      ...run,
      status: "failed",
      waiting_reason: "resource.index_model_still_processing",
      last_feedback_code: "resource.index_storage_unavailable",
      next_retry_at_unix_ms: null,
    })),
  } as ResourceManagerIndexBatchActivity;

  const html = renderActivityPanel(failed);

  assert.match(html, /索引存储暂不可用/);
  assert.doesNotMatch(html, /工作台任务尚未返回完整输出/);
});

test("terminal accepted checkpoints are presented as the last durable model state", () => {
  const activity = activityFixture();
  const failed = {
    ...activity,
    batch: { ...activity.batch, status: "failed" },
    progress: {
      ...activity.progress,
      status: "failed",
      failed_count: 1,
      active_count: 0,
      current_run_id: null,
      current_entry_id: null,
      current_stage_id: null,
      current_stage_label: null,
    },
    run_progress: activity.run_progress.map((run) => ({
      ...run,
      status: "failed",
      next_retry_at_unix_ms: null,
    })),
  } as ResourceManagerIndexBatchActivity;

  const html = renderActivityPanel(failed);

  assert.match(html, /最后持久模型状态：模型结果已写入检查点/);
  assert.doesNotMatch(html, /工作台任务已接收，正在等待完整输出/);
});

test("staged web search separates the active action from the retained identity receipt", () => {
  const activity = activityFixture();
  const run = activity.run_progress[0];
  const checkpoint = activity.run_checkpoints[0];
  assert.ok(run);
  assert.ok(checkpoint);
  activity.progress = {
    ...activity.progress,
    current_stage_id: "search_fact_query",
    current_stage_label: "Search fact evidence",
    last_feedback_code: "resource.index_execution_interrupted",
  };
  activity.run_progress[0] = {
    ...run,
    current_stage_id: "search_fact_query",
    current_stage_label: "Search fact evidence",
    total_steps: 2,
    completed_steps: 1,
    last_feedback_code: "resource.index_invocation_resuming",
  };
  activity.run_checkpoints[0] = {
    ...checkpoint,
    invocation_phase: "accepted",
    step_id: "attempt-1-staged-identity-gate-item-001",
    current_action_kind: "web_search",
    current_action_step_id: "attempt-1-staged-search-1",
    invocation_matches_current_action: false,
    web_search_failure_count: 1,
    web_search_failure_limit: 3,
    pipeline_id: "resource.fact_stage",
    pipeline_display_name: "Search fact evidence",
    node_id: "search_fact_query",
    completed_steps: 1,
  };

  const html = renderActivityPanel(activity);

  assert.match(html, /当前执行：正在搜索事实证据/);
  assert.match(html, /事实搜索失败次数 1\/3/);
  assert.match(html, /上一模型回执：模型结果已写入检查点/);
  assert.match(html, /step attempt-1-staged-search-1/);
  assert.match(html, /模型调用 无活动调用 · 上一回执 1\/4/);
  assert.match(html, /正在从最近确定检查点继续/);
  assert.doesNotMatch(html, /工作台任务已接收，正在等待完整输出/);
  assert.doesNotMatch(html, /上次运行中断，等待从检查点恢复/);
});

test("resource rows prefer an open batch over a newer terminal history row", () => {
  const active = activityFixture();
  const activeRun = active.run_progress[0];
  assert.ok(activeRun);
  active.run_progress[0] = {
    ...activeRun,
    current_stage_id: "active-stage",
    current_stage_label: "当前活动批次",
    updated_at_unix_ms: 100,
  };

  const terminal = terminalActivityFixture();
  const terminalRun = terminal.run_progress[0];
  assert.ok(terminalRun);
  terminal.batch = { ...terminal.batch, batch_id: "batch-old" };
  terminal.progress = {
    ...terminal.progress,
    batch_id: "batch-old",
    control: { ...terminal.progress.control, batch_id: "batch-old" },
  };
  terminal.run_progress[0] = {
    ...terminalRun,
    batch_id: "batch-old",
    run_id: "run-old",
    current_stage_id: "terminal-stage",
    current_stage_label: "旧终态",
    updated_at_unix_ms: 500,
  };

  const result = activityResult(active);
  const selected = resourceRunProgressByEntry({
    result: { ...result, activities: [terminal, active] },
    loading: false,
    refreshing: false,
    controllingBatchId: null,
    confirmingRunId: null,
    error: null,
  }).get("entry-1");

  assert.equal(selected?.current_stage_label, "当前活动批次");
});

test("idle resource index activity remains visible instead of hiding the workflow", () => {
  const html = renderToStaticMarkup(
    <ResourceIndexActivityPanel
      snapshot={{
        result: {
          activities: [],
          snapshot_revision: 1,
          unchanged: false,
          has_active_work: false,
          recommended_poll_after_ms: 5_000,
          loaded_at_unix_ms: 10,
        },
        loading: false,
        refreshing: false,
        controllingBatchId: null,
        confirmingRunId: null,
        error: null,
      }}
      onControl={async () => {
        throw new Error("not used");
      }}
      onConfirmClassification={async () => {
        throw new Error("not used");
      }}
    />,
  );

  assert.match(html, /aria-label="索引任务"/);
  assert.match(html, />暂无索引任务</);
});

test("paused resource index activity offers resume without pretending to run", () => {
  const activity = activityFixture({ controlState: "paused" });
  const html = renderToStaticMarkup(
    <ResourceIndexActivityPanel
      snapshot={{
        result: activityResult(activity),
        loading: false,
        refreshing: false,
        controllingBatchId: null,
        confirmingRunId: null,
        error: null,
      }}
      onControl={async () => controlResult(activity)}
      onConfirmClassification={async () => {
        throw new Error("not used");
      }}
    />,
  );

  assert.equal(resourceIndexActivityStateLabel(activity), "已暂停");
  assert.deepEqual(resourceIndexActivityControlAvailability(activity), {
    canPause: false,
    canResume: true,
    canCancel: true,
  });
  assert.match(html, /aria-label="继续索引"/);
  assert.doesNotMatch(html, /aria-label="暂停索引"/);
  assert.match(html, /aria-label="取消索引"/);
});

test("cancel-requested activity allows an idempotent cancellation retry", () => {
  const activity = activityFixture({ controlState: "cancel_requested" });
  const html = renderToStaticMarkup(
    <ResourceIndexActivityPanel
      snapshot={{
        result: activityResult(activity),
        loading: false,
        refreshing: false,
        controllingBatchId: null,
        confirmingRunId: null,
        error: null,
      }}
      onControl={async () => controlResult(activity)}
      onConfirmClassification={async () => {
        throw new Error("not used");
      }}
    />,
  );

  assert.equal(resourceIndexActivityStateLabel(activity), "正在取消");
  assert.match(html, /aria-label="重新请求取消索引"/);
  assert.doesNotMatch(html, /aria-label="暂停索引"/);
  assert.doesNotMatch(html, /aria-label="继续索引"/);
});

test("terminal failure overrides a historical cancel request", () => {
  const cancelling = activityFixture({ controlState: "cancel_requested" });
  const failed = {
    ...cancelling,
    batch: { ...cancelling.batch, status: "failed" },
    progress: {
      ...cancelling.progress,
      status: "failed",
      active_count: 0,
      waiting_count: 0,
      current_run_id: null,
      current_entry_id: null,
      current_stage_id: null,
      current_stage_label: null,
    },
    run_progress: cancelling.run_progress.map((run) => ({
      ...run,
      status: "failed" as const,
      next_retry_at_unix_ms: null,
    })),
  } as ResourceManagerIndexBatchActivity;
  const html = renderActivityPanel(failed);

  assert.equal(resourceIndexActivityTerminalStatus(failed), "failed");
  assert.equal(resourceIndexActivityIsLive(failed), false);
  assert.equal(resourceIndexActivityStateLabel(failed), "失败");
  assert.deepEqual(resourceIndexActivityControlAvailability(failed), {
    canPause: false,
    canResume: false,
    canCancel: false,
  });
  assert.match(html, />失败</);
  assert.doesNotMatch(html, /正在取消/);
  assert.doesNotMatch(html, /aria-label="暂停索引"/);
  assert.doesNotMatch(html, /aria-label="继续索引"/);
  assert.doesNotMatch(html, /aria-label="取消索引"/);
  assert.doesNotMatch(html, /aria-label="重新请求取消索引"/);
  assert.equal(
    resourceIndexControlResultLabel({
      ...controlResult(failed),
      disposition: "already_applied",
    }),
    "任务已经失败，本次操作未重复执行",
  );
});

test("an explicit batch selection wins when two live batches are present", () => {
  const first = activityFixture();
  const secondBase = activityFixture();
  const second = {
    ...secondBase,
    batch: { ...secondBase.batch, batch_id: "batch-2" },
    progress: {
      ...secondBase.progress,
      batch_id: "batch-2",
      current_entry_id: "entry-2",
      control: {
        ...secondBase.progress.control,
        batch_id: "batch-2",
      },
    },
    run_progress: secondBase.run_progress.map((run) => ({
      ...run,
      batch_id: "batch-2",
      entry_id: "entry-2",
    })),
  } as ResourceManagerIndexBatchActivity;

  assert.equal(
    resolveResourceIndexActivitySelection([first, second], "batch-2")?.batch
      .batch_id,
    "batch-2",
  );
  const html = renderToStaticMarkup(
    <ResourceIndexActivityPanel
      snapshot={{
        result: {
          ...activityResult(first),
          activities: [first, second],
          has_active_work: true,
        },
        loading: false,
        refreshing: false,
        controllingBatchId: null,
        confirmingRunId: null,
        error: null,
      }}
      entryNames={
        new Map([
          ["entry-1", "旧批次资源"],
          ["entry-2", "所选批次资源"],
        ])
      }
      selectedBatchId="batch-2"
      onSelectedBatchIdChange={() => undefined}
      onControl={async () => controlResult(second)}
      onConfirmClassification={async () => {
        throw new Error("not used");
      }}
    />,
  );

  assert.match(html, /当前资源包：所选批次资源/);
  assert.doesNotMatch(html, /当前资源包：旧批次资源/);
});

test("terminal resource index activity does not offer lifecycle controls", () => {
  const activity = terminalActivityFixture();
  const html = renderToStaticMarkup(
    <ResourceIndexActivityPanel
      snapshot={{
        result: activityResult(activity),
        loading: false,
        refreshing: false,
        controllingBatchId: null,
        confirmingRunId: null,
        error: null,
      }}
      onControl={async () => controlResult(activity)}
      onConfirmClassification={async () => {
        throw new Error("not used");
      }}
    />,
  );

  assert.match(html, />已完成</);
  assert.match(html, /批次路由：默认模型解析结果 · channel-a \/ model-a/);
  assert.match(html, /当前执行：任务已结束，无活动模型调用/);
  assert.match(html, /恢复检查点：无需恢复/);
  assert.doesNotMatch(html, /检查点不可用/);
  assert.doesNotMatch(html, /aria-label="暂停索引"/);
  assert.doesNotMatch(html, /aria-label="继续索引"/);
  assert.doesNotMatch(html, /aria-label="取消索引"/);
});

test("exhausted resource failures stop and expose the manual retry decision", () => {
  const activity = activityFixture({
    exactErrorPath: "response",
  });
  const failed = {
    ...activity,
    batch: { ...activity.batch, status: "failed" },
    progress: {
      ...activity.progress,
      status: "failed",
      active_count: 0,
      waiting_count: 0,
      current_run_id: null,
      current_entry_id: null,
      current_stage_id: null,
      current_stage_label: null,
    },
    run_progress: activity.run_progress.map((run) => ({
      ...run,
      status: "failed",
      attempt_count: 3,
      max_attempts: 3,
      next_retry_at_unix_ms: null,
    })),
    run_checkpoints: activity.run_checkpoints.map((checkpoint) => ({
      ...checkpoint,
      step_id: `${checkpoint.step_id}-repair-2`,
      model_call_number: 3,
    })),
  } as ResourceManagerIndexBatchActivity;
  const html = renderToStaticMarkup(
    <ResourceIndexActivityPanel
      snapshot={{
        result: activityResult(failed),
        loading: false,
        refreshing: false,
        controllingBatchId: null,
        confirmingRunId: null,
        error: null,
      }}
      onControl={async () => controlResult(failed)}
      onConfirmClassification={async () => {
        throw new Error("not used");
      }}
    />,
  );

  assert.match(html, /本阶段模型调用已达 3 次/);
  assert.match(html, /attempt-1-network-basic-information-repair-2/);
  assert.match(html, /重新索引所选/);
  assert.doesNotMatch(html, /aria-label="暂停索引"/);
  assert.doesNotMatch(html, /aria-label="继续索引"/);
  assert.doesNotMatch(html, /aria-label="取消索引"/);
});

test("pending classification exposes rationale and frozen named pipeline choices", () => {
  const activity = classificationConfirmationActivityFixture();
  const html = renderToStaticMarkup(
    <ResourceIndexActivityPanel
      snapshot={{
        result: activityResult(activity),
        loading: false,
        refreshing: false,
        controllingBatchId: null,
        confirmingRunId: null,
        error: null,
      }}
      entryNames={new Map([["entry-1", "Research bundle"]])}
      onControl={async () => controlResult(activity)}
      onConfirmClassification={async () => {
        throw new Error("not submitted during SSR");
      }}
    />,
  );

  assert.match(html, /aria-label="待确认资源分类"/);
  assert.match(html, /Local evidence matches more than one document type/);
  assert.match(
    html,
    /Document research \(resource\.index_pipeline\.document v1\)/,
  );
  assert.match(html, /请选择分类管道/);
  assert.match(html, /6 个资源项待确认/);
  assert.match(html, /1 项等待分类确认/);
  assert.match(html, /aria-label="item-1 进度 0%"/);
  assert.match(html, />确认并继续</);
});

test("activity fingerprint changes only with durable activity revisions", () => {
  const activity = activityFixture();
  const first = activityResult(activity);
  const laterObservation = { ...first, loaded_at_unix_ms: 999 };
  assert.equal(
    resourceIndexActivityFingerprint(first),
    resourceIndexActivityFingerprint(laterObservation),
  );

  const changed = activityFixture({ runRevision: 8 });
  assert.notEqual(
    resourceIndexActivityFingerprint(first),
    resourceIndexActivityFingerprint(activityResult(changed)),
  );

  const changedRoute = activityFixture();
  const checkpoint = changedRoute.run_checkpoints[0];
  assert.ok(checkpoint);
  changedRoute.run_checkpoints[0] = {
    ...checkpoint,
    frozen_route: {
      ...checkpoint.frozen_route,
      model_id: "model-b",
    },
  };
  assert.notEqual(
    resourceIndexActivityFingerprint(first),
    resourceIndexActivityFingerprint(activityResult(changedRoute)),
  );

  const changedSearchFailure = activityFixture();
  const searchCheckpoint = changedSearchFailure.run_checkpoints[0];
  assert.ok(searchCheckpoint);
  changedSearchFailure.run_checkpoints[0] = {
    ...searchCheckpoint,
    current_action_kind: "web_search",
    invocation_matches_current_action: false,
    web_search_failure_count: 1,
    web_search_failure_limit: 3,
  };
  assert.notEqual(
    resourceIndexActivityFingerprint(first),
    resourceIndexActivityFingerprint(activityResult(changedSearchFailure)),
  );
});

test("resource index notices separate passive waits, operator action, and failure", () => {
  const waiting = activityFixture({
    waitingReason: "resource.index_model_still_processing",
  });
  const waitingNotice = resourceIndexActivityNotice(waiting);
  assert.equal(waitingNotice?.kind, "normal_wait");

  const retryMoved = activityFixture({
    waitingReason: "resource.index_model_still_processing",
    runRevision: 8,
  });
  const retryRun = retryMoved.run_progress[0];
  assert.ok(retryRun);
  retryMoved.run_progress[0] = {
    ...retryRun,
    next_retry_at_unix_ms: 80_000,
    updated_at_unix_ms: 70_000,
  };
  assert.equal(
    resourceIndexActivityNotice(retryMoved)?.semanticKey,
    waitingNotice?.semanticKey,
  );

  const externalWait = activityFixture({
    waitingReason: "resource.index_external_evidence_still_processing",
  });
  assert.equal(resourceIndexActivityNotice(externalWait)?.kind, "normal_wait");

  const actionRequired = activityFixture({
    waitingReason: "resource.index_waiting_for_default_model",
  });
  assert.equal(
    resourceIndexActivityNotice(actionRequired)?.kind,
    "action_required",
  );

  const failed = activityFixture({
    waitingReason: "resource.index_model_still_processing",
  });
  failed.batch = { ...failed.batch, status: "failed" };
  failed.progress = {
    ...failed.progress,
    status: "failed",
    waiting_reason: "resource.index_model_still_processing",
    last_feedback_code: "resource.index_storage_unavailable",
  };
  failed.run_progress = failed.run_progress.map((run) => ({
    ...run,
    status: "failed",
    last_feedback_code: "resource.index_storage_unavailable",
  }));
  assert.equal(resourceIndexActivityNotice(failed)?.kind, "failure");
  assert.deepEqual(resourceIndexActivityNotices(activityResult(failed)), [
    resourceIndexActivityNotice(failed),
  ]);
});

test("settled pause and resume feedback do not survive as activity notices", () => {
  for (const feedbackCode of [
    "resource.index_paused",
    "resource.index_resumed",
    "resource.index_completed",
  ]) {
    const activity = activityFixture({ controlState: "paused" });
    activity.progress = {
      ...activity.progress,
      waiting_reason: null,
      last_feedback_code: feedbackCode,
    };
    activity.run_progress = activity.run_progress.map((run) => ({
      ...run,
      waiting_reason: null,
      last_feedback_code: feedbackCode,
    }));
    assert.equal(resourceIndexActivityNotice(activity), null);
  }

  const pausedWithStaleWait = activityFixture({
    controlState: "paused",
    waitingReason: "resource.index_model_still_processing",
  });
  assert.equal(resourceIndexActivityNotice(pausedWithStaleWait), null);
});

function activityFixture(
  options: Readonly<{
    controlState?: "active" | "paused" | "cancel_requested";
    controlRevision?: number;
    waitingReason?: string | null;
    exactErrorPath?: string | null;
    runRevision?: number;
  }> = {},
): ResourceManagerIndexBatchActivity {
  const controlState = options.controlState ?? "active";
  const controlRevision = options.controlRevision ?? 3;
  const waitingReason = options.waitingReason ?? null;
  const exactErrorPath = options.exactErrorPath ?? null;
  const status = controlState === "paused" ? "waiting_for_channel" : "running";
  const control = {
    batch_id: "batch-1",
    state: controlState,
    revision: controlRevision,
    last_feedback_code: waitingReason,
    updated_at_unix_ms: 100,
  } as const;
  return {
    batch: {
      batch_id: "batch-1",
      status,
      resource_count: 4,
      created_at_unix_ms: 100,
      updated_at_unix_ms: 100,
    },
    progress: {
      batch_id: "batch-1",
      status,
      control,
      total_count: 4,
      completed_count: 1,
      failed_count: exactErrorPath === null ? 0 : 1,
      cancelled_count: 0,
      active_count: controlState === "active" ? 1 : 0,
      waiting_count: controlState === "paused" ? 1 : 0,
      progress_basis_points: 3_200,
      current_run_id: "run-1",
      current_entry_id: "entry-1",
      current_stage_id: "network-basic-information",
      current_stage_label: "联网基本信息",
      waiting_reason: waitingReason,
      last_feedback_code: waitingReason,
      exact_error_path: exactErrorPath,
      updated_at_unix_ms: 100,
    },
    run_progress: [
      {
        run_id: "run-1",
        batch_id: "batch-1",
        entry_id: "entry-1",
        status,
        current_stage_id: "network-basic-information",
        current_stage_label: "联网基本信息",
        total_steps: 5,
        completed_steps: 2,
        progress_basis_points: 4_000,
        attempt_count: 1,
        max_attempts: 4,
        waiting_reason: waitingReason,
        last_feedback_code: waitingReason,
        next_retry_at_unix_ms: waitingReason === null ? null : 2_000,
        exact_error_path: exactErrorPath,
        revision: options.runRevision ?? 7,
        updated_at_unix_ms: 100,
      },
    ],
    item_progress_total_count: 0,
    item_progress: [],
    pipeline_id: "builtin.software",
    pipeline_version: 1,
    pipeline_fingerprint: "f".repeat(64),
    pipeline_display_name: "Software indexing",
    execution_route_state: "frozen",
    batch_frozen_route: {
      selection_kind: "default",
      channel_id: "channel-a",
      model_id: "model-a",
      definition_fingerprint: "d".repeat(64),
    },
    run_checkpoints: [
      {
        run_id: "run-1",
        invocation_phase: "accepted",
        invocation_generation: 1,
        step_id: "attempt-1-network-basic-information",
        model_call_number: 1,
        current_action_kind: "llm",
        current_action_step_id: "attempt-1-network-basic-information",
        invocation_matches_current_action: true,
        web_search_failure_count: null,
        web_search_failure_limit: null,
        pipeline_id: "builtin.software",
        pipeline_version: 1,
        pipeline_display_name: "Software indexing",
        plan_hash: "f".repeat(64),
        node_id: "network-basic-information",
        completed_steps: 2,
        frozen_route: {
          selection_kind: "default",
          channel_id: "channel-a",
          model_id: "model-a",
          definition_fingerprint: "d".repeat(64),
        },
      },
    ],
    pending_classification_confirmation_total_count: 0,
    pending_classification_confirmations: [],
  } as unknown as ResourceManagerIndexBatchActivity;
}

function renderActivityPanel(
  activity: ResourceManagerIndexBatchActivity,
): string {
  return renderToStaticMarkup(
    <ResourceIndexActivityPanel
      snapshot={{
        result: activityResult(activity),
        loading: false,
        refreshing: false,
        controllingBatchId: null,
        confirmingRunId: null,
        error: null,
      }}
      entryNames={new Map([["entry-1", "CPU-Z"]])}
      onControl={async () => controlResult(activity)}
      onConfirmClassification={async () => {
        throw new Error("not used");
      }}
    />,
  );
}

function activityResult(
  activity: ResourceManagerIndexBatchActivity,
  revision = 9,
): ResourceManagerIndexActivityLoadResult {
  return {
    activities: [activity],
    snapshot_revision: revision,
    unchanged: false,
    has_active_work: resourceIndexActivityIsLive(activity),
    recommended_poll_after_ms: 2_000,
    loaded_at_unix_ms: 100,
  };
}

function terminalActivityFixture(): ResourceManagerIndexBatchActivity {
  const activity = activityFixture();
  return {
    ...activity,
    batch: { ...activity.batch, status: "completed" },
    progress: {
      ...activity.progress,
      status: "completed",
      completed_count: activity.progress.total_count,
      active_count: 0,
      waiting_count: 0,
      progress_basis_points: 10_000,
      current_run_id: null,
      current_entry_id: null,
      current_stage_id: null,
      current_stage_label: null,
    },
    run_progress: activity.run_progress.map((run) => ({
      ...run,
      status: "completed",
      completed_steps: run.total_steps,
      progress_basis_points: 10_000,
      waiting_reason: null,
      next_retry_at_unix_ms: null,
    })),
    run_checkpoints: [],
  };
}

function classificationConfirmationActivityFixture(): ResourceManagerIndexBatchActivity {
  const activity = activityFixture({
    waitingReason: "resource.index_waiting_for_confirmation",
  });
  return {
    ...activity,
    batch: { ...activity.batch, status: "waiting_for_channel" },
    progress: {
      ...activity.progress,
      status: "waiting_for_channel",
      active_count: 0,
      waiting_count: 1,
      waiting_reason: "resource.index_waiting_for_confirmation",
      last_feedback_code: "resource.index_waiting_for_confirmation",
    },
    run_progress: activity.run_progress.map((run) => ({
      ...run,
      status: "waiting_for_channel",
      waiting_reason: "resource.index_waiting_for_confirmation",
      last_feedback_code: "resource.index_waiting_for_confirmation",
      next_retry_at_unix_ms: null,
    })),
    pending_classification_confirmation_total_count: 6,
    pending_classification_confirmations: [
      {
        batch_id: "batch-1",
        run_id: "run-1",
        entry_id: "entry-1",
        expected_progress_revision: 7,
        expected_control_revision: 3,
        pipeline_options: [
          {
            pipeline_id: "resource.index_pipeline.document",
            pipeline_version: 1,
            classification_id: "resource.document",
            display_name: "Document research",
          },
        ],
        items: [
          {
            item_id: "item-1",
            confidence_basis_points: 4_200,
            rationale: "Local evidence matches more than one document type.",
            suggested_pipeline: null,
          },
        ],
      },
    ],
  };
}

function controlResult(
  activity: ResourceManagerIndexBatchActivity,
): ResourceManagerIndexControlResult {
  return {
    disposition: "applied",
    control: activity.progress.control,
    progress: activity.progress,
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((accept) => {
    resolve = accept;
  });
  return { promise, resolve };
}

async function settlePromises(): Promise<void> {
  for (let index = 0; index < 6; index += 1) await Promise.resolve();
}
