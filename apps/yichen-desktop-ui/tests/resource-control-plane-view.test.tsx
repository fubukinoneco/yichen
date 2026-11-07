import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import type {
  ResourceControlPlaneDetail,
  ResourceControlPlaneSummary,
  ResourceStage2Session,
  ResourceTaskProjection,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  executeResourceStage2TaskAction,
  initialResourceControlPlaneResourceFilter,
  initialResourceControlPlaneTaskFilter,
  type ResourceControlPlaneController,
  resourceStage2TaskAction,
  resourceStage2TaskActions,
} from "../src/components/resources/resource-control-plane-controller.js";
import { ResourceControlPlaneView } from "../src/components/resources/resource-control-plane-view.js";
import { ResourceKnowledgePage } from "../src/components/resources/resource-knowledge-page.js";
import { ResourceKnowledgePipelinePage } from "../src/components/resources/resource-knowledge-pipeline-page.js";
import type { ResourceManagerRuntimePort } from "../src/platform/resource-manager-runtime.js";

const summary = {
  owner_id: "owner-a",
  resource_id: 41,
  projection_revision: 7,
  facts_state: "published",
  information_state: "review",
  knowledge_state: "published",
  complete: false,
  action_required: true,
  task_states: ["review", "running"],
  task_stages: ["stage2", "stage3"],
  task_count: 2,
  updated_at_unix_ms: 1_700_000_000_000,
} satisfies ResourceControlPlaneSummary;

const stage2Task = {
  task_id: "stage2-item-a",
  owner_id: "owner-a",
  resource_id: 41,
  stage: "stage2",
  subject: { kind: "item", item_id: "item-a" },
  source_kind: "stage2_session",
  source_id: "session-stage2-a",
  source_revision: 3,
  generation: 2,
  state: "review",
  attention: "user_action",
  progress: { completed_units: 3, total_units: 3, basis_points: 10_000 },
  dependency: { kind: "independent" },
  source_fence: {
    observed_sha256: null,
    current_sha256: null,
    verification: "missing",
  },
  review_id: "review-stage2-a",
  error_code: null,
  updated_at_unix_ms: 1_700_000_000_000,
} satisfies ResourceTaskProjection;

const stage3Task = {
  ...stage2Task,
  task_id: "stage3-file-a",
  stage: "stage3",
  subject: { kind: "file", entry_id: "entry-text-a" },
  source_kind: "stage3_session",
  source_id: "session-stage3-a",
  state: "running",
  attention: "none",
  progress: { completed_units: 1, total_units: 4, basis_points: 2_500 },
  review_id: null,
} satisfies ResourceTaskProjection;

const detail = {
  summary,
  rollup: {
    owner_id: "owner-a",
    resource_id: 41,
    projection_revision: 7,
    facts: {
      basis: {} as ResourceControlPlaneDetail["rollup"]["facts"]["basis"],
      required_unit_count: 4,
      pending_unit_count: 0,
      publishing_unit_count: 0,
      verified_receipt_count: 4,
    },
    information: {
      basis: {} as ResourceControlPlaneDetail["rollup"]["information"]["basis"],
      roster_sha256: null,
      roster_item_count: 2,
      non_published_item_count: 1,
      published_item_count: 1,
      missing_item_count: 0,
    },
    knowledge: {
      basis: {
        state: "published",
      } as ResourceControlPlaneDetail["rollup"]["knowledge"]["basis"],
      corpus_id: "test-corpus-41",
      corpus_version: 3,
      candidate_manifest_sha256: "a".repeat(64),
      test_only: true,
    },
    complete: false,
    updated_at_unix_ms: 1_700_000_000_000,
  },
  tasks: [stage2Task, stage3Task],
} satisfies ResourceControlPlaneDetail;

function controller(
  overrides: Partial<ResourceControlPlaneController> = {},
): ResourceControlPlaneController {
  return {
    ownerId: "owner-a",
    resourceFilter: initialResourceControlPlaneResourceFilter,
    taskFilter: initialResourceControlPlaneTaskFilter,
    resources: [summary],
    resourceState: "ready",
    resourceError: null,
    resourceNextCursor: null,
    tasks: [stage2Task, stage3Task],
    taskState: "ready",
    taskError: null,
    taskNextCursor: null,
    selectedResourceId: 41,
    selectedDetail: detail,
    detailState: "ready",
    detailError: null,
    detailsByResourceId: new Map([[41, detail]]),
    summaryByResourceId: new Map([[41, summary]]),
    stage2SessionsByTaskId: new Map(),
    stage2ActionsByTaskId: new Map(),
    setResourceFilter: () => undefined,
    setTaskFilter: () => undefined,
    selectResource: () => undefined,
    loadDetail: async () => detail,
    refreshResources: async () => undefined,
    refreshTasks: async () => undefined,
    refreshAll: async () => undefined,
    loadMoreResources: async () => undefined,
    loadMoreTasks: async () => undefined,
    loadStage2TaskSession: async () => null,
    runStage2TaskAction: async () => undefined,
    ...overrides,
  };
}

test("renders Stage1 and Stage2 review truth without exposing legacy Stage3 review state", () => {
  const html = renderToStaticMarkup(
    <ResourceControlPlaneView
      controller={controller()}
      resourceNames={new Map([[41, "思想录"]])}
    />,
  );

  assert.match(html, /资源控制面/);
  assert.match(html, /思想录/);
  assert.match(html, /事实.*已发布/s);
  assert.match(html, /信息.*待审核/s);
  assert.match(html, /需要处理/);
  assert.doesNotMatch(html, /知识|test-corpus-41/);
  assert.doesNotMatch(html, /跨资源任务队列/);
  assert.doesNotMatch(html, /第二阶段 · 资源项 item-a/);
  assert.doesNotMatch(html, /第三阶段 · 文件 entry-text-a/);
});

test("renders retryable resource failure without reviving the removed task surface", () => {
  const html = renderToStaticMarkup(
    <ResourceControlPlaneView
      controller={controller({
        resources: [],
        resourceState: "error",
        resourceError: "三阶段资源状态读取失败",
        tasks: [],
        taskState: "error",
        taskError: "索引任务投影读取失败",
        selectedResourceId: null,
        selectedDetail: null,
      })}
    />,
  );

  assert.match(html, /三阶段资源状态读取失败/);
  assert.doesNotMatch(html, /索引任务投影读取失败/);
  assert.equal((html.match(/>重试</g) ?? []).length, 1);
});

test("database retrieval page exposes four modes without loading an entries table or settings", () => {
  const html = renderToStaticMarkup(
    <ResourceKnowledgePage
      runtime={{} as ResourceManagerRuntimePort}
      workspaceId="workspace-main"
      initialTarget={{
        display_name: "思想录",
        resource_id: 41,
        source_key: null,
      }}
    />,
  );

  assert.match(html, /aria-label="数据库检索测试"/);
  assert.match(html, /资源范围：思想录/);
  assert.match(html, /aria-label="直接权重" value="400"/);
  assert.doesNotMatch(html, /aria-label="数据库条目列表"|数据库切片分类设置/);
  assert.match(html, /直接/);
  assert.match(html, /语义/);
  assert.match(html, /向量/);
  assert.match(html, /混合/);
  assert.doesNotMatch(html, /TEST|test-corpus|候选清单|审核状态/);
});

test("database slice classifications expose a read-only generated canvas", () => {
  const html = renderToStaticMarkup(
    <ResourceKnowledgePipelinePage
      runtime={{} as ResourceManagerRuntimePort}
      onBack={() => undefined}
    />,
  );

  assert.match(html, /数据库切片分类/);
  assert.match(html, /data-readonly="true"/);
  assert.match(html, /aria-label="新增分类"/);
  assert.doesNotMatch(html, /textarea|提示词编辑|工具参数/);
});

function stage2ControlTask(
  sessionId: string,
  state: ResourceTaskProjection["state"],
  revision: number,
): ResourceTaskProjection {
  return {
    ...stage2Task,
    task_id: `stage2-session:${sessionId}`,
    source_id: sessionId,
    source_revision: revision,
    state,
    review_id: null,
    error_code: state === "failed" ? "resource.stage2.node_failed" : null,
  };
}

function stage2PackageTask(
  packageRunId: string,
  state: ResourceTaskProjection["state"],
  revision: number,
): ResourceTaskProjection {
  return {
    ...stage2Task,
    task_id: `stage2-package:${packageRunId}`,
    subject: { kind: "resource" },
    source_kind: "stage2_package_run",
    source_id: packageRunId,
    source_revision: revision,
    state,
    review_id: null,
    error_code: null,
  };
}

function stage2Session(
  task: ResourceTaskProjection,
  state: ResourceStage2Session["state"],
  nodes: ResourceStage2Session["nodes"] = [],
): ResourceStage2Session {
  if (task.subject.kind !== "item") throw new Error("expected item task");
  return {
    session_id: task.source_id,
    resource_id: task.resource_id,
    item_id: task.subject.item_id,
    revision: task.source_revision,
    state,
    nodes,
  } as ResourceStage2Session;
}

test("renders Stage2-only pause, resume, cancel, and exact-node retry controls in the resource detail surface", () => {
  const running = stage2ControlTask("101", "running", 7);
  const paused = stage2ControlTask("102", "waiting", 9);
  const failed = stage2ControlTask("103", "failed", 11);
  const ambiguous = stage2ControlTask("104", "failed", 13);
  const failedNode = {
    node_id: "node-exact",
    status: "failed",
    finalized: false,
    writer_run_id: "writer-run-1",
    attempt_count: 1,
    error_code: "resource.stage2.node_failed",
    revision: 2,
  } as const;
  const otherFailedNode = { ...failedNode, node_id: "node-ambiguous-a" };
  const sessions = new Map([
    [
      paused.task_id,
      {
        sourceId: paused.source_id,
        sourceRevision: paused.source_revision,
        state: "ready" as const,
        session: stage2Session(paused, "paused"),
        error: null,
      },
    ],
    [
      failed.task_id,
      {
        sourceId: failed.source_id,
        sourceRevision: failed.source_revision,
        state: "ready" as const,
        session: stage2Session(failed, "failed", [failedNode]),
        error: null,
      },
    ],
    [
      ambiguous.task_id,
      {
        sourceId: ambiguous.source_id,
        sourceRevision: ambiguous.source_revision,
        state: "ready" as const,
        session: stage2Session(ambiguous, "failed", [
          otherFailedNode,
          { ...otherFailedNode, node_id: "node-ambiguous-b" },
        ]),
        error: null,
      },
    ],
  ]);
  const controlDetail = {
    ...detail,
    tasks: [running, paused, failed, ambiguous, stage3Task],
  } satisfies ResourceControlPlaneDetail;
  const html = renderToStaticMarkup(
    <ResourceControlPlaneView
      controller={controller({
        tasks: controlDetail.tasks,
        selectedDetail: controlDetail,
        detailsByResourceId: new Map([[41, controlDetail]]),
        stage2SessionsByTaskId: sessions,
      })}
    />,
  );

  assert.equal((html.match(/aria-label="暂停第二阶段任务"/g) ?? []).length, 1);
  assert.equal((html.match(/aria-label="继续第二阶段任务"/g) ?? []).length, 1);
  assert.equal((html.match(/aria-label="取消第二阶段任务"/g) ?? []).length, 2);
  assert.equal(
    (html.match(/aria-label="重试失败节点 node-exact"/g) ?? []).length,
    1,
  );
  assert.doesNotMatch(html, /node-ambiguous-a|node-ambiguous-b/);
  assert.doesNotMatch(html, /暂停第三阶段|继续第三阶段|重试第三阶段/);
});

test("Stage2 cancel is offered only for cancellable nonterminal sessions", () => {
  const queued = stage2ControlTask("100", "queued", 5);
  const running = stage2ControlTask("101", "running", 7);
  const paused = stage2ControlTask("102", "waiting", 9);
  const failed = stage2ControlTask("103", "failed", 11);

  assert.deepEqual(
    resourceStage2TaskActions(queued, undefined).map((action) => action.kind),
    ["cancel"],
  );
  assert.deepEqual(
    resourceStage2TaskActions(running, undefined).map((action) => action.kind),
    ["pause", "cancel"],
  );
  assert.deepEqual(
    resourceStage2TaskActions(paused, stage2Session(paused, "paused")).map(
      (action) => action.kind,
    ),
    ["resume", "cancel"],
  );
  assert.deepEqual(resourceStage2TaskActions(failed, undefined), []);
});

test("Stage2 package task controls use the package revision without loading an item session", async () => {
  const staleTask = stage2PackageTask("package-a", "running", 7);
  const latestTask = { ...staleTask, source_revision: 8 };
  assert.deepEqual(
    resourceStage2TaskActions(latestTask, undefined).map(
      (candidate) => candidate.kind,
    ),
    ["pause", "cancel"],
  );

  const calls: Array<Readonly<{ kind: string; request?: unknown }>> = [];
  const runtime = {
    loadStage2Review: async () => {
      throw new Error("package control must not load an item session");
    },
    pauseStage2Package: async (request: unknown) => {
      calls.push({ kind: "pause", request });
      return {};
    },
  } as unknown as ResourceManagerRuntimePort;

  await executeResourceStage2TaskAction({
    task: staleTask,
    action: "pause",
    runtime,
    reloadDetail: async (resourceId) => {
      calls.push({ kind: "detail", request: resourceId });
      return { ...detail, tasks: [latestTask] };
    },
  });

  assert.deepEqual(calls, [
    { kind: "detail", request: 41 },
    {
      kind: "pause",
      request: { package_run_id: "package-a", expected_revision: 8 },
    },
  ]);
});

test("Stage2 task control reloads exact detail and session before CAS mutation", async () => {
  const staleTask = stage2ControlTask("101", "running", 7);
  const latestTask = { ...staleTask, source_revision: 8 };
  const session = stage2Session(latestTask, "running");
  const calls: Array<Readonly<{ kind: string; request?: unknown }>> = [];
  const runtime = {
    loadStage2Review: async (request: unknown) => {
      calls.push({ kind: "session", request });
      return { review: null, session };
    },
    pauseStage2: async (request: unknown) => {
      calls.push({ kind: "pause", request });
      return { outcome: "frozen", session };
    },
  } as unknown as ResourceManagerRuntimePort;

  await executeResourceStage2TaskAction({
    task: staleTask,
    action: "pause",
    runtime,
    reloadDetail: async (resourceId) => {
      calls.push({ kind: "detail", request: resourceId });
      return { ...detail, tasks: [latestTask] };
    },
  });

  assert.deepEqual(calls, [
    { kind: "detail", request: 41 },
    {
      kind: "session",
      request: { session_id: 101, entry_id: null, item_id: null },
    },
    {
      kind: "pause",
      request: { session_id: "101", expected_revision: 8 },
    },
  ]);
});

test("Stage2 cancel reloads the exact session and preserves revision CAS", async () => {
  const staleTask = stage2ControlTask("105", "running", 14);
  const latestTask = { ...staleTask, source_revision: 15 };
  const session = stage2Session(latestTask, "running");
  const calls: Array<Readonly<{ kind: string; request?: unknown }>> = [];
  const runtime = {
    loadStage2Review: async (request: unknown) => {
      calls.push({ kind: "session", request });
      return { review: null, session };
    },
    cancelStage2: async (request: unknown) => {
      calls.push({ kind: "cancel", request });
      return { outcome: "progressed", session };
    },
  } as unknown as ResourceManagerRuntimePort;

  await executeResourceStage2TaskAction({
    task: staleTask,
    action: "cancel",
    runtime,
    reloadDetail: async (resourceId) => {
      calls.push({ kind: "detail", request: resourceId });
      return { ...detail, tasks: [latestTask] };
    },
  });

  assert.deepEqual(calls, [
    { kind: "detail", request: 41 },
    {
      kind: "session",
      request: { session_id: 105, entry_id: null, item_id: null },
    },
    {
      kind: "cancel",
      request: { session_id: "105", expected_revision: 15 },
    },
  ]);
});

test("Stage2 retry requires one exact failed writer node", async () => {
  const task = stage2ControlTask("103", "failed", 11);
  const exactNode = {
    node_id: "node-exact",
    status: "failed",
    finalized: false,
    writer_run_id: "writer-run-1",
    attempt_count: 1,
    error_code: "resource.stage2.node_failed",
    revision: 2,
  } as const;
  const session = stage2Session(task, "failed", [exactNode]);
  assert.deepEqual(resourceStage2TaskAction(task, session), {
    kind: "retry",
    nodeId: "node-exact",
  });
  assert.equal(
    resourceStage2TaskAction(
      task,
      stage2Session(task, "failed", [
        exactNode,
        { ...exactNode, node_id: "node-other" },
      ]),
    ),
    null,
  );

  const requests: unknown[] = [];
  const runtime = {
    loadStage2Review: async () => ({ review: null, session }),
    retryStage2: async (request: unknown) => {
      requests.push(request);
      return { outcome: "progressed", session };
    },
  } as unknown as ResourceManagerRuntimePort;
  await executeResourceStage2TaskAction({
    task,
    action: "retry",
    runtime,
    reloadDetail: async () => ({ ...detail, tasks: [task] }),
  });
  assert.deepEqual(requests, [
    {
      session_id: "103",
      expected_revision: 11,
      node_id: "node-exact",
    },
  ]);
});
