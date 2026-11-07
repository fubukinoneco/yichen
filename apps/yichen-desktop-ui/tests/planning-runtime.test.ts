import assert from "node:assert/strict";
import test from "node:test";
import type { PlanningItemGetResult } from "../../../.tmp/yichen-contracts/index.js";
import {
  createPlanningRuntime,
  type PlanningChange,
  type PlanningCommandInvoker,
  PlanningScopeClosedError,
} from "../src/modules/planning/api.js";
import {
  executePlanningMutation,
  PlanningMutationUncertainError,
} from "../src/modules/planning/errors.js";
import {
  finishPlanningOperation,
  planningPendingOperations,
  subscribePlanningOperationResults,
} from "../src/modules/planning/pending-operations.js";
import {
  planningDeferred,
  planningTestItem,
  planningTestMutation,
} from "./planning-fixtures.js";

const captureRequest = {
  mutation_id: "capture-1",
  title: "Task",
  notes: "",
  body: "",
  parent_task_id: null,
  task_date: null,
};

test("planning runtime is lazy and exact concurrent reads share one immutable response", async () => {
  let calls = 0;
  let subscriptions = 0;
  const deferred = planningDeferred<PlanningItemGetResult>();
  const invoke: PlanningCommandInvoker = async <Request, Response>(
    tauri: string,
    protocol: string,
    request: Request,
  ): Promise<Response> => {
    calls += 1;
    assert.equal(tauri, "planning_item_get");
    assert.equal(protocol, "planning.item.get");
    assert.deepEqual(request, { item_id: "item-1" });
    return (await deferred.promise) as Response;
  };
  const runtime = createPlanningRuntime({
    scopeKey: "local:a",
    invoke,
    subscribeChanged: () => {
      subscriptions += 1;
      return () => {};
    },
  });
  assert.equal(calls, 0);
  assert.equal(subscriptions, 0);
  const first = runtime.get({ item_id: "item-1" });
  const second = runtime.get({ item_id: "item-1" });
  assert.strictEqual(first, second);
  assert.equal(calls, 1);
  deferred.resolve({
    item: planningTestItem(),
    task_progress: null,
    change_cursor: 0,
  });
  const result = await first;
  assert.ok(Object.isFrozen(result));
  assert.ok(Object.isFrozen(result.item));
  assert.equal(Reflect.set(result.item, "title", "Other"), false);
  runtime.dispose();
});

test("late read cannot replace a successful mutation and only proved races add one read", async () => {
  const deferred = planningDeferred<PlanningItemGetResult>();
  let reads = 0;
  const runtime = createPlanningRuntime({
    scopeKey: "local:a",
    invoke: async <Request, Response>(
      _tauri: string,
      protocol: string,
      _request: Request,
    ): Promise<Response> => {
      if (protocol === "planning.task.create")
        return planningTestMutation("capture-1", 2) as Response;
      reads += 1;
      return (
        reads === 1
          ? await deferred.promise
          : {
              item: planningTestItem({ revision: 2, title: "Fresh" }),
              task_progress: null,
              change_cursor: 2,
            }
      ) as Response;
    },
  });
  const changes: number[] = [];
  runtime.subscribeChanged(() => {
    throw new Error("Broken view");
  });
  const release = runtime.subscribeChanged((change) =>
    changes.push(change.changeCursor),
  );
  const reading = runtime.get({ item_id: "item-1" });
  const result = await runtime.taskCreate(captureRequest);
  assert.equal(result.receipt.change_cursor, 2);
  assert.deepEqual(changes, [2]);
  deferred.resolve({
    item: planningTestItem(),
    task_progress: null,
    change_cursor: 1,
  });
  assert.equal((await reading).item.title, "Fresh");
  assert.equal(reads, 2);
  await runtime.get({ item_id: "item-1" });
  assert.equal(reads, 3);
  release();
  runtime.dispose();
});

test("newer read does not swallow the write notification to other views", async () => {
  const write = planningDeferred<ReturnType<typeof planningTestMutation>>();
  const runtime = createPlanningRuntime({
    scopeKey: "local:a",
    invoke: async <Request, Response>(
      _tauri: string,
      protocol: string,
      _request: Request,
    ): Promise<Response> => {
      return (
        protocol === "planning.task.create"
          ? await write.promise
          : { item: planningTestItem(), task_progress: null, change_cursor: 2 }
      ) as Response;
    },
  });
  const changes: number[] = [];
  runtime.subscribeChanged((change) => changes.push(change.changeCursor));
  const saving = runtime.taskCreate(captureRequest);
  await runtime.get({ item_id: "item-1" });
  write.resolve(planningTestMutation("capture-1", 2));
  await saving;
  assert.deepEqual(changes, [2]);
  runtime.dispose();
});

test("scope notices, unsubscribe and disposal fence late callbacks and reads", async () => {
  const hosts: Array<(change: PlanningChange) => void> = [];
  let releases = 0;
  const deferred = planningDeferred<PlanningItemGetResult>();
  const runtime = createPlanningRuntime({
    scopeKey: "local:a",
    invoke: async <Request, Response>(
      _a: string,
      _b: string,
      _c: Request,
    ): Promise<Response> => (await deferred.promise) as Response,
    subscribeChanged: (listener) => {
      hosts.push(listener);
      return () => {
        releases += 1;
      };
    },
  });
  const changes: number[] = [];
  const release = runtime.subscribeChanged((change) =>
    changes.push(change.changeCursor),
  );
  const oldHost = hosts[0];
  assert.ok(oldHost);
  oldHost({ scopeKey: "remote:b", changeCursor: 9 });
  assert.equal(changes.length, 0);
  release();
  runtime.subscribeChanged((change) => changes.push(change.changeCursor));
  oldHost({ scopeKey: "local:a", changeCursor: 9 });
  assert.equal(changes.length, 0);
  const host = hosts[1];
  assert.ok(host);
  host({ scopeKey: "local:a", changeCursor: 2 });
  host({ scopeKey: "local:a", changeCursor: Number.NaN });
  assert.deepEqual(changes, [2]);
  const reading = runtime.get({ item_id: "item-1" });
  runtime.dispose();
  host({ scopeKey: "local:a", changeCursor: 3 });
  deferred.resolve({
    item: planningTestItem(),
    task_progress: null,
    change_cursor: 2,
  });
  await assert.rejects(reading, PlanningScopeClosedError);
  assert.doesNotThrow(() => runtime.get({ item_id: "item-1" }).catch(() => {}));
  await assert.rejects(
    runtime.get({ item_id: "item-1" }),
    PlanningScopeClosedError,
  );
  assert.deepEqual(changes, [2]);
  assert.equal(releases, 2);
});

test("another view's confirmed receipt or rejection synchronizes pending owners without extra commands", async () => {
  const calls: string[] = [];
  const runtime = createPlanningRuntime({
    scopeKey: "local:a",
    invoke: async <Request, Response>(
      _tauri: string,
      protocol: string,
      _request: Request,
    ): Promise<Response> => {
      calls.push(protocol);
      if (protocol === "planning.operation.get")
        return { receipt: null } as Response;
      throw new Error("No reply");
    },
  });
  await assert.rejects(
    executePlanningMutation(runtime, "capture-1", "task_create", () =>
      runtime.taskCreate(captureRequest),
    ),
    PlanningMutationUncertainError,
  );
  const resolved: Array<{ mutationId: string; status: string }> = [];
  runtime.subscribeChanged(() => {
    throw new Error("Unrelated observer");
  });
  subscribePlanningOperationResults(runtime, () => {
    throw new Error("Broken result observer");
  });
  const release = subscribePlanningOperationResults(runtime, (resolution) =>
    resolved.push({
      mutationId: resolution.mutationId,
      status: resolution.status,
    }),
  );
  const receipt = planningTestMutation("capture-1").receipt;
  finishPlanningOperation(runtime, "capture-1", {
    mutationId: "capture-1",
    status: "committed",
    receipt,
  });
  assert.deepEqual(resolved, [
    { mutationId: "capture-1", status: "committed" },
  ]);
  assert.equal(planningPendingOperations(runtime).length, 0);
  assert.deepEqual(calls, ["planning.task.create", "planning.operation.get"]);
  const nextRequest = { ...captureRequest, mutation_id: "capture-2" };
  await assert.rejects(
    executePlanningMutation(runtime, "capture-2", "task_create", () =>
      runtime.taskCreate(nextRequest),
    ),
    PlanningMutationUncertainError,
  );
  finishPlanningOperation(runtime, "capture-2", {
    mutationId: "capture-2",
    status: "rejected",
    error: Object.assign(new Error("Changed"), {
      code: "planning.revision_conflict",
    }),
  });
  assert.equal(resolved[1]?.status, "rejected");
  assert.equal(planningPendingOperations(runtime).length, 0);
  release();
  runtime.dispose();
  finishPlanningOperation(runtime, "capture-1", {
    mutationId: "capture-1",
    status: "rejected",
    error: new Error("Scope closed"),
  });
  assert.equal(resolved.length, 2);
});

test("successful side effect stays successful when its UI scope closes before reply", async () => {
  const result = planningDeferred<ReturnType<typeof planningTestMutation>>();
  const runtime = createPlanningRuntime({
    scopeKey: "local:a",
    invoke: async <Request, Response>(
      _a: string,
      _b: string,
      _c: Request,
    ): Promise<Response> => (await result.promise) as Response,
  });
  let notices = 0;
  runtime.subscribeChanged(() => {
    notices += 1;
  });
  const saving = runtime.taskCreate(captureRequest);
  runtime.dispose();
  result.resolve(planningTestMutation("capture-1"));
  assert.equal((await saving).receipt.mutation_id, "capture-1");
  assert.equal(notices, 0);
});

test("unknown write queries original operation once and a receipt closes the pending loop", async () => {
  const calls: Array<{ protocol: string; request: unknown }> = [];
  const runtime = createPlanningRuntime({
    scopeKey: "local:a",
    invoke: async <Request, Response>(
      _tauri: string,
      protocol: string,
      request: Request,
    ): Promise<Response> => {
      calls.push({ protocol, request });
      if (protocol === "planning.task.create")
        throw new Error("IPC response lost");
      return { receipt: planningTestMutation("capture-1").receipt } as Response;
    },
  });
  const result = await executePlanningMutation(
    runtime,
    "capture-1",
    "task_create",
    () => runtime.taskCreate(captureRequest),
  );
  assert.equal(result.mutation_id, "capture-1");
  assert.deepEqual(
    calls.map((call) => call.protocol),
    ["planning.task.create", "planning.operation.get"],
  );
  assert.deepEqual(calls[1]?.request, { mutation_id: "capture-1" });
  assert.equal(planningPendingOperations(runtime).length, 0);
  runtime.dispose();
});

test("missing receipt retains the original request after view closure and retries that same key", async () => {
  const requests: unknown[] = [];
  let attempts = 0;
  const runtime = createPlanningRuntime({
    scopeKey: "local:a",
    invoke: async <Request, Response>(
      _tauri: string,
      protocol: string,
      request: Request,
    ): Promise<Response> => {
      if (protocol === "planning.operation.get")
        return { receipt: null } as Response;
      requests.push(request);
      attempts += 1;
      if (attempts === 1)
        throw Object.assign(new Error("Commit uncertain"), {
          code: "planning.effect_uncertain",
        });
      return planningTestMutation("capture-1") as Response;
    },
  });
  await assert.rejects(
    executePlanningMutation(runtime, "capture-1", "task_create", () =>
      runtime.taskCreate(captureRequest),
    ),
    PlanningMutationUncertainError,
  );
  const operation = planningPendingOperations(runtime)[0];
  assert.ok(operation);
  assert.equal(operation.status, "uncertain");
  await executePlanningMutation(
    runtime,
    operation.mutationId,
    operation.action,
    operation.send,
  );
  assert.strictEqual(requests[0], requests[1]);
  assert.equal(planningPendingOperations(runtime).length, 0);
  runtime.dispose();
});

test("revision and permission failures are definite, preserve caller draft and do not perform receipt reads", async () => {
  for (const failure of [
    Object.assign(new Error("Changed"), { code: "planning.revision_conflict" }),
    Object.assign(new Error("Denied"), {
      code: "framework.access_denied",
      category: "authorization",
    }),
  ]) {
    let calls = 0;
    const runtime = createPlanningRuntime({
      scopeKey: "local:a",
      invoke: async () => {
        calls += 1;
        throw failure;
      },
    });
    await assert.rejects(
      executePlanningMutation(runtime, "capture-1", "task_create", () =>
        runtime.taskCreate(captureRequest),
      ),
      (error: unknown) => error === failure,
    );
    assert.equal(calls, 1);
    assert.equal(captureRequest.title, "Task");
    assert.equal(planningPendingOperations(runtime).length, 0);
    runtime.dispose();
  }
});
