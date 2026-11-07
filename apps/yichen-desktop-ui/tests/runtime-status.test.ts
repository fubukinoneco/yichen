import assert from "node:assert/strict";
import test from "node:test";

import type { PostgresRuntimeStatusSummary } from "../../../.tmp/yichen-contracts/index.js";
import { presentPostgresRuntimeStatus } from "../src/core/runtime-status.js";

function status(
  overrides: Partial<PostgresRuntimeStatusSummary>,
): PostgresRuntimeStatusSummary {
  return {
    state: "healthy",
    loopback_port: 5432,
    restart_attempts_in_window: 0,
    restart_in_ms: null,
    diagnostic_code: null,
    suggested_action: "none",
    resources: null,
    ...overrides,
  };
}

test("presents a healthy runtime without exposing diagnostics", () => {
  assert.deepEqual(presentPostgresRuntimeStatus(status({})), {
    label: "运行正常",
    detail: "本地数据服务可用",
    tone: "positive",
    canRetry: false,
  });
});

test("offers retry only when the backend contract allows it", () => {
  const presentation = presentPostgresRuntimeStatus(
    status({
      state: "restart_exhausted",
      loopback_port: null,
      diagnostic_code: "postgres.process_exited",
      suggested_action: "retry",
    }),
  );

  assert.equal(presentation.tone, "negative");
  assert.equal(presentation.canRetry, true);
  assert.equal("diagnostic_code" in presentation, false);
});
