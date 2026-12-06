import assert from "node:assert/strict";
import test from "node:test";
import {
  createPrivateToolHostRuntime,
  type PrivateToolCall,
  type PrivateToolCallerScope,
  type PrivateToolDeclaration,
  type PrivateToolHandler,
  type PrivateToolHostPorts,
  type PrivateToolHostResult,
  type PrivateToolLoanPhase,
  type PrivateToolNativeLoanStatus,
  type PrivateToolResultReceipt,
  type PrivateToolResultSubmission,
  type PrivateToolRootBinding,
} from "../src/platform/private-tool-host-runtime.js";

const frameworkDimensions = [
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
];
function must<T>(value: T | undefined): T {
  assert.ok(value !== undefined, "fixture value must exist");
  return value;
}
function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}
function caller(name: string): PrivateToolCallerScope {
  return {
    owner_person_id: `owner-${name}`,
    workspace_id: `workspace-${name}`,
    caller_kind: "component",
    caller_id: "component.fixture",
    instance_id: `instance-${name}`,
  };
}
function declaration(): PrivateToolDeclaration {
  return {
    task_port_ref: "port.fixture",
    caller_idempotency_key: "submit.fixture",
    declaration_sha256: "a".repeat(64),
    bindings: [
      {
        package_id: "caller.tools",
        package_version: 1,
        package_digest: "b".repeat(64),
        handler_ref: "caller.write",
        host_operation: "llm.workbench.tool_packages.call",
        max_result_bytes: 65536,
      },
    ],
  };
}
function root(name: string): PrivateToolRootBinding {
  return {
    parent_request_id: `private-tool:${name}`,
    root_execution_id: `root-${name}`,
    public_execution_ref: `task:${name}`,
    external_task_ref: null,
  };
}
let issuedLoans = 0;
function call(
  name: string,
  overrides: Partial<PrivateToolCall> = {},
): PrivateToolCall {
  const serial = ++issuedLoans;
  return {
    loan_id: `loan-${name}-${serial}`,
    request_id: `request-${name}-${serial}`,
    authority_token: `token-${name}-${serial}`,
    caller: caller(name),
    declaration: declaration(),
    root: root(name),
    request: {
      schema_version: "1.0",
      operation: "execute",
      package_id: "caller.tools",
      package_version: 1,
      package_digest: "b".repeat(64),
      handler_ref: "caller.write",
      host_operation: "llm.workbench.tool_packages.call",
      attempt_ref: "attempt-same",
      idempotency_key: "attempt-same",
      effect_receipt_ref: null,
      current_owner_epoch: "epoch-7",
      arguments: { target: `owned-target-${name}`, text: `content-${name}` },
      execution_id: `child-${name}`,
      generation: 7,
      step_id: "step-same",
      controller_request_sha256: "c".repeat(64),
      timeout_ms: 1000,
      request_sha256: "d".repeat(64),
    },
    ...overrides,
  };
}
function status(
  call: PrivateToolCall,
  phase: PrivateToolLoanPhase = "active",
): PrivateToolNativeLoanStatus {
  const request = call.request;
  return {
    loan_id: call.loan_id,
    declaration_sha256: call.declaration.declaration_sha256,
    phase,
    root: call.root,
    attempts: [
      {
        identity: {
          package_id: request.package_id,
          package_version: request.package_version,
          package_digest: request.package_digest,
          handler_ref: request.handler_ref,
          host_operation: request.host_operation,
          attempt_ref: request.attempt_ref,
          idempotency_key: request.idempotency_key,
          execution_id: request.execution_id,
          generation: request.generation,
          step_id: request.step_id,
          current_owner_epoch: request.current_owner_epoch ?? null,
          controller_request_sha256: request.controller_request_sha256,
        },
        request_id: call.request_id,
        request_sha256: request.request_sha256,
        phase: "pending",
      },
    ],
  };
}
function result(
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
    effect_ref: "effect.fixture",
    outcome_known: true,
    receipt_ref: "receipt.fixture",
    responsibility_receipt_ref: null,
    measurement_responsibility_receipt_ref: null,
    retryable: false,
    retry_after_unix_ms: null,
    result: {
      target: call.request.arguments.target ?? null,
      content: call.request.arguments.text ?? null,
      receipt: { durable: true, version: 3 },
    },
    cumulative_usage: Object.fromEntries(
      frameworkDimensions.map((key) => [
        key,
        { state: "known", value: key === "database_write_bytes" ? 19 : 0 },
      ]),
    ),
    measurement_provenance: [
      {
        schema_version: "1.0",
        authority_ref: "caller.authority",
        source_kind: "package_host_receipt",
        source_receipt_ref: "receipt.fixture",
        source_receipt_sha256: "e".repeat(64),
        attempt_ref: call.request.attempt_ref,
        generation: call.request.generation,
        method_ref: "caller.readback",
        measured_at_unix_ms: 100,
        cumulative: true,
        provenance_sha256: "f".repeat(64),
      },
    ],
    error: null,
    completed_at_unix_ms: 100,
    canonical_artifact_commits: [],
    ...overrides,
  };
}

async function fixture() {
  let listener: ((payload: unknown) => Promise<void>) | null = null;
  let changeListener: ((loanId: string) => Promise<void>) | null = null;
  let receiptFailure: "throw" | "queue_ack" | null = null;
  let claimFailure = false;
  let statusFailure: unknown | null = null;
  const calls = new Map<string, PrivateToolCall>(),
    statuses = new Map<string, PrivateToolNativeLoanStatus>();
  const submitted: {
    caller: PrivateToolCallerScope;
    submission: PrivateToolResultSubmission;
  }[] = [];
  const claims: PrivateToolCall[] = [],
    diagnostics: string[] = [];
  const closed: string[] = [];
  const ports: PrivateToolHostPorts = {
    async listenCalls(callback) {
      listener = callback;
      return () => {
        listener = null;
        closed.push("calls");
      };
    },
    async listenLoanChanges(callback) {
      changeListener = callback;
      return () => {
        changeListener = null;
        closed.push("changes");
      };
    },
    async claimCall(value) {
      claims.push(structuredClone(value));
      if (claimFailure) return { authorized: false };
      const original = calls.get(value.request_id);
      assert.ok(original, "claim must be an existing native dispatch");
      assert.deepEqual(
        value,
        original,
        "claim compares the entire original native event",
      );
      return { authorized: true };
    },
    async readLoanStatus(scope, loanId) {
      if (statusFailure !== null) throw statusFailure;
      const original = [...calls.values()].find(
        (value) => value.loan_id === loanId,
      );
      assert.ok(original);
      assert.deepEqual(scope, original.caller);
      return structuredClone(statuses.get(loanId));
    },
    async submitResult(scope, submission) {
      const original = calls.get(submission.request_id);
      assert.ok(original);
      assert.deepEqual(scope, original.caller);
      assert.deepEqual(
        { ...submission, result: null },
        {
          loan_id: original.loan_id,
          request_id: original.request_id,
          authority_token: original.authority_token,
          execution_id: original.request.execution_id,
          generation: original.request.generation,
          attempt_ref: original.request.attempt_ref,
          controller_request_sha256: original.request.controller_request_sha256,
          request_sha256: original.request.request_sha256,
          result: null,
        },
      );
      assert.ok(
        ["active", "cancelled"].includes(
          statuses.get(submission.loan_id)?.phase ?? "",
        ),
        "retired roots reject results",
      );
      submitted.push({
        caller: structuredClone(scope),
        submission: structuredClone(submission),
      });
      const fail = receiptFailure;
      receiptFailure = null;
      if (fail === "throw") throw new Error("fixture.transport_unknown");
      if (fail === "queue_ack")
        return { acknowledged: true } as unknown as PrivateToolResultReceipt;
      return {
        recorded: true,
        duplicate:
          submitted.filter(
            (value) => value.submission.request_id === submission.request_id,
          ).length > 1,
      };
    },
    onDiagnostic(value) {
      diagnostics.push(value.code);
      assert.ok(!("authority_token" in value));
    },
  };
  const runtime = createPrivateToolHostRuntime(ports);
  await runtime.ready;
  const add = (
    value: PrivateToolCall,
    handler: Omit<PrivateToolHandler, "binding">,
  ) => {
    calls.set(value.request_id, structuredClone(value));
    statuses.set(value.loan_id, status(value));
    return runtime.registerLoan({
      loan_id: value.loan_id,
      caller: value.caller,
      declaration: value.declaration,
      handlers: [{ binding: must(value.declaration.bindings[0]), ...handler }],
    });
  };
  const phase = (loanId: string, phase: PrivateToolLoanPhase) => {
    const current = must(statuses.get(loanId));
    statuses.set(loanId, {
      ...current,
      phase,
      ...(phase === "released" ? { attempts: [] } : {}),
    });
  };
  return {
    runtime,
    ports,
    add,
    statuses,
    calls,
    submitted,
    diagnostics,
    claims,
    closed,
    phase,
    failReceipt(value: typeof receiptFailure) {
      receiptFailure = value;
    },
    failClaim(value = true) {
      claimFailure = value;
    },
    failStatus(value: unknown | null) {
      statusFailure = value;
    },
    async emit(value: unknown) {
      assert.ok(listener);
      await listener(value);
    },
    async change(loanId: string) {
      assert.ok(changeListener);
      await changeListener(loanId);
    },
  };
}

test("same-named tools in different owner/root/child loans settle out of order without changing HostResult", async () => {
  const f = await fixture(),
    a = call("a"),
    b = call("b");
  const gateA = deferred<PrivateToolHostResult>(),
    gateB = deferred<PrivateToolHostResult>();
  const startedA = deferred<void>(),
    startedB = deferred<void>();
  const handleA = f.add(a, {
    execute(context) {
      assert.deepEqual(context.call, a);
      assert.ok(Object.isFrozen(context.call.request.arguments));
      startedA.resolve();
      return gateA.promise;
    },
  });
  const handleB = f.add(b, {
    execute(context) {
      assert.deepEqual(context.call, b);
      startedB.resolve();
      return gateB.promise;
    },
  });
  const pendingA = f.emit(a),
    pendingB = f.emit(b);
  await Promise.all([startedA.promise, startedB.promise]);
  const receiptB = result(b, {
    disposition: "validation_failed",
    executed: false,
    effect: false,
    result: { target: "owned-target-b", issues: ["kept verbatim"] },
  });
  gateB.resolve(receiptB);
  await pendingB;
  assert.equal(f.submitted.length, 1);
  assert.equal(must(f.submitted[0]).submission.loan_id, b.loan_id);
  assert.deepEqual(must(f.submitted[0]).submission.result, receiptB);
  gateA.resolve(result(a));
  await pendingA;
  assert.deepEqual(
    f.submitted.map((value) => value.submission.loan_id),
    [b.loan_id, a.loan_id],
  );
  assert.deepEqual(handleA.status().root, a.root);
  assert.deepEqual(handleB.status().root, b.root);
  for (const handle of [handleA, handleB]) {
    f.phase(handle.loan_id, "released");
    await handle.detach();
  }
  await f.runtime.dispose();
});

test("native claim rejects a forged first token and every owner/instance/root/request mismatch before execution", async () => {
  const f = await fixture(),
    original = call("a");
  let executions = 0;
  f.add(original, {
    execute() {
      executions += 1;
      return result(original);
    },
  });
  const wrong: PrivateToolCall[] = [
    ...["owner_person_id", "workspace_id", "caller_id", "instance_id"].map(
      (key) => ({
        ...original,
        caller: { ...original.caller, [key]: "wrong" },
      }),
    ),
    { ...original, caller: { ...original.caller, caller_kind: "module" } },
    { ...original, authority_token: "wrong-token" },
    { ...original, loan_id: "wrong-loan" },
    { ...original, request_id: "wrong-request" },
    {
      ...original,
      root: { ...original.root, root_execution_id: "wrong-root" },
    },
    {
      ...original,
      declaration: {
        ...original.declaration,
        declaration_sha256: "9".repeat(64),
      },
    },
    ...[
      "execution_id",
      "step_id",
      "attempt_ref",
      "idempotency_key",
      "current_owner_epoch",
    ].map((key) => ({
      ...original,
      request: { ...original.request, [key]: "wrong-value" },
    })),
    ...["package_digest", "controller_request_sha256", "request_sha256"].map(
      (key) => ({
        ...original,
        request: { ...original.request, [key]: "9".repeat(64) },
      }),
    ),
    { ...original, request: { ...original.request, generation: 8 } },
    {
      ...original,
      request: { ...original.request, arguments: { target: "wrong-target" } },
    },
  ];
  for (const value of wrong) await f.emit(value);
  assert.equal(executions, 0);
  assert.equal(f.submitted.length, 0);
  await f.emit(original);
  assert.equal(
    executions,
    1,
    "a rejected first event must not pin a forged token",
  );
  assert.equal(f.submitted.length, 1);
});

test("status independently proves declaration/root/generation/attempt/request binding after claim", async () => {
  for (const mutate of [
    (value: PrivateToolNativeLoanStatus) => ({
      ...value,
      declaration_sha256: "8".repeat(64),
    }),
    (value: PrivateToolNativeLoanStatus) => ({ ...value, root: root("other") }),
    (value: PrivateToolNativeLoanStatus) => ({
      ...value,
      attempts: [
        {
          ...must(value.attempts[0]),
          identity: { ...must(value.attempts[0]).identity, generation: 8 },
        },
      ],
    }),
    (value: PrivateToolNativeLoanStatus) => ({
      ...value,
      attempts: [{ ...must(value.attempts[0]), request_id: "other-request" }],
    }),
    (value: PrivateToolNativeLoanStatus) => ({
      ...value,
      attempts: [
        { ...must(value.attempts[0]), request_sha256: "8".repeat(64) },
      ],
    }),
  ]) {
    const f = await fixture(),
      original = call("a");
    let executions = 0;
    f.add(original, {
      execute() {
        executions += 1;
        return result(original);
      },
    });
    f.statuses.set(original.loan_id, mutate(status(original)));
    await f.emit(original);
    assert.equal(executions, 0);
    assert.equal(f.submitted.length, 0);
  }
});

test("duplicate running/recorded Execute events never re-run the handler or replace a pinned token", async () => {
  const f = await fixture(),
    original = call("a"),
    gate = deferred<PrivateToolHostResult>(),
    started = deferred<void>();
  let executions = 0;
  f.add(original, {
    execute() {
      executions += 1;
      started.resolve();
      return gate.promise;
    },
  });
  const first = f.emit(original);
  await started.promise;
  await f.emit(original);
  await f.emit({ ...original, authority_token: "wrong-token" });
  assert.equal(executions, 1);
  gate.resolve(result(original));
  await first;
  await f.emit(original);
  assert.equal(executions, 1);
  assert.equal(f.submitted.length, 1);
  for (const operation of ["query", "reconcile"] as const)
    await f.emit({
      ...original,
      request: {
        ...original.request,
        operation,
        arguments: {},
        request_sha256: "f".repeat(64),
      },
    });
  assert.equal(executions, 1, "query/reconcile never become Execute");
});

test("missing or denied claim is fail-closed; a Tauri-like event alone cannot call a handler", async () => {
  for (const missing of [false, true]) {
    const f = await fixture(),
      original = call("a");
    let executions = 0;
    f.add(original, {
      execute() {
        executions += 1;
        return result(original);
      },
    });
    if (missing) (f.ports as { claimCall?: unknown }).claimCall = undefined;
    else f.failClaim();
    await f.emit(original);
    assert.equal(executions, 0);
    assert.equal(f.submitted.length, 0);
  }
});

test("unknown result delivery retries the exact business receipt, never Execute or a queue ACK", async () => {
  for (const failure of ["throw", "queue_ack"] as const) {
    const f = await fixture(),
      original = call("a"),
      full = result(original);
    let executions = 0;
    const handle = f.add(original, {
      execute() {
        executions += 1;
        return full;
      },
    });
    f.failReceipt(failure);
    await f.emit(original);
    assert.equal(must(handle.status().attempts[0]).delivery, "unknown");
    assert.deepEqual(must(handle.status().attempts[0]).result, full);
    await f.emit(original);
    assert.equal(executions, 1);
    assert.equal(f.submitted.length, 2);
    assert.deepEqual(f.submitted[0], f.submitted[1]);
    assert.equal(must(handle.status().attempts[0]).delivery, "recorded");
  }
});

test("business Unknown retains its handler and original authority for a later deterministic receipt", async () => {
  const f = await fixture(),
    original = call("a");
  const unknown = result(original, {
    status: "outcome_unknown",
    disposition: "outcome_unknown",
    outcome_known: false,
    executed: null,
    effect: null,
    effect_ref: null,
    receipt_ref: null,
    responsibility_receipt_ref: "caller.responsibility",
    measurement_responsibility_receipt_ref: "caller.measurement",
    cumulative_usage: Object.fromEntries(
      frameworkDimensions.map((key) => [
        key,
        { state: "unknown", value: null },
      ]),
    ),
  });
  let executions = 0,
    reconciliations = 0;
  const handle = f.add(original, {
    execute() {
      executions += 1;
      return unknown;
    },
    reconcile(context) {
      reconciliations += 1;
      assert.deepEqual(context.call, original);
      assert.equal(
        context.call.request.operation,
        "execute",
        "late submission preserves the original request digest",
      );
      assert.deepEqual(context.last_result, unknown);
      return result(original);
    },
  });
  await f.emit(original);
  assert.equal(must(handle.status().attempts[0]).phase, "outcome_unknown");
  await assert.rejects(handle.detach(), /release_unconfirmed/u);
  assert.deepEqual(await handle.reconcile(original.request), result(original));
  await handle.reconcile(original.request);
  assert.equal(reconciliations, 1);
  assert.equal(executions, 1);
  assert.equal(f.submitted.length, 2);
  assert.deepEqual(must(f.submitted[1]).submission.result, result(original));
});

test("measurement-only Unknown can converge; provider unknown/unreported alone does not reopen an outcome", async () => {
  const f = await fixture(),
    original = call("a");
  const measurementUnknown = result(original, {
    cumulative_usage: {
      ...result(original).cumulative_usage,
      database_write_bytes: { state: "unknown", value: null },
    },
    measurement_responsibility_receipt_ref: "caller.measurement",
  });
  const final = result(original, {
    cumulative_usage: {
      ...result(original).cumulative_usage,
      input_tokens: { state: "unknown", value: null },
      model_cost_microunits: { state: "unreported", value: null },
    },
  });
  let executions = 0,
    reconciliations = 0;
  const handle = f.add(original, {
    execute() {
      executions += 1;
      return measurementUnknown;
    },
    reconcile(context) {
      reconciliations += 1;
      assert.deepEqual(context.last_result, measurementUnknown);
      return final;
    },
  });
  await f.emit(original);
  assert.equal(must(handle.status().attempts[0]).phase, "outcome_unknown");
  await handle.reconcile(original.request);
  assert.equal(must(handle.status().attempts[0]).phase, "completed");
  await handle.reconcile(original.request);
  assert.equal(reconciliations, 1);
  assert.equal(executions, 1);
  await assert.rejects(
    handle.settle(original, result(original, { disposition: "different" })),
    /attempt_conflict/u,
  );
});

test("handler throws leave Unknown without fabricated costs or result; explicit same-call settlement remains possible", async () => {
  const f = await fixture(),
    original = call("a");
  let executions = 0;
  const handle = f.add(original, {
    execute() {
      executions += 1;
      throw new Error("fixture.write_may_have_happened");
    },
    reconcile() {
      return null;
    },
  });
  await f.emit(original);
  await f.emit(original);
  assert.equal(executions, 1);
  assert.equal(f.submitted.length, 0);
  assert.equal(must(handle.status().attempts[0]).phase, "outcome_unknown");
  assert.equal(must(handle.status().attempts[0]).result, null);
  assert.equal(await handle.reconcile(original.request), null);
  await assert.rejects(
    handle.settle(
      { ...original, authority_token: "wrong-token" },
      result(original),
    ),
  );
  await handle.settle(original, result(original));
  assert.equal(executions, 1);
  assert.equal(f.submitted.length, 1);
});

test("a rejected late settlement does not lock an Unknown handler behind an unconfirmed final candidate", async () => {
  const f = await fixture(),
    original = call("a");
  const unknown = result(original, {
    cumulative_usage: {
      ...result(original).cumulative_usage,
      database_write_bytes: { state: "unknown", value: null },
    },
    measurement_responsibility_receipt_ref: "caller.measurement",
  });
  let executions = 0;
  const handle = f.add(original, {
    execute() {
      executions += 1;
      return unknown;
    },
  });
  await f.emit(original);
  f.failReceipt("throw");
  await assert.rejects(
    handle.settle(
      original,
      result(original, { disposition: "conflicting-candidate" }),
    ),
    /transport_unknown/u,
  );
  assert.equal(must(handle.status().attempts[0]).delivery, "unknown");
  await handle.settle(original, result(original));
  assert.equal(must(handle.status().attempts[0]).delivery, "recorded");
  assert.equal(executions, 1);
  assert.deepEqual(
    must(f.submitted.at(-1)).submission.result,
    result(original),
  );
});

test("cancelling one loan neither cancels another nor permits a stale active status to reopen the first", async () => {
  const f = await fixture(),
    a = call("a"),
    b = call("b");
  let executionsA = 0,
    executionsB = 0;
  const handleA = f.add(a, {
    execute() {
      executionsA += 1;
      return result(a);
    },
  });
  f.add(b, {
    execute() {
      executionsB += 1;
      return result(b);
    },
  });
  f.phase(a.loan_id, "cancelled");
  await f.change(a.loan_id);
  f.statuses.set(a.loan_id, status(a));
  await f.emit(a);
  await f.emit(b);
  assert.equal(executionsA, 0);
  assert.equal(executionsB, 1);
  assert.equal(must(handleA.status().attempts[0]).phase, "outcome_unknown");
  assert.deepEqual(
    f.submitted.map((value) => value.submission.loan_id),
    [b.loan_id],
  );
});

test("a first event whose native attempt is already Unknown/completed/cancelled can reconcile but never Execute", async () => {
  for (const nativePhase of [
    "outcome_unknown",
    "completed",
    "cancelled",
  ] as const) {
    const f = await fixture(),
      original = call("a");
    let executions = 0,
      reconciliations = 0;
    const handle = f.add(original, {
      execute() {
        executions += 1;
        return result(original);
      },
      reconcile() {
        reconciliations += 1;
        return result(original);
      },
    });
    const previous = must(f.statuses.get(original.loan_id));
    f.statuses.set(
      original.loan_id,
      nativePhase === "cancelled"
        ? { ...previous, phase: "cancelled" }
        : {
            ...previous,
            attempts: [{ ...must(previous.attempts[0]), phase: nativePhase }],
          },
    );
    await f.emit(original);
    await f.emit(original);
    assert.equal(executions, 0);
    assert.equal(must(handle.status().attempts[0]).phase, "outcome_unknown");
    await handle.reconcile(original.request);
    assert.equal(reconciliations, 1);
    assert.equal(f.submitted.length, 1);
  }
});

test("cancellation and view teardown retain active work; only confirmed native Released permits detach", async () => {
  const f = await fixture(),
    original = call("a"),
    started = deferred<void>(),
    gate = deferred<PrivateToolHostResult>();
  let executions = 0;
  const handle = f.add(original, {
    execute() {
      executions += 1;
      started.resolve();
      return gate.promise;
    },
  });
  const pending = f.emit(original);
  await started.promise;
  await assert.rejects(f.runtime.dispose(), /active_loans/u);
  await assert.rejects(handle.detach(), /release_unconfirmed/u);
  f.phase(original.loan_id, "cancelled");
  await f.change(original.loan_id);
  await assert.rejects(handle.detach(), /release_unconfirmed/u);
  assert.deepEqual(f.closed, []);
  gate.resolve(result(original));
  await pending;
  assert.equal(executions, 1);
  assert.equal(
    f.submitted.length,
    1,
    "the original writer may deliver its result after cancellation",
  );
  f.phase(original.loan_id, "release_failed");
  await assert.rejects(handle.detach(), /release_unconfirmed/u);
  assert.equal(handle.status().attempts.length, 1);
  f.phase(original.loan_id, "released");
  await handle.detach();
  await handle.detach();
  assert.equal(handle.status().attempts.length, 0);
  await f.runtime.dispose();
  assert.deepEqual(f.closed.sort(), ["calls", "changes"]);
});

test("unadmitted, pending, releasing and failed native phases are not release proofs", async () => {
  const f = await fixture(),
    original = call("a");
  const handle = f.add(original, { execute: () => result(original) });
  for (const phase of [
    "borrowed",
    "admission_pending",
    "active",
    "cancelled",
    "releasing",
    "release_failed",
  ] as const) {
    f.phase(original.loan_id, phase);
    await assert.rejects(handle.detach(), /release_unconfirmed/u);
    await assert.rejects(f.runtime.dispose(), /active_loans/u);
  }
  f.phase(original.loan_id, "released");
  await handle.detach();
  await f.runtime.dispose();
});

test("a retirement proof cannot discard an in-flight renderer handler", async () => {
  const f = await fixture(),
    original = call("a"),
    gate = deferred<PrivateToolHostResult>(),
    started = deferred<void>();
  const handle = f.add(original, {
    execute() {
      started.resolve();
      return gate.promise;
    },
  });
  const pending = f.emit(original);
  await started.promise;
  f.phase(original.loan_id, "released");
  await assert.rejects(handle.detach(), /release_unconfirmed/u);
  assert.equal(handle.status().attempts.length, 1);
  gate.resolve(result(original));
  await pending;
  await handle.detach();
  await f.runtime.dispose();
});

test("caller handler bindings must exactly cover the native declaration and cannot be replaced while borrowed", async () => {
  const f = await fixture(),
    original = call("a"),
    binding = must(original.declaration.bindings[0]);
  assert.throws(
    () =>
      f.runtime.registerLoan({
        loan_id: original.loan_id,
        caller: original.caller,
        declaration: original.declaration,
        handlers: [
          {
            binding: {
              ...binding,
              max_result_bytes: binding.max_result_bytes + 1,
            },
            execute: () => result(original),
          },
        ],
      }),
    /scope_mismatch/u,
  );
  assert.throws(
    () =>
      f.runtime.registerLoan({
        loan_id: original.loan_id,
        caller: original.caller,
        declaration: original.declaration,
        handlers: [],
      }),
    /invalid_request/u,
  );
  f.add(original, { execute: () => result(original) });
  assert.throws(
    () =>
      f.runtime.registerLoan({
        loan_id: original.loan_id,
        caller: original.caller,
        declaration: original.declaration,
        handlers: [{ binding, execute: () => result(original) }],
      }),
    /loan_conflict/u,
  );
});

test("a second mounted runtime cannot attach or Execute an already borrowed loan", async () => {
  const f = await fixture(),
    original = call("a");
  let executions = 0,
    duplicateListener: ((payload: unknown) => Promise<void>) | null = null;
  const handle = f.add(original, {
    execute() {
      executions += 1;
      return result(original);
    },
  });
  const { listenLoanChanges: _changes, ...ports } = f.ports;
  const second = createPrivateToolHostRuntime({
    ...ports,
    async listenCalls(listener) {
      duplicateListener = listener;
      return () => {
        duplicateListener = null;
      };
    },
  });
  await second.ready;
  assert.throws(
    () =>
      second.registerLoan({
        loan_id: original.loan_id,
        caller: original.caller,
        declaration: original.declaration,
        handlers: [
          {
            binding: must(original.declaration.bindings[0]),
            execute() {
              executions += 1;
              return result(original);
            },
          },
        ],
      }),
    /loan_conflict/u,
  );
  const dispatchDuplicate = duplicateListener as unknown as (
    payload: unknown,
  ) => Promise<void>;
  await Promise.all([f.emit(original), dispatchDuplicate(original)]);
  assert.equal(executions, 1);
  assert.equal(f.submitted.length, 1);
  await second.dispose();
  f.phase(original.loan_id, "released");
  await handle.detach();
  await f.runtime.dispose();
});

test("invalid/oversized handler results cannot be submitted as successful receipts", async () => {
  for (const invalid of [
    (_original: PrivateToolCall) => ({ acknowledged: true }),
    (original: PrivateToolCall) => ({
      ...result(original),
      attempt_ref: "other-attempt",
    }),
    (original: PrivateToolCall) => ({
      ...result(original),
      result: { content: "x".repeat(70000) },
    }),
  ]) {
    const f = await fixture(),
      original = call("a");
    const handle = f.add(original, {
      execute: () => invalid(original) as PrivateToolHostResult,
    });
    await f.emit(original);
    assert.equal(f.submitted.length, 0);
    assert.equal(must(handle.status().attempts[0]).phase, "outcome_unknown");
    await handle.settle(original, result(original));
    assert.equal(f.submitted.length, 1);
  }
});

test("legacy omitted current_owner_epoch is retained exactly through native claim and late result submission", async () => {
  const f = await fixture(),
    current = call("legacy");
  const { current_owner_epoch: _epoch, ...request } = current.request;
  const original: PrivateToolCall = {
    ...current,
    request: { ...request, effect_receipt_ref: "legacy.effect" },
  };
  f.add(original, { execute: () => result(original) });
  await f.emit(original);
  assert.equal(f.submitted.length, 1);
  assert.ok(!Object.hasOwn(must(f.claims[0]).request, "current_owner_epoch"));
});

test("partial listener startup failure closes successful subscriptions and never enables registration", async () => {
  const stopped: string[] = [];
  const ports: PrivateToolHostPorts = {
    async listenCalls() {
      return () => {
        stopped.push("calls");
      };
    },
    async listenLoanChanges() {
      throw new Error("fixture.listen_failed");
    },
    async claimCall() {
      throw new Error("unused");
    },
    async readLoanStatus() {
      throw new Error("unused");
    },
    async submitResult() {
      throw new Error("unused");
    },
  };
  const runtime = createPrivateToolHostRuntime(ports);
  await assert.rejects(runtime.ready, /listen_failed/u);
  assert.deepEqual(stopped, ["calls"]);
  const original = call("a");
  assert.throws(
    () =>
      runtime.registerLoan({
        loan_id: original.loan_id,
        caller: original.caller,
        declaration: original.declaration,
        handlers: [
          {
            binding: must(original.declaration.bindings[0]),
            execute: () => result(original),
          },
        ],
      }),
    /not_ready/u,
  );
  await runtime.dispose();
});

test("native restart retires idle handlers without claiming release or replaying the old result", async () => {
  const f = await fixture(),
    original = call("interrupted");
  const started = deferred<void>(),
    completed = deferred<PrivateToolHostResult>();
  const handle = f.add(original, {
    execute: () => {
      started.resolve();
      return completed.promise;
    },
  });
  const running = f.emit(original);
  await started.promise;
  const interruption = { code: "llm.workbench.task_interrupted_by_restart" };
  f.failStatus(interruption);
  await assert.rejects(handle.refresh(), interruption);
  await assert.rejects(handle.detach(), /release_unconfirmed/u);
  assert.equal(handle.status().native_phase, "active");
  completed.resolve(result(original));
  await running;
  assert.equal(f.submitted.length, 0);
  // A later successful status reply cannot revive this native-ended session.
  f.failStatus(null);
  await assert.rejects(handle.refresh(), interruption);
  await handle.detach();
  assert.equal(handle.status().native_phase, "active");
  await f.runtime.dispose();
});

test("transport unavailability is not native interruption and cannot authorize detachment", async () => {
  const f = await fixture(),
    original = call("unavailable");
  const handle = f.add(original, { execute: () => result(original) });
  const failure = { code: "llm.workbench.unavailable" };
  f.failStatus(failure);
  await assert.rejects(handle.refresh(), failure);
  await assert.rejects(handle.detach(), failure);
  f.failStatus(null);
  await f.emit(original);
  assert.equal(f.submitted.length, 1);
  f.phase(original.loan_id, "released");
  await handle.detach();
  await f.runtime.dispose();
});

test("a handler's forged restart error never substitutes for native lifecycle evidence", async () => {
  const f = await fixture(),
    original = call("forged-interruption");
  const handle = f.add(original, {
    execute: () => {
      throw { code: "llm.workbench.task_interrupted_by_restart" };
    },
  });
  await f.emit(original);
  assert.equal(f.submitted.length, 0);
  await assert.rejects(handle.detach(), /release_unconfirmed/u);
  assert.equal((await handle.refresh()).native_phase, "active");
  f.phase(original.loan_id, "released");
  await handle.detach();
  await f.runtime.dispose();
});
