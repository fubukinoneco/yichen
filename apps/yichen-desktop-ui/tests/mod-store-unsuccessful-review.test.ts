import assert from "node:assert/strict";
import test from "node:test";
import type { CommandEnvelope } from "../../../.tmp/yichen-contracts/index.js";
import {
  type ModStoreUnsuccessfulReviewFinish,
  modStoreReviewRuntime,
  reviewGrantReleaseLabel,
  unsuccessfulModStoreReviewReason,
} from "../src/platform/mod-store-review-runtime.js";

test("a negative grant receipt, absent receipt and released grant remain distinct", () => {
  assert.equal(reviewGrantReleaseLabel({released:false, release_state:"not_released"}), "原授权归还检查已返回，本次未确认归还");
  assert.equal(reviewGrantReleaseLabel({released:false, release_state:"unconfirmed", release_error:"session_changed"}),
    "无法确认原授权归还：工作台进程已更换");
  assert.equal(reviewGrantReleaseLabel({released:false}), "原授权尚未确认归还");
  assert.equal(reviewGrantReleaseLabel({released:true, release_state:"released"}), "原授权已归还");
});

function terminal(disposition: string, lifecycle = "terminal") {
  return {
    schema_version: "2.0",
    operation: "llm.task.get.result",
    disposition: "final",
    error: null,
    task: { lifecycle_state: lifecycle, terminal_disposition: disposition },
  };
}

test("unsuccessful finish is offered only for explicit rejection or observed unsuccessful terminal Get", () => {
  assert.equal(
    unsuccessfulModStoreReviewReason({
      schema_version: "2.0",
      operation: "llm.task.submit.result",
      admitted: false,
    }),
    "submission_rejected",
  );
  for (const disposition of ["failed", "blocked", "cancelled"] as const) {
    assert.equal(
      unsuccessfulModStoreReviewReason(terminal(disposition)),
      disposition,
    );
  }
});

test("completed, active, pending submission, unknown and malformed observations never enable finish", () => {
  const invalid: unknown[] = [
    terminal("completed"),
    terminal("failed", "active"),
    terminal("failed", "queued"),
    terminal("failed", "finalizing"),
    terminal("failed", "cancelling"),
    terminal("unknown"),
    { ...terminal("failed"), disposition: "active" },
    { ...terminal("failed"), error: { code: "unavailable" } },
    { ...terminal("failed"), schema_version: "1.0" },
    { ...terminal("failed"), task: null },
    {
      schema_version: "2.0",
      operation: "llm.task.submit.result",
      admitted: true,
      lifecycle_state: "queued",
    },
    {
      schema_version: "2.0",
      operation: "llm.task.submit.result",
      admitted: null,
    },
    { admitted: false },
    { task: { terminal_disposition: "failed" } },
    null,
    undefined,
    [],
    "failed",
  ];
  for (const value of invalid)
    assert.equal(unsuccessfulModStoreReviewReason(value), null);
});

test("finish sends exactly the original v1 Run reference and preserves released false and true", async () => {
  const originalWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  const requests: Array<{
    command: string;
    request: CommandEnvelope<unknown>;
  }> = [];
  let result: ModStoreUnsuccessfulReviewFinish = {
    run_ref: "run:original",
    pending_id: "pending:original",
    finish_disposition: "terminal_report_dropped",
    terminal_disposition: "blocked",
    released: false,
  };
  Object.defineProperty(globalThis, "window", {
    configurable: true,
    value: {
      __TAURI_INTERNALS__: {
        invoke: async (
          command: string,
          args: { request: CommandEnvelope<unknown> },
        ) => {
          requests.push({ command, request: args.request });
          return {
            protocol_version: args.request.protocol_version,
            trace: args.request.trace,
            command_id: args.request.command_id,
            outcome: { status: "succeeded", data: result },
          };
        },
      },
    },
  });
  try {
    assert.deepEqual(
      await modStoreReviewRuntime.finishUnsuccessful("run:original"),
      result,
    );
    assert.equal(requests.length, 1);
    result = { ...result, released: true };
    assert.deepEqual(
      await modStoreReviewRuntime.finishUnsuccessful("run:original"),
      result,
    );
    assert.equal(requests.length, 2);
    for (const { command, request } of requests) {
      assert.equal(command, "mod_store_runtime_review_finish_unsuccessful");
      assert.equal(
        request.command,
        "mod_store.runtime_review.finish_unsuccessful",
      );
      assert.deepEqual(request.payload, {
        contract_version: 1,
        run_ref: "run:original",
      });
    }
  } finally {
    if (originalWindow)
      Object.defineProperty(globalThis, "window", originalWindow);
    else Reflect.deleteProperty(globalThis, "window");
  }
});

test("unknown finish propagates after one call without automatic ACK, cancel, release or retry", async () => {
  const originalWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  const commands: string[] = [];
  Object.defineProperty(globalThis, "window", {
    configurable: true,
    value: {
      __TAURI_INTERNALS__: {
        invoke: async (command: string) => {
          commands.push(command);
          throw new Error("unknown");
        },
      },
    },
  });
  try {
    await assert.rejects(
      modStoreReviewRuntime.finishUnsuccessful("run:original"),
    );
    assert.deepEqual(commands, [
      "mod_store_runtime_review_finish_unsuccessful",
    ]);
  } finally {
    if (originalWindow)
      Object.defineProperty(globalThis, "window", originalWindow);
    else Reflect.deleteProperty(globalThis, "window");
  }
});
