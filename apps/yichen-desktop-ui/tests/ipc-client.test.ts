import assert from "node:assert/strict";
import test from "node:test";

import type { CommandResponseEnvelope } from "../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError as SharedDesktopRuntimeError } from "../src/core/desktop-runtime-error.js";
import {
  DesktopRuntimeError,
  normalizeInvokeError,
  unwrapResponse,
} from "../src/platform/ipc-client.js";

test("desktop runtime errors preserve structured retry metadata", () => {
  assert.equal(DesktopRuntimeError, SharedDesktopRuntimeError);
  const commandId = "command-resource";
  const response = {
    protocol_version: { major: 0, minor: 1 },
    trace: {
      trace_id: "1".repeat(32),
      span_id: "2".repeat(16),
    },
    command_id: commandId,
    outcome: {
      status: "failed",
      error: {
        code: "remote.resource_rate_limited",
        category: "rate_limited",
        message_key: "error.remote.resource_rate_limited",
        safe_params: {
          retry_after_unix_ms: 123_456,
          retry_after_ms: 60_000,
        },
        retryability: "automatic",
        severity: "warning",
        trace_id: "1".repeat(32),
        field_errors: [],
        conflict_summary: {},
        suggested_actions: [],
      },
    },
  } as CommandResponseEnvelope<never>;

  assert.throws(
    () => unwrapResponse(response, commandId),
    (error: unknown) => {
      assert.ok(error instanceof DesktopRuntimeError);
      assert.equal(error.code, "remote.resource_rate_limited");
      assert.equal(error.category, "rate_limited");
      assert.equal(error.retryability, "automatic");
      assert.equal(error.retryAfterUnixMs, 123_456);
      assert.equal(error.retryAfterMs, 60_000);
      assert.deepEqual(error.safeParams, {
        retry_after_unix_ms: 123_456,
        retry_after_ms: 60_000,
      });
      return true;
    },
  );
});

test("raw Tauri command codes remain actionable runtime errors", () => {
  const error = normalizeInvokeError(
    "xingshi.offline_recovery_active",
    "1".repeat(32),
  );

  assert.ok(error instanceof DesktopRuntimeError);
  assert.equal(error.code, "xingshi.offline_recovery_active");
  assert.equal(error.traceId, "1".repeat(32));
});
