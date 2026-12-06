import assert from "node:assert/strict";
import test from "node:test";
import {
  createPrivateToolCompositionRuntime,
  type NativeModulePrivateToolLoanCapture,
  type PrivateToolCompositionPorts,
} from "../src/platform/private-tool-composition-runtime.js";
import type {
  PrivateToolBinding,
  PrivateToolCall,
  PrivateToolJson,
  PrivateToolNativeLoanStatus,
} from "../src/platform/private-tool-host-runtime.js";
import {
  PRIVATE_TOOL_MODULE_READONLY_WORKER_RUNTIME_VERSION,
  PRIVATE_TOOL_WORKER_CSP_PROFILE,
  type PrivateToolModuleReadonlyWorkerAsset,
  type PrivateToolWorkerReadonlyInputResource,
} from "../src/platform/private-tool-worker-contract.js";
import {
  createPrivateToolWorkerExecution,
  type PrivateToolWorkerExecutionPorts,
  type PrivateToolWorkerPort,
} from "../src/platform/private-tool-worker-runtime.js";

const binding: PrivateToolBinding = {
  package_id: "fixture.tools",
  package_version: 1,
  package_digest: "a".repeat(64),
  handler_ref: "fixture.read",
  host_operation: "fixture.read",
  max_result_bytes: 65536,
};
const asset: PrivateToolModuleReadonlyWorkerAsset = {
  schema_version: 1,
  owner_kind: "module_readonly",
  module_id: "fixture.module",
  module_ref: "fixture.module.readonly",
  runtime_version: PRIVATE_TOOL_MODULE_READONLY_WORKER_RUNTIME_VERSION,
  csp_profile: PRIVATE_TOOL_WORKER_CSP_PROFILE,
  worker_path: `assets/private-tool-workers/${"e".repeat(64)}.js`,
  worker_sha256: "e".repeat(64),
  size_bytes: 1234,
  source_graph_sha256: "f".repeat(64),
  exports: [
    {
      package_id: binding.package_id,
      package_version: binding.package_version,
      handler_ref: binding.handler_ref,
      host_operation: binding.host_operation,
      export_name: "read",
    },
  ],
};
const resource: PrivateToolWorkerReadonlyInputResource = {
  resource_ref: "review.package",
  kind: "readonly_input",
  representation: "readonly_input",
  operations: ["describe", "list", "read_text_page"],
  max_list_items: 100,
  max_text_page_bytes: 8192,
  max_result_bytes: binding.max_result_bytes,
};
function original(): PrivateToolCall {
  return {
    loan_id: "loan.module",
    request_id: "request.module",
    authority_token: "native.secret",
    caller: {
      owner_person_id: "owner",
      workspace_id: "workspace",
      caller_kind: "module",
      caller_id: "fixture.module",
      instance_id: "native.instance",
    },
    declaration: {
      task_port_ref: "port.module",
      caller_idempotency_key: "submit.module",
      declaration_sha256: "b".repeat(64),
      bindings: [binding],
    },
    root: {
      parent_request_id: "parent",
      root_execution_id: "root",
      public_execution_ref: "public",
      external_task_ref: null,
    },
    request: {
      schema_version: "1.0",
      operation: "execute",
      package_id: binding.package_id,
      package_version: binding.package_version,
      package_digest: binding.package_digest,
      handler_ref: binding.handler_ref,
      host_operation: binding.host_operation,
      attempt_ref: "attempt",
      idempotency_key: "idempotency",
      effect_receipt_ref: null,
      execution_id: "child",
      generation: 1,
      step_id: "step",
      controller_request_sha256: "c".repeat(64),
      timeout_ms: 1000,
      request_sha256: "d".repeat(64),
      arguments: {},
    },
  };
}
const outcome = {
  status: "succeeded",
  disposition: "read",
  retryable: false,
  retry_after_unix_ms: null,
  result: null,
  error: null,
};
const tick = () => new Promise<void>((resolve) => setImmediate(resolve));
function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((yes) => {
    resolve = yes;
  });
  return { promise, resolve };
}
function workerFixture() {
  const listeners = new Map<
    string,
    Set<(event: { data?: unknown; isTrusted: boolean }) => void>
  >();
  const posts: Record<string, unknown>[] = [];
  let terminated = 0;
  const worker: PrivateToolWorkerPort = {
    postMessage: (message) => {
      posts.push(structuredClone(message) as Record<string, unknown>);
    },
    terminate: () => {
      terminated += 1;
    },
    listen: (kind, listener) => {
      const set = listeners.get(kind) ?? new Set();
      set.add(listener);
      listeners.set(kind, set);
      return () => {
        set.delete(listener);
      };
    },
  };
  const emit = (data: unknown) => {
    for (const listener of listeners.get("message") ?? [])
      listener({ data, isTrusted: true });
  };
  return {
    worker,
    posts,
    emit,
    terminated: () => terminated,
    ready: () =>
      emit({
        protocol_version: 1,
        type: "ready",
        hardening_profile: PRIVATE_TOOL_WORKER_CSP_PROFILE,
        exports: ["read"],
      }),
    request: (sequence: number, request: unknown, binary?: ArrayBuffer) =>
      emit({
        protocol_version: 1,
        type: "resource",
        invocation_id: original().request_id,
        sequence,
        request,
        ...(binary === undefined ? {} : { binary }),
      }),
    finish: () =>
      emit({
        protocol_version: 1,
        type: "outcome",
        invocation_id: original().request_id,
        outcome,
      }),
  };
}
const deny = async (): Promise<never> => {
  throw new Error("fixture.component_io_forbidden");
};

test("Module readonly requests use the original full call and a distinct no-path IPC representation", async () => {
  const f = workerFixture();
  const calls: unknown[] = [];
  const execute = createPrivateToolWorkerExecution(binding, asset, [resource], {
    createWorker: () => f.worker,
    resource: deny,
    document: deny,
    readonlyInput: async (call, request) => {
      calls.push({ call, request });
      if (request.readonly_input.operation === "describe")
        return { subject: "frozen" };
      if (request.readonly_input.operation === "list")
        return {
          items: [{ entry_ref: "member.ts" }],
          offset: 0,
          next_offset: 1,
          total_items: 1,
          complete: true,
        };
      return {
        text: "汉".repeat(2730) + "ab",
        offset: 0,
        next_offset: 8192,
        total_bytes: 8192,
        complete: true,
      };
    },
  });
  const result = execute(original());
  f.ready();
  for (const [index, input] of [
    { operation: "describe" },
    { operation: "list", offset: 0, limit: 100 },
    {
      operation: "read_text_page",
      entry_ref: "member.ts",
      offset: 0,
      limit: 8192,
    },
  ].entries()) {
    f.request(index + 1, {
      resource_ref: resource.resource_ref,
      readonly_input: input,
    });
    await tick();
    assert.equal(f.posts[index + 1]?.ok, true);
  }
  assert.equal(calls.length, 3);
  for (const dispatched of calls)
    assert.deepEqual((dispatched as { call: unknown }).call, original());
  const invocation = JSON.stringify(f.posts[0]);
  for (const forbidden of [
    "native.secret",
    "owner_person_id",
    "relative_path",
    '"source":',
    "scope_ref",
  ])
    assert.ok(!invocation.includes(forbidden), forbidden);
  f.finish();
  assert.deepEqual(await result, outcome);
});

test("Module readonly denies file/document/owner IO, extra keys, binary, excessive pages and missing resources before dispatch", async () => {
  for (const request of [
    {
      operation: "file.read",
      resource_ref: resource.resource_ref,
      relative_path: "",
    },
    { operation: "document.load", resource_ref: resource.resource_ref },
    { operation: "owner.finish", resource_ref: resource.resource_ref },
    {
      resource_ref: resource.resource_ref,
      relative_path: "unsafe",
      readonly_input: { operation: "describe" },
    },
    {
      resource_ref: resource.resource_ref,
      readonly_input: { operation: "describe", owner: "forged" },
    },
    {
      resource_ref: resource.resource_ref,
      readonly_input: { operation: "list", offset: 0, limit: 101 },
    },
    {
      resource_ref: resource.resource_ref,
      readonly_input: {
        operation: "read_text_page",
        entry_ref: "a",
        offset: 0,
        limit: 8193,
      },
    },
    { resource_ref: "foreign", readonly_input: { operation: "describe" } },
  ]) {
    const f = workerFixture();
    let dispatched = 0;
    const execute = createPrivateToolWorkerExecution(
      binding,
      asset,
      [resource],
      {
        createWorker: () => f.worker,
        resource: deny,
        document: deny,
        readonlyInput: async () => {
          dispatched += 1;
          return null;
        },
      },
    );
    const result = execute(original());
    f.ready();
    f.request(1, request);
    assert.equal((await result).status, "outcome_unknown");
    assert.equal(dispatched, 0);
  }
  const f = workerFixture();
  const execute = createPrivateToolWorkerExecution(binding, asset, [resource], {
    createWorker: () => f.worker,
    resource: deny,
    document: deny,
    readonlyInput: deny,
  });
  const result = execute(original());
  f.ready();
  f.request(
    1,
    {
      resource_ref: resource.resource_ref,
      readonly_input: { operation: "describe" },
    },
    new ArrayBuffer(1),
  );
  assert.equal((await result).status, "outcome_unknown");
});

test("UTF-8 page invariants and exact native binding result limits are enforced without widening Component resources", async () => {
  for (const value of [
    { text: "汉", offset: 0, next_offset: 1, total_bytes: 1, complete: true },
    { text: "a", offset: 1, next_offset: 2, total_bytes: 2, complete: true },
    { text: "a", offset: 0, next_offset: 1, total_bytes: 2, complete: true },
    { text: "", offset: 0, next_offset: 0, total_bytes: 2, complete: false },
  ]) {
    const f = workerFixture();
    const execute = createPrivateToolWorkerExecution(
      binding,
      asset,
      [resource],
      {
        createWorker: () => f.worker,
        resource: deny,
        document: deny,
        readonlyInput: async () => value,
      },
    );
    const result = execute(original());
    f.ready();
    f.request(1, {
      resource_ref: resource.resource_ref,
      readonly_input: {
        operation: "read_text_page",
        entry_ref: "a",
        offset: 0,
        limit: 8192,
      },
    });
    await tick();
    assert.equal(f.posts[1]?.ok, false);
    f.finish();
    await result;
  }
  const ports = {
    createWorker: () => fNever(),
    resource: deny,
    document: deny,
    readonlyInput: deny,
  };
  function fNever(): never {
    throw new Error("must not create worker");
  }
  assert.throws(
    () =>
      createPrivateToolWorkerExecution(binding, asset, [resource], {
        createWorker: ports.createWorker,
        resource: deny,
        document: deny,
      }),
    /readonly_input_unavailable/u,
  );
  for (const resources of [
    [{ ...resource, max_result_bytes: binding.max_result_bytes + 1 }],
    [
      {
        resource_ref: "files",
        kind: "directory",
        representation: "files",
        operations: ["read"],
      },
    ],
  ])
    assert.throws(
      () =>
        createPrivateToolWorkerExecution(
          binding,
          asset,
          resources as readonly PrivateToolWorkerReadonlyInputResource[],
          ports,
        ),
      /resource_denied/u,
    );
  assert.throws(
    () =>
      createPrivateToolWorkerExecution(
        binding,
        {
          ...asset,
          runtime_version: "private-tool-classic-worker-v1",
          component_id: "fixture.module",
        } as unknown as typeof asset,
        [resource],
        ports,
      ),
    /resource_denied/u,
  );
  assert.equal(
    (
      await createPrivateToolWorkerExecution(
        binding,
        asset,
        [resource],
        ports,
      )({
        ...original(),
        caller: { ...original().caller, caller_kind: "component" },
      })
    ).status,
    "outcome_unknown",
  );
});

test("the same executor bounds eight pending reads and retains native IO custody after a deadline", async () => {
  const f = workerFixture(),
    pending = deferred<PrivateToolJson>();
  let reads = 0;
  const counts: number[] = [];
  const execute = createPrivateToolWorkerExecution(binding, asset, [resource], {
    createWorker: () => f.worker,
    resource: deny,
    document: deny,
    readonlyInput: async () => {
      reads += 1;
      return pending.promise;
    },
    onOutstandingResource: (_call, count) => counts.push(count),
  });
  const call = original();
  const result = execute({
    ...call,
    request: { ...call.request, timeout_ms: 35 },
  });
  f.ready();
  for (let sequence = 1; sequence <= 8; sequence += 1)
    f.request(sequence, {
      resource_ref: resource.resource_ref,
      readonly_input: { operation: "describe" },
    });
  assert.equal((await result).status, "outcome_unknown");
  assert.equal(reads, 8);
  assert.equal(counts.at(-1), 8);
  pending.resolve({ frozen: true });
  await tick();
  assert.equal(counts.at(-1), 0);
  assert.equal(f.posts.length, 1);
  assert.equal(f.terminated(), 1);
});

test("framework Module attach waits for host readiness, rereads native capture and returns a ready receipt without submitting", async () => {
  const call = original();
  const capture: NativeModulePrivateToolLoanCapture = {
    registration: {
      loan_id: call.loan_id,
      caller: call.caller,
      declaration: call.declaration,
      captured_readonly_inputs: [resource],
    },
    worker_module: asset,
  };
  let status: PrivateToolNativeLoanStatus = {
    loan_id: call.loan_id,
    declaration_sha256: call.declaration.declaration_sha256,
    phase: "borrowed",
    root: null,
    attempts: [],
  };
  const gate = deferred<void>();
  let captures = 0;
  const execution: PrivateToolWorkerExecutionPorts = {
    createWorker: () => {
      throw new Error("not executing during attach");
    },
    resource: deny,
    document: deny,
    readonlyInput: deny,
    measurement: { begin: deny, complete: deny, reconcile: deny },
  };
  const ports: PrivateToolCompositionPorts = {
    host: {
      listenCalls: async () => {
        await gate.promise;
        return () => {};
      },
      claimCall: deny,
      readLoanStatus: async () => status,
      submitResult: deny,
    },
    createPreparation: () => {
      throw new Error("no component prepare");
    },
    submit: deny,
    releaseUnused: deny,
    moduleReadonly: {
      captureLoan: async (loanId) => {
        assert.equal(loanId, call.loan_id);
        captures += 1;
        return capture;
      },
      execution,
    },
  };
  const runtime = createPrivateToolCompositionRuntime(ports);
  const attached = runtime.attachNativeModuleLoan(call.loan_id);
  await tick();
  assert.equal(captures, 0);
  gate.resolve();
  assert.deepEqual(await attached, {
    loan_id: call.loan_id,
    declaration_sha256: call.declaration.declaration_sha256,
    ready: true,
  });
  assert.equal(captures, 1);
  assert.deepEqual(runtime.retainedLoanIds(), [call.loan_id]);
  await runtime.attachNativeModuleLoan(call.loan_id);
  assert.equal(captures, 1);
  await assert.rejects(runtime.dispose(), /active_loans/u);
  status = { ...status, phase: "released" };
  await runtime.refresh(call.loan_id);
  await runtime.dispose();
});

test("native Module attachment rejects Component identity or widened capture before registration", async () => {
  for (const component of [false, true]) {
    const call = original();
    const ports: PrivateToolCompositionPorts = {
      host: {
        listenCalls: async () => () => {},
        claimCall: deny,
        readLoanStatus: deny,
        submitResult: deny,
      },
      createPreparation: () => {
        throw new Error("unused");
      },
      submit: deny,
      releaseUnused: deny,
      moduleReadonly: {
        captureLoan: async () => ({
          registration: {
            loan_id: call.loan_id,
            caller: {
              ...call.caller,
              caller_kind: component ? "component" : "module",
            },
            declaration: call.declaration,
            captured_readonly_inputs: [resource],
            ...(component ? {} : { owner_resources: [] }),
          },
          worker_module: asset,
        }),
        execution: {
          createWorker: () => {
            throw new Error("unused");
          },
          resource: deny,
          document: deny,
          readonlyInput: deny,
          measurement: { begin: deny, complete: deny, reconcile: deny },
        },
      },
    };
    const runtime = createPrivateToolCompositionRuntime(ports);
    await assert.rejects(
      runtime.attachNativeModuleLoan(call.loan_id),
      /scope_mismatch/u,
    );
    assert.deepEqual(runtime.retainedLoanIds(), []);
    await runtime.dispose();
  }
});

test("Module interruption drops only the old native-ended registration and permits an independent fresh loan", async () => {
  let call = original();
  let failure: unknown | null = null;
  let captures = 0;
  let status: PrivateToolNativeLoanStatus = {
    loan_id: call.loan_id,
    declaration_sha256: call.declaration.declaration_sha256,
    phase: "borrowed",
    root: null,
    attempts: [],
  };
  const runtime = createPrivateToolCompositionRuntime({
    host: {
      listenCalls: async () => () => {},
      claimCall: deny,
      readLoanStatus: async () => {
        if (failure !== null) throw failure;
        return structuredClone(status);
      },
      submitResult: deny,
    },
    createPreparation: () => {
      throw new Error("no component prepare");
    },
    submit: deny,
    releaseUnused: deny,
    moduleReadonly: {
      captureLoan: async (loanId) => {
        assert.equal(loanId, call.loan_id);
        captures += 1;
        return {
          registration: {
            loan_id: call.loan_id,
            caller: call.caller,
            declaration: call.declaration,
            captured_readonly_inputs: [resource],
          },
          worker_module: asset,
        };
      },
      execution: {
        createWorker: () => {
          throw new Error("no execution during attach");
        },
        resource: deny,
        document: deny,
        readonlyInput: deny,
        measurement: { begin: deny, complete: deny, reconcile: deny },
      },
    },
  });
  await runtime.attachNativeModuleLoan(call.loan_id);
  failure = { code: "llm.workbench.unavailable" };
  await assert.rejects(
    runtime.refresh(call.loan_id),
    (error) => error === failure,
  );
  assert.deepEqual(runtime.retainedLoanIds(), [call.loan_id]);
  failure = { code: "llm.workbench.task_interrupted_by_restart" };
  await assert.rejects(
    runtime.refresh(call.loan_id),
    (error) => error === failure,
  );
  assert.deepEqual(runtime.retainedLoanIds(), []);
  assert.equal(captures, 1);
  call = { ...call, loan_id: "loan.module.fresh" };
  failure = null;
  status = { ...status, loan_id: call.loan_id };
  assert.equal(
    (await runtime.attachNativeModuleLoan(call.loan_id)).ready,
    true,
  );
  assert.equal(captures, 2);
  status = { ...status, phase: "released" };
  await runtime.refresh(call.loan_id);
  await runtime.dispose();
});
