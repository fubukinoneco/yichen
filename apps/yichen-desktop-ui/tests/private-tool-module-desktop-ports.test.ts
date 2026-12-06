import assert from "node:assert/strict";
import test from "node:test";
import {
  createPrivateToolDesktopPorts,
  type PrivateToolDesktopBridge,
} from "../src/platform/private-tool-desktop-ports.js";
import type { PrivateToolCall } from "../src/platform/private-tool-host-runtime.js";

// These fixtures prove transport wiring, not native authority or a real AI run.
function fixture() {
  const commands: { native: string; protocol: string; payload: unknown }[] = [];
  const nativeResponse = { fixture: "original-native-response" };
  const bridge: PrivateToolDesktopBridge = {
    listen: async () => () => undefined,
    command: async <T>(native: string, protocol: string, payload: unknown) => {
      commands.push({ native, protocol, payload });
      return nativeResponse as T;
    },
    invokeEnvelope: async () => {
      throw new Error("unexpected preparation");
    },
  };
  const createWorker = () => {
    throw new Error("transport capture must not create a Worker");
  };
  return { commands, nativeResponse, bridge, createWorker };
}

function originalCall(): PrivateToolCall {
  return {
    loan_id: "loan.original",
    request_id: "request.original",
    authority_token: "fixture-token",
    caller: {
      owner_person_id: "person.original",
      workspace_id: "workspace.original",
      caller_kind: "module",
      caller_id: "yichen.modstore",
      instance_id: "review.original",
    },
    declaration: {
      task_port_ref: "port:llm-workbench-module-v2",
      caller_idempotency_key: "review.original",
      declaration_sha256: "a".repeat(64),
      bindings: [],
    },
    root: {
      parent_request_id: "parent.original",
      root_execution_id: "root.original",
      public_execution_ref: "task:original",
      external_task_ref: "review.original",
    },
    request: {
      schema_version: "1.0",
      operation: "execute",
      package_id: "yichen.modstore.review",
      package_version: 1,
      package_digest: "b".repeat(64),
      handler_ref: "modstore.review.read_member",
      host_operation: "llm.workbench.tool_packages.call",
      attempt_ref: "attempt.original",
      idempotency_key: "tool.original",
      effect_receipt_ref: null,
      arguments: {},
      execution_id: "child.original",
      generation: 1,
      step_id: "step.original",
      controller_request_sha256: "c".repeat(64),
      timeout_ms: 1000,
      request_sha256: "d".repeat(64),
    },
  };
}

test("Module readonly execution is absent without the original Worker port", () => {
  const { bridge } = fixture();
  const ports = createPrivateToolDesktopPorts(bridge);
  assert.equal(ports.worker, undefined);
  assert.equal(ports.moduleReadonly, undefined);
});

test("Module capture asks native for original metadata without accepting a caller registration", async () => {
  const f = fixture();
  const ports = createPrivateToolDesktopPorts(f.bridge, { createWorker: f.createWorker });
  assert.ok(ports.moduleReadonly);
  const result = await ports.moduleReadonly.captureLoan("loan.original");
  assert.equal(result, f.nativeResponse);
  assert.deepEqual(f.commands, [{
    native: "private_tool_host_module_readonly_execution",
    protocol: "llm.workbench.private_tools.module_readonly_execution",
    payload: { contract_version: 1, loan_id: "loan.original" },
  }]);

  assert.ok(ports.worker);
  await ports.worker.module("loan.component");
  assert.deepEqual(f.commands[1], {
    native: "private_tool_host_worker_module",
    protocol: "llm.workbench.private_tools.worker_module",
    payload: { contract_version: 1, loan_id: "loan.component" },
  });
});

test("readonly page IO retains the original call and stays on the existing native resource command", async () => {
  const f = fixture();
  const ports = createPrivateToolDesktopPorts(f.bridge, { createWorker: f.createWorker });
  const execute = ports.moduleReadonly?.execution;
  assert.ok(execute?.readonlyInput);
  const call = originalCall();
  const page = {
    resource_ref: "review.package",
    readonly_input: {
      operation: "read_text_page" as const,
      entry_ref: "frontend/entry.js",
      offset: 8192,
      limit: 8192,
    },
  };
  await execute.readonlyInput(call, page);
  assert.deepEqual(f.commands, [{
    native: "private_tool_host_resource",
    protocol: "llm.workbench.private_tools.resource",
    payload: { contract_version: 1, call, ...page },
  }]);
  assert.equal((f.commands[0]?.payload as { call: PrivateToolCall }).call, call);

  await assert.rejects(execute.resource(call, {
    operation: "atomic_replace", resource_ref: "review.package",
    relative_path: "frontend/entry.js", bytes: [1],
  }), /readonly_input_required/u);
  await assert.rejects(execute.document(call, {
    operation: "load", resource_ref: "review.package",
  }), /readonly_input_required/u);
  assert.equal(f.commands.length, 1, "file and document denial never invokes native IO");
});

test("Module measurement uses the original boundary and does not re-read source during reconciliation", async () => {
  const f = fixture();
  const ports = createPrivateToolDesktopPorts(f.bridge, { createWorker: f.createWorker });
  assert.ok(ports.moduleReadonly);
  const call = originalCall();
  await ports.moduleReadonly.execution.measurement.begin(call);
  await ports.moduleReadonly.execution.measurement.reconcile(call);
  assert.deepEqual(f.commands, ["begin", "reconcile"].map(operation => ({
    native: "private_tool_host_measurement",
    protocol: "llm.workbench.private_tools.measurement",
    payload: { contract_version: 1, request: { operation, call } },
  })));
});

test("native capture failure is propagated and never replaced by a ready response", async () => {
  const f = fixture();
  const failure = new Error("llm.workbench.module_scope_unavailable");
  const ports = createPrivateToolDesktopPorts({
    ...f.bridge,
    command: async () => { throw failure; },
  }, { createWorker: f.createWorker });
  assert.ok(ports.moduleReadonly);
  await assert.rejects(ports.moduleReadonly.captureLoan("loan.original"), error => error === failure);
  assert.deepEqual(f.commands, []);
});
