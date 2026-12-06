import assert from "node:assert/strict";
import test from "node:test";
import { createPrivateToolDesktopPorts } from "../src/platform/private-tool-desktop-ports.js";
import type {
  PrivateToolBinding,
  PrivateToolCall,
  PrivateToolJson,
} from "../src/platform/private-tool-host-runtime.js";
import {
  PRIVATE_TOOL_WORKER_CSP_PROFILE,
  PRIVATE_TOOL_WORKER_RUNTIME_VERSION,
  type PrivateToolWorkerAsset,
  type PrivateToolWorkerResource,
} from "../src/platform/private-tool-worker-contract.js";
import {
  createPrivateToolWorkerExecution,
  type PrivateToolWorkerPort,
  privateToolWorkerIdentity,
} from "../src/platform/private-tool-worker-runtime.js";
import {
  createUserDataDocumentStore,
  runUserDataDocumentStoreOperation,
} from "../src/tools/component-user-data/document-store.js";

const binding: PrivateToolBinding = {
  package_id: "fixture.tools",
  package_version: 1,
  package_digest: "a".repeat(64),
  handler_ref: "fixture.write",
  host_operation: "fixture.write",
  max_result_bytes: 65536,
};
const asset: PrivateToolWorkerAsset = {
  schema_version: 1,
  runtime_version: PRIVATE_TOOL_WORKER_RUNTIME_VERSION,
  csp_profile: PRIVATE_TOOL_WORKER_CSP_PROFILE,
  component_id: "fixture.component",
  module_ref: "fixture.component.tools",
  worker_path: `assets/private-tool-workers/${"e".repeat(64)}.js`,
  worker_sha256: "e".repeat(64),
  size_bytes: 12345,
  source_graph_sha256: "f".repeat(64),
  exports: [
    {
      package_id: binding.package_id,
      package_version: binding.package_version,
      handler_ref: binding.handler_ref,
      host_operation: binding.host_operation,
      export_name: "execute",
    },
  ],
};
function original(suffix = "a"): PrivateToolCall {
  return {
    loan_id: `loan.${suffix}`,
    request_id: `request.${suffix}`,
    authority_token: `native-secret.${suffix}`,
    caller: {
      owner_person_id: `owner.${suffix}`,
      workspace_id: `workspace.${suffix}`,
      caller_kind: "component",
      caller_id: "fixture.component",
      instance_id: `instance.${suffix}`,
    },
    declaration: {
      task_port_ref: `port.${suffix}`,
      caller_idempotency_key: `submit.${suffix}`,
      declaration_sha256: "b".repeat(64),
      bindings: [binding],
    },
    root: {
      parent_request_id: `parent.${suffix}`,
      root_execution_id: `root.${suffix}`,
      public_execution_ref: `public.${suffix}`,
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
      attempt_ref: `attempt.${suffix}`,
      idempotency_key: `idempotency.${suffix}`,
      effect_receipt_ref: null,
      execution_id: `child.${suffix}`,
      generation: 2,
      step_id: `step.${suffix}`,
      controller_request_sha256: "c".repeat(64),
      timeout_ms: 1000,
      request_sha256: "d".repeat(64),
      arguments: { execution_id: "model-forged", text: suffix },
    },
  };
}
const outcome = (result: PrivateToolJson = { accepted: true }) => ({
  status: "succeeded",
  disposition: "applied",
  retryable: false,
  retry_after_unix_ms: null,
  result,
  error: null,
});
const files: PrivateToolWorkerResource = {
  resource_ref: "files",
  kind: "directory",
  representation: "files",
  operations: ["read", "list", "atomic_replace"],
};
const document: PrivateToolWorkerResource = {
  resource_ref: "document",
  kind: "directory",
  representation: "document",
  operations: ["read", "list", "atomic_replace"],
};
function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}
function fixture(
  resources: readonly PrivateToolWorkerResource[] = [],
  operation: "execute" | "reconcile" = "execute",
) {
  const listeners = new Map<
    string,
    Set<(event: Readonly<{ data?: unknown; isTrusted: boolean }>) => void>
  >();
  const posts: Record<string, unknown>[] = [];
  const postListeners = new Set<(message: Record<string, unknown>) => void>();
  let terminated = 0;
  const worker: PrivateToolWorkerPort = {
    postMessage(message, transfer = []) {
      // Simulate a real transferable boundary, including buffer detachment.
      const cloned = structuredClone(message, { transfer }) as Record<
        string,
        unknown
      >;
      posts.push(cloned);
      for (const listener of postListeners) listener(cloned);
    },
    terminate() {
      terminated += 1;
    },
    listen(type, callback) {
      let set = listeners.get(type);
      if (set === undefined) {
        set = new Set();
        listeners.set(type, set);
      }
      set.add(callback);
      return () => {
        set.delete(callback);
      };
    },
  };
  const emit = (value: unknown, trusted = true) => {
    for (const listener of listeners.get("message") ?? [])
      listener({ data: value, isTrusted: trusted });
  };
  const io: unknown[] = [];
  const counts: number[] = [];
  let resource = async (
    call: PrivateToolCall,
    request: unknown,
  ): Promise<PrivateToolJson> => {
    io.push({ call, request });
    return { applied: true };
  };
  let doc = async (_call: PrivateToolCall, _request: unknown) => ({
    revision: 1,
    bytes: new Uint8Array([65]),
    recovered: false,
  });
  const execute = createPrivateToolWorkerExecution(
    binding,
    asset,
    resources,
    {
      createWorker: () => worker,
      resource: (call, request) => resource(call, request),
      document: (call, request) => doc(call, request),
      onOutstandingResource: (_call, count) => counts.push(count),
    },
    operation,
  );
  const invoke = (call = original()) => {
    const promise = execute(call);
    emit({
      protocol_version: 1,
      type: "ready",
      hardening_profile: PRIVATE_TOOL_WORKER_CSP_PROFILE,
      exports: ["execute"],
    });
    return promise;
  };
  const finish = (call = original(), result: unknown = outcome()) =>
    emit({
      protocol_version: 1,
      type: "outcome",
      invocation_id: call.request_id,
      outcome: result,
    });
  const request = (
    sequence: number,
    body: unknown,
    binary?: ArrayBuffer,
    call = original(),
  ) =>
    emit({
      protocol_version: 1,
      type: "resource",
      invocation_id: call.request_id,
      sequence,
      request: body,
      ...(binary === undefined ? {} : { binary }),
    });
  return {
    execute,
    worker,
    onPost: (listener: (message: Record<string, unknown>) => void) => {
      postListeners.add(listener);
      return () => {
        postListeners.delete(listener);
      };
    },
    invoke,
    finish,
    request,
    emit,
    posts,
    io,
    counts,
    terminated: () => terminated,
    crash: () => {
      for (const listener of listeners.get("error") ?? [])
        listener({ isTrusted: true });
    },
    setResource: (replacement: typeof resource) => {
      resource = replacement;
    },
    setDocument: (replacement: typeof doc) => {
      doc = replacement;
    },
  };
}
const tick = () => new Promise<void>((resolve) => setImmediate(resolve));

test("Worker receives frozen original attempt facts, never native authority, owner identity or model-substituted IDs", async () => {
  const call = original();
  const identity = privateToolWorkerIdentity(call);
  assert.equal(identity.execution_id, "child.a");
  assert.equal(identity.attempt_ref, "attempt.a");
  assert.equal(Object.isFrozen(identity), true);
  const f = fixture();
  const result = f.invoke(call);
  const posted = f.posts[0];
  assert.ok(posted);
  assert.deepEqual(posted.identity, identity);
  const encoded = JSON.stringify(posted);
  assert.ok(!encoded.includes(call.authority_token));
  assert.ok(!encoded.includes(call.caller.owner_person_id));
  assert.ok(!encoded.includes("owner_resources"));
  f.finish(call);
  assert.deepEqual(await result, outcome());
  assert.equal(f.terminated(), 1);
});

test("normal domain completion drains forgotten native IO before returning the measurement outcome", async () => {
  const f = fixture([files]);
  const committed = deferred<PrivateToolJson>();
  f.setResource(async (call, request) => {
    f.io.push({ call, request });
    return committed.promise;
  });
  const result = f.invoke();
  f.request(1, {
    operation: "file.atomic_replace",
    resource_ref: "files",
    relative_path: "result.json",
    bytes: [65],
  });
  f.finish();
  let returned = false;
  void result.then(() => {
    returned = true;
  });
  await tick();
  assert.equal(returned, false);
  assert.equal(f.terminated(), 1);
  assert.deepEqual(f.counts, [1]);
  committed.resolve({ applied: true });
  assert.deepEqual(await result, outcome());
  assert.deepEqual(f.counts, [1, 0, 0]);
  assert.equal(
    f.posts.length,
    1,
    "terminated caller receives no late native port reply",
  );
});

test("a failed forgotten IO cannot turn an early domain success into confirmed success", async () => {
  const f = fixture([files]);
  const ready = deferred<void>();
  f.setResource(async () => {
    await ready.promise;
    throw new Error("component.user_data_write_outcome_unknown");
  });
  const result = f.invoke();
  f.request(1, {
    operation: "file.atomic_replace",
    resource_ref: "files",
    relative_path: "result.json",
    bytes: [65],
  });
  f.finish();
  ready.resolve();
  assert.equal((await result).status, "outcome_unknown");
});

test("crash and deadline preserve already-dispatched IO custody and never repeat execution", async () => {
  for (const crash of [true, false]) {
    const f = fixture([files]);
    const committed = deferred<PrivateToolJson>();
    let writes = 0;
    f.setResource(async () => {
      writes += 1;
      return committed.promise;
    });
    const call = {
      ...original(),
      request: { ...original().request, timeout_ms: 30 },
    };
    const result = f.invoke(call);
    f.request(
      1,
      {
        operation: "file.atomic_replace",
        resource_ref: "files",
        relative_path: "result.json",
        bytes: [65],
      },
      undefined,
      call,
    );
    if (crash) f.crash();
    assert.equal((await result).status, "outcome_unknown");
    assert.equal(writes, 1);
    assert.equal(f.counts.at(-1), 1);
    committed.resolve({ applied: true });
    await tick();
    assert.equal(f.counts.at(-1), 0);
    assert.equal(writes, 1);
    assert.equal(f.terminated(), 1);
  }
});

test("document IO transfers a private snapshot without detaching the controller's live buffer", async () => {
  const f = fixture([document]);
  const originalBytes = new Uint8Array(1024 * 1024).fill(65);
  let savedBytes: Uint8Array | undefined;
  f.setDocument(async (_call, request) => {
    savedBytes = (request as { bytes: Uint8Array }).bytes;
    return { revision: 4, bytes: originalBytes, recovered: false };
  });
  const result = f.invoke();
  const requestBytes = new Uint8Array(1024 * 1024).fill(66);
  f.request(
    1,
    {
      operation: "document.save",
      resource_ref: "document",
      expected_revision: 3,
      byte_length: requestBytes.length,
    },
    requestBytes.buffer,
  );
  await tick();
  assert.equal(savedBytes?.byteLength, 1024 * 1024);
  assert.notEqual(savedBytes?.buffer, requestBytes.buffer);
  const reply = f.posts[1];
  assert.ok(reply);
  assert.equal((reply.binary as ArrayBuffer).byteLength, 1024 * 1024);
  assert.equal(originalBytes.byteLength, 1024 * 1024);
  assert.deepEqual(reply.value, {
    revision: 4,
    recovered: false,
    byte_length: 1024 * 1024,
  });
  f.finish();
  assert.equal((await result).status, "succeeded");
});

test("unaccepted resources, second writers, traversal, binary mismatches and sequence replay fail closed", async () => {
  for (const request of [
    {
      operation: "file.atomic_replace",
      resource_ref: "not-declared",
      relative_path: "result",
      bytes: [1],
    },
    {
      operation: "file.atomic_replace",
      resource_ref: "document",
      relative_path: "head-0.json",
      bytes: [1],
    },
    {
      operation: "file.read",
      resource_ref: "files",
      relative_path: "../foreign",
    },
    {
      operation: "file.read",
      resource_ref: "files",
      relative_path: "C:/foreign",
    },
    {
      operation: "file.read",
      resource_ref: "files",
      relative_path: "\u0085foreign",
    },
    {
      operation: "document.save",
      resource_ref: "document",
      expected_revision: 0,
      byte_length: 3,
    },
    { operation: "owner.finish", resource_ref: "document" },
  ]) {
    const f = fixture([files, document]);
    const result = f.invoke();
    f.request(1, request);
    assert.equal((await result).status, "outcome_unknown");
    assert.equal(f.io.length, 0);
  }
  const f = fixture([files]);
  const result = f.invoke();
  f.request(2, {
    operation: "file.read",
    resource_ref: "files",
    relative_path: "file",
  });
  assert.equal((await result).status, "outcome_unknown");
  assert.equal(f.io.length, 0);
});

test("parallel original calls cannot cross-deliver resource replies or terminal outcomes", async () => {
  const left = fixture(),
    right = fixture();
  const a = original("left"),
    b = original("right");
  const first = left.invoke(a),
    second = right.invoke(b);
  left.finish(b);
  right.finish(b, outcome({ right: true }));
  assert.equal((await first).status, "outcome_unknown");
  assert.deepEqual((await second).result, { right: true });
  assert.equal(
    (left.posts[0]?.identity as { execution_id: string }).execution_id,
    "child.left",
  );
  assert.equal(
    (right.posts[0]?.identity as { execution_id: string }).execution_id,
    "child.right",
  );
});

test("synthetic main events and domain-supplied execution/measurement claims are not accepted", async () => {
  const f = fixture();
  const result = f.invoke();
  f.emit(
    {
      protocol_version: 1,
      type: "outcome",
      invocation_id: "request.a",
      outcome: outcome(),
    },
    false,
  );
  f.finish(original(), { ...outcome(), executed: true, effect: false });
  assert.equal((await result).status, "outcome_unknown");
});

test("asset locators and selected exports must match the exact native binding before creating a Worker", () => {
  const selected = asset.exports[0];
  assert.ok(selected);
  const ports = {
    createWorker: () => {
      throw new Error("must not be reached");
    },
    resource: async () => null,
    document: async () => ({ revision: 0, bytes: null, recovered: false }),
  };
  for (const candidate of [
    { ...asset, worker_path: "https://example.invalid/worker.js" },
    { ...asset, exports: [] },
    { ...asset, exports: [selected, selected] },
    {
      ...asset,
      runtime_version: "unknown" as typeof PRIVATE_TOOL_WORKER_RUNTIME_VERSION,
    },
  ])
    assert.throws(
      () => createPrivateToolWorkerExecution(binding, candidate, [], ports),
      /module_unavailable/,
    );
});

test("same-attempt reconcile selects a read-only Worker mode and cannot replay writes", async () => {
  const f = fixture([files, document], "reconcile");
  const call = original();
  const result = f.invoke(call);
  const invoke = f.posts[0];
  assert.equal(invoke?.operation, "reconcile");
  assert.deepEqual(invoke?.identity, privateToolWorkerIdentity(call));
  assert.equal(
    call.request.operation,
    "execute",
    "the original native proof is not rewritten",
  );
  const resources = invoke?.resources as PrivateToolWorkerResource[];
  assert.ok(
    resources.every((item) => !item.operations.includes("atomic_replace")),
  );
  f.request(
    1,
    {
      operation: "document.save",
      resource_ref: "document",
      expected_revision: 0,
      byte_length: 1,
    },
    new Uint8Array([65]).buffer,
  );
  assert.equal((await result).status, "outcome_unknown");
  assert.equal(f.io.length, 0);
});

test("component-relative execution adapter expands captured file and original-store paths exactly once without exposing roots", async () => {
  const f = fixture();
  const call = original();
  const fileRoot = "instances/original/input.txt",
    documentRoot = "instances/original/namespace";
  const content = new Map<string, Uint8Array>([
    [fileRoot, new Uint8Array([65])],
  ]);
  const nativeRequests: {
    relative_path: string;
    resource_ref: string;
    operation: string;
  }[] = [];
  const ports = createPrivateToolDesktopPorts(
    {
      listen: async () => () => {},
      invokeEnvelope: async () => {
        throw new Error("fixture.unused_prepare");
      },
      command: async <T>(
        name: string,
        _protocol: string,
        payload: unknown,
      ): Promise<T> => {
        if (name === "private_tool_host_measurement") {
          const request = (payload as { request: { operation: string } })
            .request;
          if (request.operation === "begin") return { state: "started" } as T;
          throw new Error("fixture.measurement_complete_gate");
        }
        assert.equal(name, "private_tool_host_resource");
        const request = payload as {
          call: PrivateToolCall;
          resource_ref: string;
          relative_path: string;
          operation: string;
          bytes?: number[];
        };
        assert.deepEqual(request.call, call);
        assert.ok(
          request.resource_ref === "files"
            ? request.relative_path === fileRoot
            : request.relative_path.startsWith(`${documentRoot}/`),
        );
        nativeRequests.push(request);
        if (request.operation === "read")
          return {
            bytes: content.has(request.relative_path)
              ? Array.from(content.get(request.relative_path) ?? [])
              : null,
          } as T;
        if (request.operation === "list")
          return {
            entries: [...content]
              .filter(
                ([path]) =>
                  path.startsWith(`${request.relative_path}/`) &&
                  !path.slice(request.relative_path.length + 1).includes("/"),
              )
              .map(([path, bytes]) => ({
                name: path.slice(request.relative_path.length + 1),
                kind: "file",
                size_bytes: bytes.length,
              })),
          } as T;
        assert.equal(request.operation, "atomic_replace");
        assert.ok(request.bytes);
        content.set(request.relative_path, Uint8Array.from(request.bytes));
        return { applied: true } as T;
      },
    },
    { createWorker: () => f.worker },
  );
  const worker = ports.worker;
  assert.ok(worker);
  const denyOrdinary = async (): Promise<never> => {
    throw new Error("ordinary port must not be used");
  };
  const store = createUserDataDocumentStore({
    read: denyOrdinary,
    list: denyOrdinary,
    atomicReplace: denyOrdinary,
    delete: denyOrdinary,
  });
  const handler = worker.createHandler(
    binding,
    asset,
    [
      {
        resource_ref: "files",
        kind: "file",
        representation: "files",
        operations: ["read"],
      },
      document,
    ],
    [
      {
        resource_ref: "document",
        relative_path: documentRoot,
        operations: ["read", "list", "atomic_replace"],
        operate: (port, request) =>
          runUserDataDocumentStoreOperation(store, port, async (operation) => {
            assert.equal(request.operation, "save");
            assert.ok(
              request.expected_revision !== undefined &&
                request.bytes !== undefined,
            );
            await operation.save(request.expected_revision, request.bytes);
            return operation.load();
          }),
      },
    ],
    [
      {
        resource_ref: "files",
        kind: "file",
        relative_path: fileRoot,
        operations: ["read"],
      },
      {
        resource_ref: "document",
        kind: "directory",
        relative_path: documentRoot,
        operations: ["read", "list", "atomic_replace"],
      },
    ],
  );
  const result = assert.rejects(
    Promise.resolve(handler.execute({ call })),
    /fixture.measurement_complete_gate/,
  );
  await tick();
  f.emit({
    protocol_version: 1,
    type: "ready",
    hardening_profile: PRIVATE_TOOL_WORKER_CSP_PROFILE,
    exports: ["execute"],
  });
  assert.ok(!JSON.stringify(f.posts[0]).includes(fileRoot));
  assert.ok(!JSON.stringify(f.posts[0]).includes(documentRoot));
  f.request(1, {
    operation: "file.read",
    resource_ref: "files",
    relative_path: "",
  });
  await tick();
  const replied = deferred<Record<string, unknown>>();
  const stop = f.onPost((message) => {
    if (message.type === "resource_result" && message.sequence === 2) {
      replied.resolve(message);
    }
  });
  f.request(
    2,
    {
      operation: "document.save",
      resource_ref: "document",
      expected_revision: 0,
      byte_length: 1,
    },
    new Uint8Array([66]).buffer,
  );
  assert.equal((await replied.promise).ok, true);
  stop();
  assert.ok(content.has(`${documentRoot}/head-0.json`));
  assert.ok(
    nativeRequests.some((request) =>
      request.relative_path.startsWith(`${documentRoot}/chunks/`),
    ),
  );
  assert.equal(
    nativeRequests.filter((request) => request.relative_path === fileRoot)
      .length,
    1,
  );
  f.finish();
  await result;
});
