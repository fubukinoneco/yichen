import assert from "node:assert/strict";
import test from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";

import {
  createResourceUseCoordinator,
  ResourceUseCoordinator,
  type ResourceUsePlan,
  type ResourceUseRuntimePort,
} from "../src/components/resources/resource-use-coordinator.js";

function componentPlan(): ResourceUsePlan {
  return {
    contract_version: 1,
    use_id: "use-1",
    target: {
      kind: "external",
      module_id: "netmusic_music",
      module_resource_id: 7,
    },
    pipeline_id: "resource.use.audio.v1",
    route: "component",
    capabilities: ["media.audio"],
    phase: "prepared",
    component_id: "fixture.resource_view",
    tool_id: "fixture.resource_view.content.control",
    instance_id: "instance-1",
    created_instance: true,
    browser_instance_id: null,
    component_command_id: null,
    module_id: null,
    module_open_ticket: null,
    module_open_result: null,
    error_code: null,
    created_at_unix_ms: 1,
    updated_at_unix_ms: 1,
  };
}

test("resource use projects a component before the single commit", async () => {
  const order: string[] = [];
  const projections: unknown[][] = [];
  const runtime: ResourceUseRuntimePort = {
    async prepare(_target, idempotencyKey) {
      assert.match(idempotencyKey, /^resource-use:[0-9a-f-]+$/);
      order.push("prepare");
      return componentPlan();
    },
    async commit(useId) {
      assert.equal(useId, "use-1");
      order.push("commit");
      return {
        ...componentPlan(),
        phase: "queued",
        component_command_id: "command-1",
      };
    },
    async cancel() {
      order.push("cancel");
      return {
        cancelled: true,
        snapshot: { ...componentPlan(), phase: "cancelled" },
      };
    },
  };
  const coordinator = new ResourceUseCoordinator(runtime, async (...args) => {
    projections.push(args);
    order.push("project");
    return { status: "opened" };
  });

  const result = await coordinator.use({
    kind: "external",
    module_id: "netmusic_music",
    module_resource_id: 7,
  });

  assert.deepEqual(order, ["prepare", "project", "commit"]);
  assert.deepEqual(projections, [
    ["fixture.resource_view", "instance-1", false, null, "use-1"],
  ]);
  assert.equal(result.componentCommandId, "command-1");
});

test("a reused persistent instance uses the ordinary projection path", async () => {
  const plan = { ...componentPlan(), created_instance: false };
  const runtime: ResourceUseRuntimePort = {
    async prepare() {
      return plan;
    },
    async commit() {
      return { ...plan, phase: "queued" };
    },
    async cancel() {
      return { cancelled: true, snapshot: { ...plan, phase: "cancelled" } };
    },
  };
  const projections: unknown[][] = [];
  const coordinator = new ResourceUseCoordinator(runtime, async (...args) => {
    projections.push(args);
    return { status: "opened" };
  });

  await coordinator.use(plan.target);

  assert.deepEqual(projections, [
    ["fixture.resource_view", "instance-1", false, null, null],
  ]);
});

test("browser and unsupported routes never request component projection", async () => {
  let projected = 0;
  let committed = 0;
  const plans: ResourceUsePlan[] = [
    {
      contract_version: 1,
      use_id: "web-1",
      target: {
        kind: "external",
        module_id: "bilibili",
        module_resource_id: 11,
      },
      pipeline_id: "resource.use.web.v1",
      route: "browser",
      capabilities: ["browser.navigate"],
      phase: "prepared",
      component_id: null,
      tool_id: null,
      instance_id: null,
      created_instance: false,
      browser_instance_id: null,
      component_command_id: null,
      module_id: null,
      module_open_ticket: null,
      module_open_result: null,
      error_code: null,
      created_at_unix_ms: 1,
      updated_at_unix_ms: 1,
    },
    {
      contract_version: 1,
      use_id: "unsupported-1",
      target: { kind: "local", resource_id: 3, item_id: "unknown.bin" },
      pipeline_id: "resource.use.unsupported.v1",
      route: "unsupported",
      capabilities: [],
      phase: "completed",
      component_id: null,
      tool_id: null,
      instance_id: null,
      created_instance: false,
      browser_instance_id: null,
      component_command_id: null,
      module_id: null,
      module_open_ticket: null,
      module_open_result: null,
      error_code: null,
      created_at_unix_ms: 1,
      updated_at_unix_ms: 1,
    },
  ];
  const runtime: ResourceUseRuntimePort = {
    async prepare() {
      const plan = plans.shift();
      assert.ok(plan);
      return plan;
    },
    async commit(useId) {
      committed += 1;
      return {
        ...(plans[0] ?? componentPlan()),
        use_id: useId,
        phase: "completed",
      };
    },
    async cancel() {
      return {
        cancelled: true,
        snapshot: { ...componentPlan(), phase: "cancelled" },
      };
    },
  };
  const coordinator = new ResourceUseCoordinator(runtime, async () => {
    projected += 1;
    return { status: "opened" };
  });

  const web = await coordinator.use({
    kind: "external",
    module_id: "bilibili",
    module_resource_id: 11,
  });
  const unsupported = await coordinator.use({
    kind: "local",
    resource_id: 3,
    item_id: "unknown.bin",
  });

  assert.equal(web.route, "browser");
  assert.equal(unsupported.status, "unsupported");
  assert.equal(projected, 0);
  assert.equal(committed, 1);
});

test("projection failure cancels once and duplicate activation shares one transaction", async () => {
  let prepared = 0;
  let cancelled = 0;
  let releaseProjection!: () => void;
  const projection = new Promise<void>((resolve) => {
    releaseProjection = resolve;
  });
  const runtime: ResourceUseRuntimePort = {
    async prepare() {
      prepared += 1;
      return componentPlan();
    },
    async commit() {
      assert.fail("commit must not run after projection failure");
    },
    async cancel(useId) {
      assert.equal(useId, "use-1");
      cancelled += 1;
      return {
        cancelled: true,
        snapshot: { ...componentPlan(), phase: "cancelled" },
      };
    },
  };
  const coordinator = new ResourceUseCoordinator(runtime, async () => {
    await projection;
    return { status: "failed" };
  });
  const target = {
    kind: "external" as const,
    module_id: "netmusic_music",
    module_resource_id: 7,
  };

  const first = coordinator.use(target);
  const duplicate = coordinator.use(target);
  assert.equal(first, duplicate);
  releaseProjection();
  await assert.rejects(first, /resource\.use_projection_failed/);
  assert.equal(prepared, 1);
  assert.equal(cancelled, 1);
});

test("desktop factories sharing one projection port join the same transaction", async () => {
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  let prepared = 0;
  let committed = 0;
  let releaseProjection!: () => void;
  const projection = new Promise<void>((resolve) => {
    releaseProjection = resolve;
  });
  mockIPC((command, payload) => {
    const request = (payload as { request: Record<string, unknown> }).request;
    let data: ResourceUsePlan;
    if (command === "resource_manager_use_prepare") {
      prepared += 1;
      data = componentPlan();
    } else if (command === "resource_manager_use_commit") {
      committed += 1;
      data = {
        ...componentPlan(),
        phase: "queued",
        component_command_id: "command-1",
      };
    } else {
      assert.fail(`unexpected command ${command}`);
    }
    return {
      protocol_version: request.protocol_version,
      trace: request.trace,
      command_id: request.command_id,
      outcome: { status: "succeeded", data },
    };
  });
  try {
    const openComponent = async () => {
      await projection;
      return { status: "opened" };
    };
    const firstEntry = createResourceUseCoordinator(openComponent);
    const secondEntry = createResourceUseCoordinator(openComponent);
    assert.equal(firstEntry, secondEntry);
    const target = {
      kind: "external" as const,
      module_id: "netmusic_music",
      module_resource_id: 7,
    };
    const first = firstEntry.use(target);
    const duplicate = secondEntry.use(target);
    assert.equal(first, duplicate);
    releaseProjection();
    await Promise.all([first, duplicate]);
    assert.equal(prepared, 1);
    assert.equal(committed, 1);
  } finally {
    clearMocks();
    Object.defineProperty(globalThis, "window", {
      value: previousWindow,
      configurable: true,
    });
  }
});

function modulePlan(): ResourceUsePlan {
  return {
    ...componentPlan(),
    contract_version: 2,
    target: { kind: "local", resource_id: 9, item_id: "source-1" },
    pipeline_id: "resource.local.notebook/v1",
    route: "module",
    capabilities: ["open", "read"],
    component_id: null,
    tool_id: null,
    instance_id: null,
    created_instance: false,
    module_id: "system.notebook",
  };
}

function moduleTicket(): NonNullable<ResourceUsePlan["module_open_ticket"]> {
  return {
    use_id: "use-1",
    ticket_id: "notebook-open-1",
    module_id: "system.notebook",
    source_id: "source-1",
    instance_policy: "reuse_or_create",
    requested_instance_id: null,
    source: {
      kind: "original_file",
      read_reference_id: "new-route-read",
      write_reference_id: "new-route-write",
      display_name: "source.txt",
      mime_type: "text/plain",
      size_bytes: 12,
      original_extension: "txt",
    },
  };
}

test("module route commits references then waits for real readiness and its exact receipt", async () => {
  const order: string[] = [];
  let releaseReady!: () => void;
  const ready = new Promise<void>((resolve) => { releaseReady = resolve; });
  const plan = modulePlan();
  const ticket = moduleTicket();
  const runtime: ResourceUseRuntimePort = {
    async prepare() { order.push("prepare"); return plan; },
    async commit() {
      order.push("commit");
      return { ...plan, phase: "opening", module_open_ticket: ticket };
    },
    async reportModuleOpen(useId, ticketId, result) {
      assert.equal(useId, plan.use_id);
      assert.equal(ticketId, ticket.ticket_id);
      order.push("receipt");
      return { ...plan, phase: "completed", module_open_ticket: ticket, module_open_result: result };
    },
    async cancel() { assert.fail("ready module must not be cancelled"); },
  };
  const coordinator = new ResourceUseCoordinator(
    runtime,
    async () => { assert.fail("module is not a component projection"); },
    async (received) => {
      assert.deepEqual(received, ticket);
      order.push("source-open");
      await ready;
      order.push("content-ready");
      return { status: "opened", instance_id: "existing-instance", session_id: "stable-source-session", capabilities: ["read", "edit"], reference_ownership: "transferred" };
    },
  );
  const first = coordinator.use(plan.target, { expectedModuleId: "system.notebook" });
  const duplicate = coordinator.use(plan.target, { expectedModuleId: "system.notebook" });
  assert.equal(first, duplicate);
  let resolved = false;
  void first.then(() => { resolved = true; });
  await new Promise<void>((resolve) => setTimeout(resolve, 0));
  assert.equal(resolved, false, "dispatch is not proof of opened content");
  assert.deepEqual(order, ["prepare", "commit", "source-open"]);
  releaseReady();
  const result = await first;
  assert.deepEqual(order, ["prepare", "commit", "source-open", "content-ready", "receipt"]);
  assert.equal(result.status, "opened");
  assert.equal(result.route, "module");
  assert.deepEqual(result.capabilities, ["read", "edit"]);
  assert.equal(result.status === "opened" ? result.moduleSessionId : null, "stable-source-session");
});

test("module readiness failure reports failure and cancels only its new ticket", async () => {
  const plan = modulePlan();
  const ticket = moduleTicket();
  const order: string[] = [];
  const runtime: ResourceUseRuntimePort = {
    async prepare() { return plan; },
    async commit() { return { ...plan, phase: "opening", module_open_ticket: ticket }; },
    async reportModuleOpen(_useId, _ticketId, result) {
      order.push(`receipt:${result.status}`);
      assert.deepEqual(result, { status: "failed", error_code: "notebook.source_changed" });
      return { ...plan, phase: "failed", module_open_ticket: ticket, module_open_result: result };
    },
    async cancel() {
      order.push("cancel-new-ticket");
      return { cancelled: false, snapshot: { ...plan, phase: "failed" } };
    },
  };
  const coordinator = new ResourceUseCoordinator(runtime, undefined, async () => ({ status: "failed", error_code: "notebook.source_changed" }));
  await assert.rejects(coordinator.use(plan.target), /notebook\.source_changed/);
  assert.deepEqual(order, ["receipt:failed", "cancel-new-ticket"]);
});

test("an unavailable module result channel cancels preparation without minting references", async () => {
  const plan = modulePlan();
  let cancelled = 0;
  const runtime: ResourceUseRuntimePort = {
    async prepare() { return plan; },
    async commit() { assert.fail("module cannot dispatch without a result channel"); },
    async cancel() { cancelled += 1; return { cancelled: true, snapshot: { ...plan, phase: "cancelled" } }; },
  };
  await assert.rejects(new ResourceUseCoordinator(runtime, undefined).use(plan.target), /resource\.use_module_projection_unavailable/);
  assert.equal(cancelled, 1);
});

test("native source failure codes survive the module failure acknowledgement", async () => {
  const plan = modulePlan();
  const ticket = moduleTicket();
  let failureCode: string | null = null;
  const runtime: ResourceUseRuntimePort = {
    async prepare() { return plan; },
    async commit() { return { ...plan, phase: "opening", module_open_ticket: ticket }; },
    async reportModuleOpen(_useId, _ticketId, result) {
      assert.equal(result.status, "failed");
      if (result.status === "failed") failureCode = result.error_code;
      return { ...plan, phase: "failed", module_open_result: result };
    },
    async cancel() { return { cancelled: false, snapshot: { ...plan, phase: "failed" } }; },
  };
  const coordinator = new ResourceUseCoordinator(runtime, undefined, async () => {
    throw Object.assign(new Error("Native command failed"), { code: "notebook.source_changed" });
  });
  await assert.rejects(coordinator.use(plan.target), /Native command failed/);
  assert.equal(failureCode, "notebook.source_changed");
});

test("module-bound use cancels a stale catalog route before opening a different target", async () => {
  for (const route of ["module", "browser", "component"] as const) {
    const plan = { ...modulePlan(), route };
    let cancelled = 0;
    const runtime: ResourceUseRuntimePort = {
      async prepare(_target, _key, policy, instanceId) {
        assert.equal(policy, "existing");
        assert.equal(instanceId, "media-1");
        return plan;
      },
      async commit() { assert.fail("a stale route must never commit"); },
      async cancel(useId) {
        assert.equal(useId, plan.use_id);
        cancelled += 1;
        return { cancelled: true, snapshot: { ...plan, phase: "cancelled" } };
      },
    };
    const coordinator = new ResourceUseCoordinator(runtime, async () => { assert.fail("no other component"); });
    await assert.rejects(coordinator.use(plan.target, { instancePolicy: "existing", requestedInstanceId: "media-1", expectedModuleId: "system.multimedia" }), /resource\.use_target_changed/u);
    assert.equal(cancelled, 1);
  }
});
