import assert from "node:assert/strict";
import test from "node:test";
import type {
  CommandEnvelope,
  CommandResponseEnvelope,
} from "../../../.tmp/yichen-contracts/index.js";
import type { ComponentAuthorRuntimePort } from "../src/components/component-authoring-api.js";
import { bindComponentStandardToolRequirements } from "../src/components/component-standard-tool-authority.js";
import { requireStandardLlmWorkbenchTool as requireComponentWorkbench } from "../src/components/component-standard-tools/llm-workbench.js";
import type {
  ComponentLlmWorkbenchScope,
  ComponentWorkbenchTaskSubmitResponse,
} from "../src/platform/component-llm-workbench-runtime.js";
import { PROTOCOL_VERSION } from "../src/platform/ipc-client.js";
import {
  bindComponentWorkbenchPrivateDocuments,
  type ComponentWorkbenchPrivateTaskSubmitRequest,
  type ComponentWorkbenchPrivateToolDeclarationDraft,
  type ComponentWorkbenchPrivateToolsPrepareRequest,
  type ComponentWorkbenchPrivateToolsRegistration,
  createPrivateToolCompositionRuntime,
  type PrivateToolCompositionPorts,
} from "../src/platform/private-tool-composition-runtime.js";
import {
  createPrivateToolDesktopPorts,
  PRIVATE_TOOL_LOAN_CHANGED_EVENT,
  type PrivateToolDesktopBridge,
} from "../src/platform/private-tool-desktop-ports.js";
import type {
  PrivateToolCall,
  PrivateToolCallerScope,
  PrivateToolHostResult,
  PrivateToolLoanPhase,
  PrivateToolNativeLoanStatus,
  PrivateToolResultSubmission,
} from "../src/platform/private-tool-host-runtime.js";
import { createLazyPrivateToolScope } from "../src/platform/private-tool-lazy-scope.js";
import { isPrivateToolCapturedOwnerResources } from "../src/platform/private-tool-owner-resources.js";
import {
  createPrivateToolOwner,
  type PrivateToolOwnerStatus,
} from "../src/platform/private-tool-owner-runtime.js";
import {
  PRIVATE_TOOL_WORKER_CSP_PROFILE,
  PRIVATE_TOOL_WORKER_RUNTIME_VERSION,
  type PrivateToolWorkerAsset,
} from "../src/platform/private-tool-worker-contract.js";
import { standardLlmWorkbenchTool } from "../src/tools/standard-tools/llm-workbench.js";
import {
  bindPrivateToolDocumentScope,
  privateToolDocumentScope,
} from "../src/tools/standard-tools/private-tool-document-host.js";
import { privateToolOwnerReceiptFixture } from "./fixtures/private-tool-owner-receipt-fixture.js";

const dimensions = [
  "wall_time_ms",
  "active_time_ms",
  "tool_cost_units",
  "search_queries",
  "page_reads",
  "site_rate_units",
  "model_retries",
  "tool_retries",
  "protocol_corrections",
  "main_lease_ms",
  "child_lease_ms",
  "artifact_bytes",
  "model_projection_bytes",
  "ui_projection_bytes",
  "step_working_set_bytes",
  "database_write_bytes",
] as const;
function must<T>(value: T | undefined): T {
  assert.ok(value !== undefined, "fixture value must exist");
  return value;
}
function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return { resolve, reject, promise };
}
function draft(): ComponentWorkbenchPrivateToolDeclarationDraft {
  return {
    schema_version: "1.0",
    packages: [
      {
        package_id: "caller.tools",
        package_version: 1,
        tools: [
          {
            name: "caller.write",
            version: "1.0.0",
            description: "Write caller-owned result",
            argument_schema: { type: "object", additionalProperties: false },
            handler_ref: "caller.write",
            host_operation: "caller.write",
            max_calls_per_step: 1,
            timeout_ms: 1000,
            max_result_bytes: 65536,
          },
        ],
        reservations: [
          { handler_ref: "caller.write", reservation: { wall_time_ms: 1000 } },
        ],
      },
    ],
  };
}
const workerAsset: PrivateToolWorkerAsset = {
  schema_version: 1,
  component_id: "component.fixture",
  module_ref: "component.fixture.tools",
  runtime_version: PRIVATE_TOOL_WORKER_RUNTIME_VERSION,
  csp_profile: PRIVATE_TOOL_WORKER_CSP_PROFILE,
  worker_path: `assets/private-tool-workers/${"e".repeat(64)}.js`,
  worker_sha256: "e".repeat(64),
  source_graph_sha256: "f".repeat(64),
  size_bytes: 1024,
  exports: [
    {
      package_id: "caller.tools",
      package_version: 1,
      handler_ref: "caller.write",
      host_operation: "caller.write",
      export_name: "execute",
    },
  ],
};
function scope(instance = "instance.fixture"): ComponentLlmWorkbenchScope {
  return { componentId: "component.fixture", instanceId: instance };
}
function caller(value: ComponentLlmWorkbenchScope): PrivateToolCallerScope {
  return {
    owner_person_id: "owner.fixture",
    workspace_id: "workspace.fixture",
    caller_kind: "component",
    caller_id: value.componentId,
    instance_id: value.instanceId,
  };
}
function task(
  key = "task.fixture",
): ComponentWorkbenchPrivateTaskSubmitRequest {
  return {
    caller_idempotency_key: key,
    goal: "Write a result",
    acceptance_contract: {
      summary: "Result exists",
      criteria: ["Durable caller receipt"],
    },
  };
}
function hostResult(
  call: PrivateToolCall,
  overrides: Partial<PrivateToolHostResult> = {},
): PrivateToolHostResult {
  return {
    attempt_ref: call.request.attempt_ref,
    result_ref: `result-${call.loan_id}`,
    status: "succeeded",
    disposition: "applied",
    executed: true,
    effect: true,
    outcome_known: true,
    retryable: false,
    result: { file_ref: "caller:file-one", owner_revision: 7 },
    cumulative_usage: Object.fromEntries(
      dimensions.map((name) => [name, { state: "known", value: 0 }]),
    ),
    measurement_provenance: [
      {
        authority_ref: "caller.receipt",
        attempt_ref: call.request.attempt_ref,
      },
    ],
    error: null,
    completed_at_unix_ms: 100,
    ...overrides,
  };
}
let serial = 0;
async function fixture(
  options: {
    beforeReady?: Promise<void>;
    worker?: PrivateToolCompositionPorts["worker"];
    owner?: PrivateToolCompositionPorts["owner"];
  } = {},
) {
  const prefix = ++serial;
  let callListener: ((payload: unknown) => Promise<void>) | null = null;
  let changeListener: ((loanId: string) => Promise<void>) | null = null;
  const statuses = new Map<string, PrivateToolNativeLoanStatus>();
  const registrations = new Map<
    string,
    ComponentWorkbenchPrivateToolsRegistration
  >();
  const calls = new Map<string, PrivateToolCall>();
  const submissions: {
    scope: ComponentLlmWorkbenchScope;
    loanId: string;
    request: ComponentWorkbenchPrivateTaskSubmitRequest;
  }[] = [];
  const results: PrivateToolResultSubmission[] = [];
  const diagnostics: string[] = [];
  const statusErrors = new Map<string, unknown>();
  const statusReads: string[] = [];
  const recoveries: string[] = [];
  const prepared: { scope: ComponentLlmWorkbenchScope; wire: unknown }[] = [];
  const released: string[] = [];
  let prepareFailure = false,
    recoverAbsent = false,
    submitFailure = false,
    releaseFailure = false;
  let staleSession = false;
  let nextRegistration:
    | ((
        value: ComponentWorkbenchPrivateToolsRegistration,
      ) => ComponentWorkbenchPrivateToolsRegistration)
    | null = null;
  let resultHook: (() => void) | null = null;
  let releaseReceipt: unknown;
  const ports: PrivateToolCompositionPorts = {
    ...(options.worker === undefined ? {} : { worker: options.worker }),
    ...(options.owner === undefined ? {} : { owner: options.owner }),
    host: {
      listenCalls: async (listener) => {
        await options.beforeReady;
        callListener = listener;
        return () => {
          callListener = null;
        };
      },
      listenLoanChanges: async (listener) => {
        changeListener = listener;
        return () => {
          changeListener = null;
        };
      },
      claimCall: async (call) => {
        if (
          staleSession ||
          JSON.stringify(calls.get(call.loan_id)) !== JSON.stringify(call)
        )
          throw new Error("native.owner_or_call_mismatch");
        return { authorized: true };
      },
      readLoanStatus: async (owner, loanId) => {
        statusReads.push(loanId);
        if (statusErrors.has(loanId)) throw statusErrors.get(loanId);
        if (
          staleSession ||
          JSON.stringify(owner) !==
            JSON.stringify(registrations.get(loanId)?.caller)
        )
          throw new Error("native.owner_epoch_mismatch");
        return structuredClone(statuses.get(loanId));
      },
      submitResult: async (_owner, submission) => {
        results.push(structuredClone(submission));
        resultHook?.();
        return { recorded: true, duplicate: false };
      },
      onDiagnostic: (entry) => diagnostics.push(entry.code),
    },
    createPreparation: (owner, wire) => {
      let original: ComponentWorkbenchPrivateToolsRegistration | null = null;
      return {
        run: async () => {
          prepared.push({ scope: owner, wire: structuredClone(wire) });
          const registration: ComponentWorkbenchPrivateToolsRegistration = {
            loan_id: `loan-${prefix}-${prepared.length}`,
            caller: caller(owner),
            declaration: {
              task_port_ref: "port.fixture",
              caller_idempotency_key: wire.caller_idempotency_key,
              declaration_sha256: "a".repeat(64),
              bindings: [
                {
                  package_id: "caller.tools",
                  package_version: 1,
                  package_digest: "b".repeat(64),
                  handler_ref: "caller.write",
                  host_operation: "caller.write",
                  max_result_bytes: 65536,
                },
              ],
            },
            ...(wire.owner_resources?.length
              ? {
                  // This mock represents the native capture response, not the production source of a grant.
                  captured_owner_resources: wire.owner_resources.map(
                    ({ resource_ref, kind, relative_path, operations }) => ({
                      resource_ref,
                      kind,
                      relative_path,
                      operations,
                    }),
                  ),
                }
              : {}),
          };
          original = nextRegistration?.(registration) ?? registration;
          registrations.set(original.loan_id, original);
          statuses.set(original.loan_id, {
            loan_id: original.loan_id,
            declaration_sha256: original.declaration.declaration_sha256,
            phase: "borrowed",
            root: null,
            attempts: [],
          });
          if (prepareFailure) throw new Error("lost.prepare.response");
          return structuredClone(original);
        },
        recover: async () => {
          recoveries.push(wire.caller_idempotency_key);
          if (original !== null) {
            if (statusErrors.has(original.loan_id))
              throw statusErrors.get(original.loan_id);
            if (
              submissions.some((value) => value.loanId === original?.loan_id) ||
              statuses.get(original.loan_id)?.root !== null
            )
              throw Object.assign(
                new Error("Native prepare already submitted"),
                {
                  code: "llm.workbench.private_tool.prepare_already_submitted",
                },
              );
          }
          return recoverAbsent ? null : structuredClone(original);
        },
      };
    },
    submit: async (owner, loanId, request) => {
      submissions.push({
        scope: owner,
        loanId,
        request: structuredClone(request),
      });
      const status = must(statuses.get(loanId));
      statuses.set(loanId, { ...status, phase: "admission_pending" });
      if (submitFailure) throw new Error("lost.submit.response");
      return {
        schema_version: "2.0",
        operation: "llm.task.submit.result",
        caller_idempotency_key: request.caller_idempotency_key,
        task_port_ref: "port.fixture",
        disposition: "admitted",
        admitted: true,
        retryable: false,
        retry_after_unix_ms: null,
        execution_ref: `task:${loanId}`,
        lifecycle_state: "queued",
        display: null,
        error: null,
      } satisfies ComponentWorkbenchTaskSubmitResponse;
    },
    releaseUnused: async (_owner, loanId) => {
      released.push(loanId);
      const status = must(statuses.get(loanId));
      if (releaseFailure || !["borrowed", "released"].includes(status.phase))
        throw new Error("native.release_not_permitted");
      statuses.set(loanId, { ...status, phase: "released" });
      return releaseReceipt ?? { released: true, loan_id: loanId };
    },
  };
  const runtime = createPrivateToolCompositionRuntime(ports);
  if (options.beforeReady === undefined) await runtime.ready;
  const request = (
    key = "task.fixture",
    execute = async ({ call }: { call: PrivateToolCall }) => hostResult(call),
    reconcile?: (context: {
      call: PrivateToolCall;
      last_result: PrivateToolHostResult | null;
    }) => Promise<PrivateToolHostResult | null>,
  ): ComponentWorkbenchPrivateToolsPrepareRequest => ({
    caller_idempotency_key: key,
    declaration: draft(),
    handlers: [
      {
        package_id: "caller.tools",
        package_version: 1,
        handler_ref: "caller.write",
        host_operation: "caller.write",
        execute,
        ...(reconcile === undefined ? {} : { reconcile }),
      },
    ],
  });
  const phase = (loanId: string, phase_: PrivateToolLoanPhase) => {
    statuses.set(loanId, { ...must(statuses.get(loanId)), phase: phase_ });
  };
  const makeCall = (loanId: string): PrivateToolCall => {
    const registration = must(registrations.get(loanId));
    const root = {
      parent_request_id: `parent-${loanId}`,
      root_execution_id: `root-${loanId}`,
      public_execution_ref: `task:${loanId}`,
      external_task_ref: null,
    };
    const call: PrivateToolCall = {
      ...registration,
      request_id: `request-${loanId}`,
      authority_token: `token-${loanId}`,
      root,
      request: {
        schema_version: "1.0",
        operation: "execute",
        ...must(registration.declaration.bindings[0]),
        attempt_ref: "attempt.same",
        idempotency_key: "idempotency.same",
        effect_receipt_ref: null,
        current_owner_epoch: "epoch.original",
        arguments: { value: loanId },
        execution_id: `child-${loanId}`,
        generation: 1,
        step_id: "step.same",
        controller_request_sha256: "c".repeat(64),
        timeout_ms: 1000,
        request_sha256: "d".repeat(64),
      },
    };
    // max_result_bytes belongs only to the binding, not the transport request.
    delete (call.request as unknown as Record<string, unknown>)
      .max_result_bytes;
    const {
      schema_version: _schema,
      operation: _op,
      arguments: _args,
      effect_receipt_ref: _effect,
      timeout_ms: _timeout,
      request_sha256: _requestSha,
      ...identity
    } = call.request;
    statuses.set(loanId, {
      loan_id: loanId,
      declaration_sha256: registration.declaration.declaration_sha256,
      phase: "active",
      root,
      attempts: [
        {
          identity: { ...identity, current_owner_epoch: "epoch.original" },
          request_id: call.request_id,
          request_sha256: call.request.request_sha256,
          phase: "pending",
        },
      ],
    });
    calls.set(loanId, call);
    return call;
  };
  return {
    runtime,
    request,
    prepared,
    submissions,
    results,
    released,
    diagnostics,
    statusErrors,
    statusReads,
    recoveries,
    statuses,
    registrations,
    phase,
    makeCall,
    emit: async (call: PrivateToolCall) => {
      assert.ok(callListener);
      await callListener(call);
    },
    changed: async (loanId: string) => {
      assert.ok(changeListener);
      await changeListener(loanId);
    },
    setPrepareFailure: (value = true) => {
      prepareFailure = value;
    },
    setRecoverAbsent: (value = true) => {
      recoverAbsent = value;
    },
    setSubmitFailure: (value = true) => {
      submitFailure = value;
    },
    setReleaseFailure: (value = true) => {
      releaseFailure = value;
    },
    setStaleSession: (value = true) => {
      staleSession = value;
    },
    changeRegistration: (callback: typeof nextRegistration) => {
      nextRegistration = callback;
    },
    onResult: (callback: typeof resultHook) => {
      resultHook = callback;
    },
    setReleaseReceipt: (value: unknown) => {
      releaseReceipt = value;
    },
    close: async () => {
      staleSession = false;
      for (const loanId of runtime.retainedLoanIds()) {
        phase(loanId, "released");
        await runtime.refresh(loanId).catch(() => undefined);
      }
      await runtime.dispose().catch(() => undefined);
    },
  };
}

test("private prepare waits for both native listeners before issuing any declaration", async () => {
  const ready = deferred<void>();
  const f = await fixture({ beforeReady: ready.promise });
  const prepared = f.runtime.forScope(scope()).prepare(f.request());
  await Promise.resolve();
  assert.equal(f.prepared.length, 0);
  ready.resolve();
  const handle = await prepared;
  assert.equal(f.prepared.length, 1);
  await handle.releaseUnused();
  await f.runtime.dispose();
});

test("renderer private preparation cannot claim the native Task draft operation", async () => {
  const f = await fixture();
  const input = f.request();
  (must(must(input.declaration.packages[0]).tools[0]) as { host_operation: string })
    .host_operation = "llm.workbench.task_draft.v1";
  await assert.rejects(f.runtime.forScope(scope()).prepare(input), /task_draft_grant_required/);
  assert.equal(f.prepared.length, 0);
  await f.runtime.dispose();
});

test("same scoped declaration is immutable and coalesces concurrent prepare without another borrow", async () => {
  const f = await fixture();
  const tool = f.runtime.forScope(scope());
  const input = f.request();
  const first = tool.prepare(input),
    second = tool.prepare(input);
  assert.equal(first, second);
  (
    must(must(input.declaration.packages[0]).tools[0]) as {
      description: string;
    }
  ).description = "Changed after prepare";
  const handle = await first;
  assert.equal(handle, await second);
  assert.equal(f.prepared.length, 1);
  assert.deepEqual(
    (must(f.prepared[0]).wire as { declaration: unknown }).declaration,
    draft(),
  );
  const conflict = {
    ...input,
    declaration: { ...input.declaration, schema_version: "2.0" as "1.0" },
  };
  await assert.rejects(tool.prepare(conflict), /preparation_conflict/);
  await handle.releaseUnused();
  await f.runtime.dispose();
});

test("missing, duplicate and mismatched handlers fail before native preparation", async () => {
  const f = await fixture();
  const input = f.request();
  assert.ok(input.handlers);
  for (const handlers of [
    [],
    [...input.handlers, ...input.handlers],
    [{ ...must(input.handlers[0]), host_operation: "other.write" }],
  ])
    await assert.rejects(
      f.runtime.forScope(scope()).prepare({ ...input, handlers }),
      /scope_mismatch/,
    );
  assert.equal(f.prepared.length, 0);
  await f.runtime.dispose();
});

test("native Worker composition rejects closures, resolves original documents and binds only native catalog exports", async () => {
  const steps: string[] = [];
  const f = await fixture({
    worker: {
      module: async () => {
        steps.push("native-module");
        return workerAsset;
      },
      createHandler: (
        binding,
        asset,
        resources,
        documents,
        nativeResources,
      ) => {
        steps.push("register-worker");
        assert.equal(asset, workerAsset);
        assert.equal(resources[0]?.representation, "document");
        assert.equal(
          documents[0]?.relative_path,
          "instances/original/registered",
        );
        assert.equal(
          nativeResources[0]?.relative_path,
          "instances/original/registered",
        );
        assert.equal("relative_path" in must(resources[0]), false);
        return { binding, execute: ({ call }) => hostResult(call) };
      },
    },
  });
  const tool = f.runtime.forScope(scope());
  await assert.rejects(tool.prepare(f.request()), /worker_module_required/);
  assert.equal(f.prepared.length, 0);
  bindComponentWorkbenchPrivateDocuments(tool, async (resources) => {
    steps.push("original-store-lookup");
    assert.equal(resources[0]?.namespace, "registered");
    return [
      {
        resource_ref: "doc",
        relative_path: "instances/original/registered",
        operations: ["read", "list", "atomic_replace"],
        operate: async () => ({
          revision: 1,
          bytes: new Uint8Array([65]),
          recovered: false,
        }),
      },
    ];
  });
  const input: ComponentWorkbenchPrivateToolsPrepareRequest = {
    caller_idempotency_key: "worker.task",
    declaration: draft(),
    module_ref: workerAsset.module_ref,
    document_resources: [
      {
        resource_ref: "doc",
        namespace: "registered",
        operations: ["read", "list", "atomic_replace"],
      },
    ],
  };
  const prepared = await tool.prepare(input);
  assert.deepEqual(steps, [
    "original-store-lookup",
    "native-module",
    "register-worker",
  ]);
  const wire = f.prepared[0]?.wire as Record<string, unknown>;
  assert.equal(Object.hasOwn(wire, "document_resources"), false);
  assert.equal(Object.hasOwn(wire, "handlers"), false);
  assert.deepEqual(wire.resources, [
    {
      resource_ref: "doc",
      kind: "directory",
      relative_path: "instances/original/registered",
      operations: ["read", "list", "atomic_replace"],
    },
  ]);
  assert.equal(await tool.prepare(structuredClone(input)), prepared);
  await prepared.releaseUnused();
  await f.runtime.dispose();
});

test("document owners cannot be invented and overlapping raw directory grants cannot bypass the original store", async () => {
  const f = await fixture({
    worker: {
      module: async () => workerAsset,
      createHandler: (binding) => ({
        binding,
        execute: ({ call }) => hostResult(call),
      }),
    },
  });
  const input: ComponentWorkbenchPrivateToolsPrepareRequest = {
    caller_idempotency_key: "missing.owner",
    declaration: draft(),
    module_ref: workerAsset.module_ref,
    document_resources: [
      { resource_ref: "doc", namespace: "registered", operations: ["read"] },
    ],
  };
  const missing = f.runtime.forScope(scope("missing"));
  await assert.rejects(missing.prepare(input), /document_owner_required/);
  const tool = f.runtime.forScope(scope("registered"));
  bindComponentWorkbenchPrivateDocuments(tool, async () => [
    {
      resource_ref: "doc",
      relative_path: "instances/original/registered",
      operations: ["read"],
      operate: async () => ({ revision: 0, bytes: null, recovered: false }),
    },
  ]);
  for (const path of [
    "",
    "instances",
    "instances/original/registered",
    "instances/original/registered/head-0.json",
  ])
    await assert.rejects(
      tool.prepare({
        ...input,
        caller_idempotency_key: `overlap.${path || "root"}`,
        resources: [
          {
            resource_ref: "raw",
            kind: "directory",
            relative_path: path,
            operations: ["read", "atomic_replace"],
          },
        ],
      }),
      /document_resource_conflict/,
    );
  assert.equal(f.prepared.length, 0);
  await f.runtime.dispose();
});

test("real lazy private entry carries the original scope to its framework document owner across prepare and recovery", async () => {
  const f = await fixture({
    worker: {
      module: async () => workerAsset,
      createHandler: (binding) => ({
        binding,
        execute: ({ call }) => hostResult(call),
      }),
    },
  });
  const captured = scope();
  let loads = 0,
    owners = 0;
  bindPrivateToolDocumentScope(captured, async (resources) => {
    owners += 1;
    return resources.map((resource) => ({
      resource_ref: resource.resource_ref,
      relative_path: `instances/original/${resource.namespace}`,
      operations: resource.operations,
      operate: async () => ({ revision: 0, bytes: null, recovered: false }),
    }));
  });
  assert.equal(privateToolDocumentScope({ ...captured }), undefined);
  const lazy = createLazyPrivateToolScope(captured, async () => {
    loads += 1;
    return {
      forScope: (received) => {
        assert.equal(received, captured);
        return f.runtime.forScope(received);
      },
    };
  });
  const input: ComponentWorkbenchPrivateToolsPrepareRequest = {
    caller_idempotency_key: "lazy.task",
    module_ref: workerAsset.module_ref,
    declaration: draft(),
    document_resources: [
      {
        resource_ref: "doc",
        namespace: "lazy-target",
        operations: ["read", "list", "atomic_replace"],
      },
    ],
  };
  f.setPrepareFailure();
  await assert.rejects(lazy.prepare(input), /lost.prepare.response/);
  const recovered = await lazy.recoverPrepare(input.caller_idempotency_key);
  assert.ok(recovered);
  assert.equal(owners, 1);
  assert.equal(loads, 2);
  assert.equal(f.prepared.length, 1);
  await lazy.releaseUnused(input.caller_idempotency_key);
  await f.runtime.dispose();
});

test("resolved lazy cache rechecks native owner epoch without reborrowing and leaves fresh keys independent", async () => {
  const f = await fixture();
  const captured = scope();
  const lazy = createLazyPrivateToolScope(captured, async () => f.runtime);
  const input = f.request("old.task");
  const original = await lazy.prepare(input);
  f.setStaleSession();
  await assert.rejects(lazy.prepare(input), /owner_epoch_mismatch/);
  await assert.rejects(
    lazy.recoverPrepare(input.caller_idempotency_key),
    /owner_epoch_mismatch/,
  );
  assert.equal(f.prepared.length, 1);
  f.setStaleSession(false);
  const fresh = await lazy.prepare({
    ...input,
    caller_idempotency_key: "fresh.task",
  });
  assert.notEqual(fresh.loanId, original.loanId);
  assert.equal(f.prepared.length, 2);
  await original.releaseUnused();
  await fresh.releaseUnused();
  await f.runtime.dispose();
});

test("execution Released detaches only handlers while the independent owner survives until native fully released", async () => {
  let ownerPhase: PrivateToolOwnerStatus["phase"] = "awaiting_consumption";
  let ownerReads = 0;
  const f = await fixture({
    owner: (loanId, resources) =>
      createPrivateToolOwner(loanId, resources, {
        command: async <T>(_name: string, protocol: string): Promise<T> => {
          assert.equal(protocol, "llm.workbench.private_tools.owner.status");
          ownerReads += 1;
          return {
            schema_version: "1.0",
            loan_id: loanId,
            phase: ownerPhase,
            execution_ref: "execution.fixture",
            target: null,
            report: null,
            consumption_receipt: null,
            acknowledgement_request: null,
            acknowledgement_response: null,
            execution_released: true,
            finished:
              ownerPhase === "fully_released"
                ? privateToolOwnerReceiptFixture(
                    loanId,
                    "owner",
                    "instances/original/registered",
                  ).finished
                : null,
          } as T;
        },
        listen: async () => () => {},
      }),
  });
  const input = {
    ...f.request(),
    owner_resources: [
      {
        resource_ref: "owner",
        kind: "directory" as const,
        relative_path: "instances/original/registered",
        operations: ["read" as const],
      },
    ],
    owner_handoff: { target_ref: "target.fixture", target: { revision: 1 } },
  };
  const handle = await f.runtime.forScope(scope()).prepare(input);
  assert.ok(handle.owner);
  await handle.submit(task());
  f.phase(handle.loanId, "released");
  await f.changed(handle.loanId);
  assert.equal((await handle.refresh()).native_phase, "released");
  assert.ok(ownerReads >= 1);
  assert.deepEqual(f.runtime.retainedLoanIds(), [handle.loanId]);
  await assert.rejects(f.runtime.dispose(), /active_loans/);
  ownerPhase = "fully_released";
  await f.changed(handle.loanId);
  assert.deepEqual(f.runtime.retainedLoanIds(), []);
  await f.runtime.dispose();
});

test("native binding mismatch releases only unused loan and never installs a handler", async () => {
  const f = await fixture();
  f.changeRegistration((value) => ({
    ...value,
    declaration: {
      ...value.declaration,
      bindings: value.declaration.bindings.map((binding) => ({
        ...binding,
        max_result_bytes: 1024,
      })),
    },
  }));
  await assert.rejects(
    f.runtime.forScope(scope()).prepare(f.request()),
    /scope_mismatch/,
  );
  assert.equal(f.released.length, 1);
  assert.deepEqual(f.runtime.retainedLoanIds(), []);
  assert.equal(f.submissions.length, 0);
  await f.runtime.dispose();
});

test("failed registration with unknown revocation retains the exact loan for cleanup", async () => {
  const f = await fixture();
  const tool = f.runtime.forScope(scope());
  f.changeRegistration((value) => ({
    ...value,
    declaration: { ...value.declaration, declaration_sha256: "invalid" },
  }));
  f.setReleaseFailure();
  await assert.rejects(tool.prepare(f.request()), /invalid_request/);
  assert.equal(f.runtime.retainedLoanIds().length, 1);
  await assert.rejects(f.runtime.dispose(), /active_loans/);
  f.setReleaseFailure(false);
  await tool.releaseUnused("task.fixture");
  assert.deepEqual(f.runtime.retainedLoanIds(), []);
  await f.runtime.dispose();
});

test("private submit preserves original request and is executed once for equal retries", async () => {
  const f = await fixture();
  const handle = await f.runtime.forScope(scope()).prepare(f.request());
  const input = task();
  const first = handle.submit(input),
    second = handle.submit(structuredClone(input));
  assert.equal(first, second);
  assert.equal((await first).admitted, true);
  assert.deepEqual(f.submissions, [
    { scope: scope(), loanId: handle.loanId, request: input },
  ]);
  await assert.rejects(
    handle.submit({ ...input, goal: "Different task" }),
    /submission_conflict/,
  );
  await assert.rejects(
    handle.submit({ ...input, caller_idempotency_key: "another" }),
    /scope_mismatch/,
  );
  await f.close();
});

test("a new caller scope cannot claim an old JS preparation merely by repeating its textual IDs", async () => {
  const f = await fixture();
  const originalScope = scope();
  const input = f.request();
  const first = await f.runtime.forScope(originalScope).prepare(input);
  assert.equal(await f.runtime.forScope(originalScope).prepare(input), first);
  const replacement = f.runtime.forScope(scope());
  await assert.rejects(
    replacement.recoverPrepare("task.fixture"),
    /scope_mismatch/,
  );
  await assert.rejects(
    replacement.releaseUnused("task.fixture"),
    /scope_mismatch/,
  );
  const second = await replacement.prepare(input);
  assert.notEqual(first.loanId, second.loanId);
  assert.equal(f.prepared.length, 2);
  await first.releaseUnused();
  assert.deepEqual(f.runtime.retainedLoanIds(), [second.loanId]);
  await second.releaseUnused();
  await f.runtime.dispose();
});

test("lost submit result is not replayed and view loss cannot revoke AdmissionPending", async () => {
  const f = await fixture();
  const handle = await f.runtime.forScope(scope()).prepare(f.request());
  f.setSubmitFailure();
  await assert.rejects(handle.submit(task()), /lost.submit/);
  await assert.rejects(handle.submit(task()), /lost.submit/);
  assert.equal(f.submissions.length, 1);
  await assert.rejects(handle.releaseUnused(), /release_not_permitted/);
  await f.changed(handle.loanId);
  assert.deepEqual(f.runtime.retainedLoanIds(), [handle.loanId]);
  assert.equal(handle.status().native_phase, "admission_pending");
  await f.close();
});

test("lost prepare ACK recovers original receipt only; absent stays unresolved without another prepare", async () => {
  const f = await fixture();
  const tool = f.runtime.forScope(scope());
  const input = f.request();
  f.setPrepareFailure();
  await assert.rejects(tool.prepare(input), /lost.prepare/);
  await assert.rejects(tool.prepare(input), /lost.prepare/);
  f.setRecoverAbsent();
  assert.equal(await tool.recoverPrepare("task.fixture"), null);
  assert.equal(f.prepared.length, 1);
  await assert.rejects(f.runtime.dispose(), /active_loans/);
  f.setRecoverAbsent(false);
  const handle = await tool.recoverPrepare("task.fixture");
  assert.ok(handle);
  assert.equal(f.prepared.length, 1);
  assert.equal(handle.loanId, [...f.registrations.keys()][0]);
  await handle.releaseUnused();
  await f.runtime.dispose();
});

test("explicit prepare receipt query rejects an adopted task instead of recovering another executable handle", async () => {
  const f = await fixture();
  const tool = f.runtime.forScope(scope());
  f.setPrepareFailure();
  await assert.rejects(tool.prepare(f.request()), /lost.prepare/);
  const id = must([...f.registrations.keys()][0]);
  f.makeCall(id);
  await assert.rejects(tool.recoverPrepare("task.fixture"), {
    code: "llm.workbench.private_tool.prepare_already_submitted",
  });
  assert.equal(f.submissions.length, 0);
  assert.deepEqual(f.runtime.retainedLoanIds(), []);
  await f.close();
});

test("native captured owner resources alone determine immutable owner port shape", async () => {
  let observed:
    | Parameters<NonNullable<PrivateToolCompositionPorts["owner"]>>[1]
    | undefined;
  const f = await fixture({
    owner: (loanId, resources) => {
      observed = resources;
      return createPrivateToolOwner(loanId, resources, {
        command: async <T>(): Promise<T> =>
          ({
            schema_version: "1.0",
            loan_id: loanId,
            phase: "fully_released",
            execution_ref: null,
            target: null,
            report: null,
            consumption_receipt: null,
            acknowledgement_request: null,
            acknowledgement_response: null,
            finished: null,
            execution_released: true,
          }) as T,
        listen: async () => () => {},
      });
    },
  });
  const captured = [
    {
      resource_ref: "native.owner",
      kind: "directory" as const,
      relative_path: "instances/native/confirmed",
      operations: ["read" as const],
    },
  ];
  f.changeRegistration((value) => ({
    ...value,
    captured_owner_resources: captured,
  }));
  const handle = await f.runtime.forScope(scope()).prepare({
    ...f.request(),
    owner_resources: [
      {
        resource_ref: "requested.owner",
        kind: "directory",
        relative_path: "instances/browser/requested",
        operations: ["read", "delete"],
      },
    ],
    owner_handoff: { target_ref: "target.fixture", target: {} },
  });
  assert.deepEqual(handle.capturedOwnerResources, captured);
  assert.equal(observed, handle.capturedOwnerResources);
  assert.ok(Object.isFrozen(handle.capturedOwnerResources));
  assert.ok(Object.isFrozen(handle.capturedOwnerResources?.[0]?.operations));
  must(captured[0]).relative_path = "instances/browser/changed";
  assert.equal(
    handle.capturedOwnerResources?.[0]?.relative_path,
    "instances/native/confirmed",
  );
  assert.throws(
    () => handle.owner?.resourcePort("requested.owner"),
    /owner_resource_unavailable/,
  );
  assert.equal(handle.owner?.resourcePort("native.owner").delete, undefined);
  await handle.releaseUnused();
  await f.runtime.dispose();
});

test("missing or invalid native owner projection never falls back to a requested grant", async () => {
  const valid = [
    {
      resource_ref: "owner",
      kind: "directory",
      relative_path: "instances/native/confirmed",
      operations: ["read", "delete"],
    },
  ];
  assert.equal(isPrivateToolCapturedOwnerResources(valid), true);
  for (const invalid of [
    [...valid, ...valid],
    [{ ...valid[0], relative_path: "" }],
    [{ ...valid[0], relative_path: "../foreign" }],
    [{ ...valid[0], authority_token: "forged" }],
    [{ ...valid[0], operations: ["read", "shell"] }],
    [{ ...valid[0], kind: "file" }],
    [{ ...valid[0], operations: ["delete"] }],
  ])
    assert.equal(isPrivateToolCapturedOwnerResources(invalid), false);
  let owners = 0;
  const f = await fixture({
    owner: () => {
      owners += 1;
      throw new Error("must not create owner");
    },
  });
  f.changeRegistration(
    ({ captured_owner_resources: _ignored, ...value }) => value,
  );
  await assert.rejects(
    f.runtime.forScope(scope()).prepare({
      ...f.request(),
      owner_resources: valid as NonNullable<
        ComponentWorkbenchPrivateToolsPrepareRequest["owner_resources"]
      >,
      owner_handoff: { target_ref: "target.fixture", target: {} },
    }),
    /owner_resources_unavailable/,
  );
  assert.equal(owners, 0);
  assert.equal(f.released.length, 1);
  await f.runtime.dispose();
});

test("per-loan native interruption proof is exact, event-driven and does not pin fresh loans to an old session", async () => {
  const f = await fixture();
  const tool = f.runtime.forScope(scope());
  const first = await tool.prepare(f.request("old.task"));
  const second = await tool.prepare(f.request("other.task"));
  const firstEvents: string[] = [],
    secondEvents: string[] = [];
  const stopFirst = first.subscribeInterruption((code) =>
    firstEvents.push(code),
  );
  const stopSecond = second.subscribeInterruption((code) =>
    secondEvents.push(code),
  );
  f.statusErrors.set(
    first.loanId,
    Object.assign(new Error("Temporary status failure"), {
      code: "native.timeout",
    }),
  );
  await f.changed(first.loanId);
  assert.deepEqual(firstEvents, []);
  f.statusErrors.set(
    first.loanId,
    new Error("llm.workbench.task_interrupted_by_restart"),
  );
  await f.changed(first.loanId);
  assert.deepEqual(
    firstEvents,
    [],
    "a message string is not the original native code",
  );
  const interrupted = Object.assign(
    new Error("Desktop runtime command failed"),
    { code: "llm.workbench.task_interrupted_by_restart" },
  );
  f.statusErrors.set(first.loanId, interrupted);
  await f.changed(second.loanId);
  assert.deepEqual(
    firstEvents,
    [],
    "another loan's wakeup does not prove this loan interrupted",
  );
  await f.changed(first.loanId);
  await f.changed(first.loanId);
  assert.deepEqual(firstEvents, [interrupted.code]);
  assert.deepEqual(secondEvents, []);
  const late: string[] = [];
  const stopLate = first.subscribeInterruption((code) => late.push(code));
  assert.deepEqual(
    late,
    [interrupted.code],
    "known original proof is reported synchronously",
  );
  await assert.rejects(first.verifySession(), (error) => error === interrupted);
  await second.verifySession();
  const fresh = await tool.prepare(f.request("fresh.task"));
  await fresh.verifySession();
  assert.equal(f.prepared.length, 3);
  assert.ok(
    f.runtime.retainedLoanIds().includes(first.loanId),
    "interruption is not a Released proof",
  );
  stopFirst();
  stopSecond();
  stopLate();
  f.statusErrors.clear();
  await f.close();
});

test("ordinary adopted handle refresh and idempotent prepare remain live while explicit recovery is refused", async () => {
  const f = await fixture();
  const tool = f.runtime.forScope(scope());
  const request = f.request();
  const handle = await tool.prepare(request);
  await handle.submit(task());
  assert.equal((await handle.refresh()).native_phase, "admission_pending");
  assert.equal(await tool.prepare(request), handle);
  assert.equal(f.recoveries.length, 0);
  await assert.rejects(tool.recoverPrepare(request.caller_idempotency_key), {
    code: "llm.workbench.private_tool.prepare_already_submitted",
  });
  assert.equal((await handle.refresh()).native_phase, "admission_pending");
  assert.equal(f.prepared.length, 1);
  assert.equal(f.submissions.length, 1);
  assert.equal(f.recoveries.length, 1);
  await f.close();
});

test("retired handle session verification never authenticates from a cached Released snapshot", async () => {
  const f = await fixture();
  const handle = await f.runtime.forScope(scope()).prepare(f.request());
  await handle.releaseUnused();
  assert.deepEqual(f.runtime.retainedLoanIds(), []);
  const before = f.statusReads.length;
  await handle.verifySession();
  assert.equal(f.statusReads.length, before + 1);
  const events: string[] = [];
  const stop = handle.subscribeInterruption((code) => events.push(code));
  const interrupted = Object.assign(
    new Error("Desktop runtime command failed"),
    { code: "llm.workbench.task_interrupted_by_restart" },
  );
  f.statusErrors.set(handle.loanId, interrupted);
  await f.changed(handle.loanId);
  assert.deepEqual(events, [interrupted.code]);
  await assert.rejects(
    handle.verifySession(),
    (error) => error === interrupted,
  );
  assert.equal(
    handle.status().native_phase,
    "released",
    "historical state is not a current session proof",
  );
  await assert.rejects(handle.submit(task()), /released/);
  assert.equal(f.submissions.length, 0);
  stop();
  f.statusErrors.clear();
  await f.runtime.dispose();
});

test("released pre-submit receipt query never attaches handlers or starts a Worker", async () => {
  let modules = 0,
    handlers = 0;
  const f = await fixture({
    worker: {
      module: async () => {
        modules += 1;
        return workerAsset;
      },
      createHandler: (binding) => {
        handlers += 1;
        return { binding, execute: ({ call }) => hostResult(call) };
      },
    },
  });
  const tool = f.runtime.forScope(scope());
  const request: ComponentWorkbenchPrivateToolsPrepareRequest = {
    caller_idempotency_key: "unused.task",
    module_ref: workerAsset.module_ref,
    declaration: draft(),
  };
  f.setPrepareFailure();
  await assert.rejects(tool.prepare(request), /lost.prepare/);
  const loanId = must([...f.registrations.keys()][0]);
  f.phase(loanId, "released");
  await assert.rejects(
    tool.recoverPrepare(request.caller_idempotency_key),
    /released/,
  );
  assert.equal(modules, 0);
  assert.equal(handlers, 0);
  assert.equal(f.prepared.length, 1);
  assert.equal(f.submissions.length, 0);
  assert.deepEqual(f.runtime.retainedLoanIds(), []);
  await f.runtime.dispose();
});

test("changed native session rejects only the original prepare query without reborrowing or blocking a fresh key", async () => {
  const f = await fixture();
  const tool = f.runtime.forScope(scope());
  f.setPrepareFailure();
  await assert.rejects(tool.prepare(f.request("old.task")), /lost.prepare/);
  const oldLoan = must([...f.registrations.keys()][0]);
  f.statusErrors.set(
    oldLoan,
    Object.assign(new Error("Desktop runtime command failed"), {
      code: "llm.workbench.task_interrupted_by_restart",
    }),
  );
  await assert.rejects(tool.recoverPrepare("old.task"), {
    code: "llm.workbench.task_interrupted_by_restart",
  });
  assert.equal(f.prepared.length, 1);
  f.setPrepareFailure(false);
  const fresh = await tool.prepare(f.request("fresh.task"));
  await fresh.verifySession();
  assert.equal(f.prepared.length, 2);
  assert.notEqual(fresh.loanId, oldLoan);
  await fresh.releaseUnused();
  f.statusErrors.clear();
  await f.close();
});

test("parallel parents retain independent handlers even with identical tool and attempt names", async () => {
  const f = await fixture();
  const seen: string[] = [];
  const execute = async ({ call }: { call: PrivateToolCall }) => {
    seen.push(call.loan_id);
    return hostResult(call);
  };
  const first = await f.runtime
    .forScope(scope("instance.first"))
    .prepare(f.request("task.one", execute));
  const second = await f.runtime
    .forScope(scope("instance.second"))
    .prepare(f.request("task.two", execute));
  await first.submit(task("task.one"));
  await second.submit(task("task.two"));
  const a = f.makeCall(first.loanId),
    b = f.makeCall(second.loanId);
  await Promise.all([f.emit(a), f.emit(b)]);
  assert.deepEqual(new Set(seen), new Set([first.loanId, second.loanId]));
  assert.equal(f.results.length, 2);
  assert.equal(must(f.results[0]).result.disposition, "applied");
  f.phase(first.loanId, "released");
  await f.changed(first.loanId);
  assert.deepEqual(f.runtime.retainedLoanIds(), [second.loanId]);
  await f.emit(a);
  assert.equal(seen.length, 2);
  assert.ok(f.diagnostics.some((code) => code.endsWith("unregistered_loan")));
  await f.close();
});

test("late forged identity and owner epoch changes never run a newly attached caller", async () => {
  const f = await fixture();
  let executions = 0;
  const handle = await f.runtime.forScope(scope()).prepare(
    f.request(undefined, async ({ call }) => {
      executions += 1;
      return hostResult(call);
    }),
  );
  await handle.submit(task());
  const call = f.makeCall(handle.loanId);
  f.setStaleSession();
  await f.emit(call);
  assert.equal(executions, 0);
  await assert.rejects(handle.refresh(), /owner_epoch/);
  await assert.doesNotReject(f.changed(handle.loanId));
  assert.deepEqual(f.runtime.retainedLoanIds(), [handle.loanId]);
  f.setStaleSession(false);
  await f.emit({
    ...call,
    caller: { ...call.caller, instance_id: "other.instance" },
  });
  assert.equal(executions, 0);
  await f.emit(call);
  assert.equal(executions, 1);
  await f.emit({
    ...call,
    root: { ...call.root, parent_request_id: "wrong.parent" },
  });
  assert.equal(executions, 1);
  await f.close();
});

test("business and measurement Unknown remain full results and reconcile without Execute replay", async () => {
  const f = await fixture();
  let executions = 0,
    reconciliations = 0;
  const handle = await f.runtime.forScope(scope()).prepare(
    f.request(
      undefined,
      async ({ call }) => {
        executions += 1;
        return hostResult(call, {
          status: "outcome_unknown",
          disposition: "unknown",
          outcome_known: false,
          executed: null,
          effect: null,
          responsibility_receipt_ref: "receipt.pending",
          cumulative_usage: {
            ...hostResult(call).cumulative_usage,
            database_write_bytes: { state: "unknown", value: null },
          },
        });
      },
      async ({ call, last_result }) => {
        reconciliations += 1;
        assert.equal(last_result?.disposition, "unknown");
        return hostResult(call, {
          disposition: "tool_budget_refund",
          executed: false,
          effect: false,
        });
      },
    ),
  );
  await handle.submit(task());
  const call = f.makeCall(handle.loanId);
  await f.emit(call);
  await f.emit(call);
  assert.equal(executions, 1);
  assert.equal(
    must(f.results[0]).result.responsibility_receipt_ref,
    "receipt.pending",
  );
  assert.deepEqual(f.runtime.retainedLoanIds(), [handle.loanId]);
  await handle.reconcile(call.request);
  assert.equal(executions, 1);
  assert.equal(reconciliations, 1);
  assert.equal(must(f.results[1]).result.disposition, "tool_budget_refund");
  assert.deepEqual(f.runtime.retainedLoanIds(), [handle.loanId]);
  f.phase(handle.loanId, "released");
  await f.changed(handle.loanId);
  assert.deepEqual(f.runtime.retainedLoanIds(), []);
  await f.runtime.dispose();
});

test("release wakeup before JS execution finally still detaches after the handler becomes idle", async () => {
  const f = await fixture();
  const handle = await f.runtime.forScope(scope()).prepare(f.request());
  await handle.submit(task());
  const call = f.makeCall(handle.loanId);
  let wakeup: Promise<void> | null = null;
  f.onResult(() => {
    f.phase(handle.loanId, "released");
    wakeup = f.changed(handle.loanId);
    void wakeup.catch(() => undefined);
  });
  await f.emit(call);
  if (wakeup !== null) await (wakeup as Promise<void>).catch(() => undefined);
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.deepEqual(f.runtime.retainedLoanIds(), []);
  assert.equal(handle.status().native_phase, "released");
  await f.runtime.dispose();
});

test("incomplete unused release ACK is not a release proof", async () => {
  const f = await fixture();
  const handle = await f.runtime.forScope(scope()).prepare(f.request());
  f.setReleaseReceipt({ released: true });
  await assert.rejects(handle.releaseUnused(), /release_unconfirmed/);
  assert.deepEqual(f.runtime.retainedLoanIds(), [handle.loanId]);
  await handle.refresh();
  assert.deepEqual(f.runtime.retainedLoanIds(), []);
  await f.runtime.dispose();
});

test("source-person projections cannot fall back to the local private tool host", async () => {
  const f = await fixture();
  await assert.rejects(
    f.runtime
      .forScope({ ...scope(), sourcePersonId: "remote.person" })
      .prepare(f.request()),
    /local_caller_required/,
  );
  assert.equal(f.prepared.length, 0);
  await f.runtime.dispose();
});

test("desktop ports preserve exact prepare command ID and never serialize native authority fields", async () => {
  const sent: { command: string; protocol?: string; payload: unknown }[] = [];
  const listeners = new Map<string, (payload: unknown) => Promise<void>>();
  let envelope: CommandEnvelope<unknown> | null = null;
  const bridge: PrivateToolDesktopBridge = {
    listen: async (name, listener) => {
      listeners.set(name, listener);
      return () => listeners.delete(name);
    },
    command: async <T>(command: string, protocol: string, payload: unknown) => {
      sent.push({ command, protocol, payload });
      return { state: "absent" } as T;
    },
    invokeEnvelope: async <T>(
      command: string,
      request: CommandEnvelope<unknown>,
    ): Promise<CommandResponseEnvelope<T>> => {
      envelope = request;
      sent.push({ command, payload: request });
      throw new Error("transport.lost");
    },
  };
  const ports = createPrivateToolDesktopPorts(bridge);
  const input = {
    caller_idempotency_key: "task.fixture",
    declaration: draft(),
  };
  const attempt = ports.createPreparation(scope(), input);
  await assert.rejects(attempt.run(), /transport.lost/);
  await assert.rejects(attempt.run(), /transport.lost/);
  assert.equal(await attempt.recover(), null);
  assert.equal(sent.length, 2);
  assert.ok(envelope);
  assert.deepEqual(sent[1], {
    command: "private_tool_host_prepare_recover",
    protocol: "llm.workbench.private_tools.prepare_recover",
    payload: {
      contract_version: 1,
      component_id: "component.fixture",
      instance_id: "instance.fixture",
      prepare_command_id: (envelope as CommandEnvelope<unknown>).command_id,
    },
  });
  assert.deepEqual((envelope as CommandEnvelope<unknown>).payload, {
    contract_version: 1,
    component_id: "component.fixture",
    instance_id: "instance.fixture",
    ...input,
  });
  await ports.host.readLoanStatus(caller(scope()), "loan.fixture");
  assert.deepEqual(sent.at(-1)?.payload, {
    contract_version: 1,
    loan_id: "loan.fixture",
  });
  await ports.releaseUnused(scope(), "loan.fixture");
  assert.deepEqual(sent.at(-1)?.payload, {
    contract_version: 1,
    loan_id: "loan.fixture",
  });
  let wakeups = 0;
  await must(ports.host.listenLoanChanges)(async () => {
    wakeups += 1;
  });
  await must(listeners.get(PRIVATE_TOOL_LOAN_CHANGED_EVENT))({
    loan_id: "loan.fixture",
    released: true,
  });
  assert.equal(wakeups, 0);
  await must(listeners.get(PRIVATE_TOOL_LOAN_CHANGED_EVENT))({
    loan_id: "loan.fixture",
  });
  assert.equal(wakeups, 1);
});

test("desktop prepare unwraps and correlates the original native response", async () => {
  const response: ComponentWorkbenchPrivateToolsRegistration = {
    loan_id: "loan.response",
    caller: caller(scope()),
    captured_owner_resources: [
      {
        resource_ref: "native.owner",
        kind: "directory",
        relative_path: "instances/native/namespace",
        operations: ["read", "list"],
      },
    ],
    declaration: {
      task_port_ref: "port.fixture",
      caller_idempotency_key: "task.fixture",
      declaration_sha256: "a".repeat(64),
      bindings: [],
    },
  };
  const ports = createPrivateToolDesktopPorts({
    listen: async () => () => {},
    command: async <T>() =>
      ({ state: "prepared", registration: response }) as T,
    invokeEnvelope: async <T>(
      _command: string,
      request: CommandEnvelope<unknown>,
    ) =>
      ({
        protocol_version: PROTOCOL_VERSION,
        command_id: request.command_id,
        trace: request.trace,
        outcome: { status: "succeeded", data: response },
      }) as CommandResponseEnvelope<T>,
  });
  const attempt = ports.createPreparation(scope(), {
    caller_idempotency_key: "task.fixture",
    declaration: draft(),
  });
  assert.deepEqual(await attempt.run(), response);
  assert.deepEqual(await attempt.recover(), response);
});

test("component private tools remain under the original submit grant and absent on source projections", () => {
  const local = bindComponentStandardToolRequirements(
    {
      componentId: "component.fixture",
      instanceId: "instance.fixture",
    } as ComponentAuthorRuntimePort,
    "component.fixture",
    [{ packageId: "yichen.workbench", featureSlices: ["llm.task.get"] }],
  );
  const tool = requireComponentWorkbench(local);
  assert.ok(tool.privateTools);
  const input = {
    caller_idempotency_key: "task.fixture",
    declaration: draft(),
    handlers: [],
  };
  assert.throws(
    () => tool.privateTools?.prepare(input),
    /component.standard_tool_feature_not_authorized/,
  );
  assert.throws(
    () => tool.privateTools?.recoverPrepare("task.fixture"),
    /component.standard_tool_feature_not_authorized/,
  );
  assert.throws(
    () => tool.privateTools?.releaseUnused("task.fixture"),
    /component.standard_tool_feature_not_authorized/,
  );
  const remote = bindComponentStandardToolRequirements(
    {
      componentId: "component.fixture",
      instanceId: "instance.remote",
      sourcePersonId: "remote.person",
    } as ComponentAuthorRuntimePort,
    "component.fixture",
    [{ packageId: "yichen.workbench", featureSlices: ["llm.task.submit"] }],
  );
  assert.equal(requireComponentWorkbench(remote).privateTools, undefined);
  assert.equal(standardLlmWorkbenchTool.packageId, "yichen.workbench");
  assert.equal(standardLlmWorkbenchTool.version, "0.2.0");
  assert.deepEqual(standardLlmWorkbenchTool.featureSlices, [
    "llm.task.cancel",
    "llm.task.get",
    "llm.task.list",
    "llm.task.submit",
    "llm.task.terminal_report.ack",
    "llm.task.terminal_report.pull",
  ]);
});
