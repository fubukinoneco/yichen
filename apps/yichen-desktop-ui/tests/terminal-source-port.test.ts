import assert from "node:assert/strict";
import test from "node:test";
import { formatLlmWorkbenchLines } from "../src/components/terminal/terminal-source-port.js";
import type { LlmWorkbenchTaskListResult } from "../src/platform/terminal-runtime.js";

function taskResult(): LlmWorkbenchTaskListResult {
  return {
    schema_version: "2.0",
    operation: "llm.control.observation.task.list.result",
    tasks: [
      {
        execution_ref: "task:123",
        task_port_ref: "port:desktop",
        origin_kind: "workbench_user",
        lifecycle_state: "active",
        phase: "executing",
        terminal_disposition: null,
        display: {
          display_locale: "zh-CN",
          display_name: "天枢",
          display_title: "整理工作台状态",
        },
        created_at_unix_ms: 1_700_000_000_000,
        updated_at_unix_ms: 1_700_000_001_000,
        finalized_at_unix_ms: null,
        artifacts: [],
        artifact_count: 0,
        artifacts_truncated: false,
        errors: [],
        error_count: 0,
        errors_truncated: false,
      },
    ],
    next_cursor: null,
  };
}

test("LLM terminal formats the bounded V2 task projection", () => {
  const lines = formatLlmWorkbenchLines(taskResult());
  assert.equal(lines.length, 1);
  assert.match(lines[0] ?? "", /task task:123 state=executing/u);
  assert.match(lines[0] ?? "", /title=整理工作台状态/u);
});

test("LLM terminal has a stable V2 empty projection", () => {
  assert.deepEqual(
    formatLlmWorkbenchLines({
      schema_version: "2.0",
      operation: "llm.control.observation.task.list.result",
      tasks: [],
      next_cursor: null,
    }),
    ["[--:--:--] llm.task.empty"],
  );
});
