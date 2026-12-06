import assert from "node:assert/strict";
import test from "node:test";
import type { CommandEnvelope } from "../../../.tmp/yichen-contracts/index.js";
import {
  approvedModStoreFeatures,
  createModStoreConfirmationRequest,
  type ModStoreActivateRequest,
  type ModStoreReviewMaterial,
  type ModStoreReviewPort,
  modStoreFeatureKey,
  modStoreInstallationRuntime,
  modStoreReviewRuntime,
  reviewTaskSummary,
  submitModStoreReview,
} from "../src/platform/mod-store-review-runtime.js";

// Shell ownership premise: auth.changed enters private-system loading;
// workspace.changed clears activeSubpage (app-state.ts). The mod_store page in
// FullToolSurface therefore unmounts on either normal scope switch. The panel's
// mounted guard suppresses late UI writes, not the original native Run's work.
// Fixtures below exercise projections only, not complete public Task schemas.

function fixture() {
  const events: string[] = [];
  const port: ModStoreReviewPort = {
    ...modStoreReviewRuntime,
    prepare: async (ref) => {
      events.push(`prepare:${ref}`);
      return { loan_id: "loan:original" } as Awaited<
        ReturnType<ModStoreReviewPort["prepare"]>
      >;
    },
    submit: async (ref) => {
      events.push(`submit:${ref}`);
      return { admitted: true, lifecycle_state: "queued" };
    },
    releaseUnsubmitted: async () => {
      events.push("release");
      return true;
    },
  };
  return { events, port };
}

test("review waits for the original loan attachment before attempting submit", async () => {
  const { events, port } = fixture();
  let finishAttach: (() => void) | undefined;
  const pending = submitModStoreReview(
    "run:original",
    () => events.push("attempt"),
    port,
    async (loanId) => {
      events.push(`attach:${loanId}`);
      await new Promise<void>((resolve) => {
        finishAttach = resolve;
      });
    },
  );
  await Promise.resolve();
  assert.deepEqual(events, ["prepare:run:original", "attach:loan:original"]);
  assert.ok(finishAttach);
  finishAttach();
  await pending;
  assert.deepEqual(events, [
    "prepare:run:original",
    "attach:loan:original",
    "attempt",
    "submit:run:original",
  ]);
});

test("attachment failure never submits or releases the original run", async () => {
  const { events, port } = fixture();
  await assert.rejects(
    submitModStoreReview(
      "run:original",
      () => events.push("attempt"),
      port,
      async () => {
        throw Error("unavailable");
      },
    ),
  );
  assert.deepEqual(events, ["prepare:run:original"]);
});

test("unknown submission propagates without retry or release", async () => {
  const { events, port } = fixture();
  port.submit = async () => {
    events.push("submit");
    throw Error("unknown");
  };
  await assert.rejects(
    submitModStoreReview(
      "run:original",
      () => events.push("attempt"),
      port,
      async () => {},
    ),
  );
  assert.deepEqual(events, ["prepare:run:original", "attempt", "submit"]);
});

test("explicit rejection remains rejection, not a queued admission", async () => {
  const { port } = fixture();
  port.submit = async () => ({ admitted: false, disposition: "rejected" });
  const result = await submitModStoreReview(
    "run:original",
    () => {},
    port,
    async () => {},
  );
  assert.equal(reviewTaskSummary(result).admission, "rejected");
  assert.equal(reviewTaskSummary(result).lifecycle, null);
});

test("projection uses only original Task fields and leaves absent results unknown", () => {
  assert.deepEqual(
    reviewTaskSummary({
      task: { lifecycle_state: "terminal", execution_ref: "task:original" },
    }),
    {
      admission: "unknown",
      lifecycle: "terminal",
      executionRef: "task:original",
      failureCodes: [],
    },
  );
  for (const value of [
    null,
    undefined,
    [],
    "finished",
    { ok: true },
    { task: { lifecycle_state: 42 } },
  ]) {
    assert.deepEqual(reviewTaskSummary(value), {
      admission: "unknown",
      lifecycle: null,
      executionRef: null,
      failureCodes: [],
    });
  }
});

test("an original terminal review shows only a bounded set of error codes from its bound GET", () => {
  const executionRef = `task:${"a".repeat(64)}`;
  const task = {
    execution_ref: executionRef, lifecycle_state: "terminal", terminal_disposition: "blocked",
    errors: [
      { code: "llm.workbench.channels.unavailable", sanitized_summary: "fixture private detail" },
      { code: "llm.workbench.channels.unavailable" }, { code: "X:/fixture-private.log" },
      { code: "invalid\n" }, { code: "e".repeat(193) },
      { code: "second" }, { code: "third" }, { code: "fourth" }, { code: "not_listed" },
    ],
  };
  const response = {
    schema_version: "2.0", operation: "llm.task.get.result", execution_ref: executionRef,
    disposition: "final", error: null, task,
  };
  const summary = reviewTaskSummary(response);
  assert.deepEqual(summary.failureCodes, ["llm.workbench.channels.unavailable", "second", "third", "fourth"]);
  assert.doesNotMatch(JSON.stringify(summary), /fixture private detail/u);
  for (const result of [
    { ...response, error: { code: "unknown" } },
    { ...response, disposition: "active" },
    { ...response, execution_ref: `task:${"b".repeat(64)}` },
    { ...response, task: { ...task, errors: [] } },
    { ...response, task: { ...task, terminal_disposition: "completed" } },
  ]) assert.deepEqual(reviewTaskSummary(result).failureCodes, []);
});

function materialFixture(): ModStoreReviewMaterial {
  return {
    pending_id: "pending:original",
    pending_status: "reviewed",
    preview: {
      pending_id: "pending:original",
      component_id: "sample.component",
      component_version: "1",
      provider_id: "sample.provider",
      zip_sha256: "a".repeat(64),
      version_digest: "b".repeat(64),
      permissions_digest: "c".repeat(64),
      requested_features: [
        {
          feature: { package_id: "z-package", feature_slice: "required" },
          required: true,
        },
        {
          feature: { package_id: "a-package", feature_slice: "optional" },
          required: false,
        },
      ],
    },
    material: {
      review_id: "review:original",
      task_ref: "run:original",
      execution_ref: "task:original",
      report_ref: "report:original",
      original_request: {},
      original_task: {},
      original_report: {},
      collected_at_unix_ms: 1,
    },
    content_kind: "terminal_result_summary",
    result_summary: "Original summary, not a full attachment",
    confirmations: [],
    next_confirmation_cursor: null,
  };
}

test("stored material without verified ACK or explicit consent cannot construct a confirmation", () => {
  for (const [ack, consent] of [
    [false, true],
    [true, false],
    [false, false],
  ]) {
    assert.throws(() =>
      createModStoreConfirmationRequest(
        materialFixture(),
        ack ?? false,
        consent ?? false,
        new Set(),
        "confirm:original",
      ),
    );
  }
});

test("optional grants are off by default and selected grants use native canonical ordering", () => {
  const material = materialFixture();
  assert.deepEqual(approvedModStoreFeatures(material.preview, new Set()), [
    { package_id: "z-package", feature_slice: "required" },
  ]);
  const checked = new Set([
    modStoreFeatureKey({ package_id: "a-package", feature_slice: "optional" }),
    modStoreFeatureKey({
      package_id: "foreign",
      feature_slice: "not-requested",
    }),
  ]);
  const request = createModStoreConfirmationRequest(
    material,
    true,
    true,
    checked,
    "confirm:original",
  );
  assert.deepEqual(request.approved_features, [
    { package_id: "a-package", feature_slice: "optional" },
    { package_id: "z-package", feature_slice: "required" },
  ]);
  assert.equal(request.pending_id, material.pending_id);
  assert.equal(request.review_id, material.material.review_id);
});

test("native installer wires preserve original references, bounded cursors and no path, bytes or activation key input", async () => {
  const originalWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  const calls: Array<{ command: string; request: CommandEnvelope<unknown> }> =
    [];
  Object.defineProperty(globalThis, "window", {
    configurable: true,
    value: {
      __TAURI_INTERNALS__: {
        invoke: async (
          command: string,
          args: { request: CommandEnvelope<unknown> },
        ) => {
          calls.push({ command, request: args.request });
          return {
            protocol_version: args.request.protocol_version,
            trace: args.request.trace,
            command_id: args.request.command_id,
            outcome: { status: "succeeded", data: null },
          };
        },
      },
    },
  });
  try {
    await modStoreInstallationRuntime.importZip("import:original");
    const cursor = { collected_at_unix_ms: 1, review_id: "review:original" };
    await modStoreInstallationRuntime.savedReviews("pending:original", cursor);
    const confirmationCursor = {
      confirmed_at_unix_ms: 2,
      confirmation_id: "confirmation:original",
    };
    await modStoreInstallationRuntime.reviewMaterial(
      "pending:original",
      "review:original",
      confirmationCursor,
    );
    await modStoreInstallationRuntime.confirmLocal(
      createModStoreConfirmationRequest(
        materialFixture(),
        true,
        true,
        new Set(),
        "confirm:original",
      ),
    );
    const activation: ModStoreActivateRequest = {
      contract_version: 1,
      confirmation_id: "confirmation:original",
    };
    await modStoreInstallationRuntime.activateConfirmed(activation);
    await modStoreInstallationRuntime.activateConfirmed(activation);
    assert.deepEqual(
      calls.map(({ command }) => command),
      [
        "mod_store_runtime_import_zip",
        "mod_store_runtime_saved_reviews",
        "mod_store_runtime_review_material",
        "mod_store_runtime_confirm_local",
        "mod_store_runtime_activate_confirmed",
        "mod_store_runtime_activate_confirmed",
      ],
    );
    assert.deepEqual(calls[0]?.request.payload, {
      contract_version: 1,
      import_request_ref: "import:original",
    });
    assert.deepEqual(calls[1]?.request.payload, {
      contract_version: 1,
      pending_id: "pending:original",
      limit: 10,
      after: cursor,
    });
    assert.deepEqual(calls[2]?.request.payload, {
      contract_version: 1,
      pending_id: "pending:original",
      review_id: "review:original",
      after_confirmation: confirmationCursor,
    });
    assert.deepEqual(calls[4]?.request.payload, activation);
    assert.deepEqual(calls[5]?.request.payload, activation);
    for (const { command, request } of calls)
      assert.equal(
        request.command,
        command.replace("mod_store_runtime_", "mod_store.runtime."),
      );
  } finally {
    if (originalWindow)
      Object.defineProperty(globalThis, "window", originalWindow);
    else Reflect.deleteProperty(globalThis, "window");
  }
});

test("unknown activation makes exactly one call; explicit reread keeps the same native confirmation key", async () => {
  const originalWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  const payloads: unknown[] = [];
  Object.defineProperty(globalThis, "window", {
    configurable: true,
    value: {
      __TAURI_INTERNALS__: {
        invoke: async (
          _command: string,
          args: { request: CommandEnvelope<unknown> },
        ) => {
          payloads.push(args.request.payload);
          throw new Error("outcome_unknown");
        },
      },
    },
  });
  const request: ModStoreActivateRequest = {
    contract_version: 1,
    confirmation_id: "confirmation:original",
  };
  try {
    await assert.rejects(
      modStoreInstallationRuntime.activateConfirmed(request),
    );
    assert.equal(payloads.length, 1);
    await assert.rejects(
      modStoreInstallationRuntime.activateConfirmed(request),
    );
    assert.deepEqual(payloads, [request, request]);
  } finally {
    if (originalWindow)
      Object.defineProperty(globalThis, "window", originalWindow);
    else Reflect.deleteProperty(globalThis, "window");
  }
});
