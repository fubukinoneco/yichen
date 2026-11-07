import assert from "node:assert/strict";
import test from "node:test";
import type { BeichenConversationUpdate } from "../../../.tmp/yichen-contracts/index.js";
import {
  type AiConversationProgress,
  aiFloatingReducer,
  initialAiFloatingState,
  normalizeConversationBlocks,
} from "../src/ai/ai-floating-state.js";

function progressUpdate(
  kind: "tool_call" | "tool_result",
  detail: string,
  task: string | null,
): BeichenConversationUpdate {
  return {
    request_id: "parent",
    kind: "status",
    sidecar_sequence: null,
    text: null,
    code: null,
    attachment: null,
    progress: {
      item_id: "call",
      kind,
      state: kind === "tool_call" ? "running" : "completed",
      label: kind,
      detail,
      ...(task === null ? {} : { subagent_task: task }),
    },
  };
}

function initial() {
  return aiFloatingReducer(initialAiFloatingState, {
    type: "ai.request_started",
    requestId: "parent",
    sessionId: "session",
    text: "Delegate real work.",
    attachments: [],
  });
}

for (const tool of ["yichen.workbench.task_submit", "yichen_invoke_tool"]) {
  test(`live and durable ${tool} task cards preserve the actual delegated goal`, () => {
    const call = progressUpdate(
      "tool_call",
      tool,
      "Compute 1 + 2 independently.",
    );
    const result = progressUpdate("tool_result", tool, null);
    let state = aiFloatingReducer(initial(), {
      type: "ai.conversation_update",
      update: call,
    });
    state = aiFloatingReducer(state, {
      type: "ai.conversation_update",
      update: result,
    });
    const message = state.messages.find(
      (item) => item.id === "parent:assistant",
    );
    assert.ok(message);
    assert.deepEqual(message.blocks, [
      {
        kind: "subagent",
        subagent: {
          id: "call",
          toolName: tool,
          task: "Compute 1 + 2 independently.",
          state: "completed",
        },
      },
    ]);
    const callProgress: AiConversationProgress = {
      id: "call",
      kind: "tool_call",
      state: "running",
      label: "tool_call",
      detail: tool,
      subagentTask: "Compute 1 + 2 independently.",
    };
    const resultProgress: AiConversationProgress = {
      id: "call",
      kind: "tool_result",
      state: "completed",
      label: "tool_result",
      detail: tool,
    };
    assert.deepEqual(
      normalizeConversationBlocks([
        { kind: "progress", progress: callProgress },
        { kind: "progress", progress: resultProgress },
      ]),
      message.blocks,
    );
    assert.deepEqual(
      normalizeConversationBlocks(
        [{ kind: "progress", progress: callProgress }],
        [resultProgress],
      ),
      message.blocks,
    );
  });
}

test("ordinary wrapper calls never become subagent cards without upstream submission metadata", () => {
  let state = aiFloatingReducer(initial(), {
    type: "ai.conversation_update",
    update: progressUpdate("tool_call", "yichen_invoke_tool", null),
  });
  state = aiFloatingReducer(state, {
    type: "ai.conversation_update",
    update: progressUpdate("tool_result", "yichen_invoke_tool", null),
  });
  const message = state.messages.find((item) => item.id === "parent:assistant");
  assert.ok(message);
  assert.equal(
    message.blocks.some((block) => block.kind === "subagent"),
    false,
  );
  assert.equal(
    normalizeConversationBlocks(message.blocks).some(
      (block) => block.kind === "subagent",
    ),
    false,
  );
});

test("a persisted wrapper result with retained upstream task metadata reconstructs its submitted task card", () => {
  const progress: AiConversationProgress = {
    id: "call",
    kind: "tool_result",
    state: "completed",
    label: "tool_result",
    detail: "yichen_invoke_tool",
    subagentTask: "Compute independently.",
  };
  assert.deepEqual(
    normalizeConversationBlocks([{ kind: "progress", progress }]),
    [
      {
        kind: "subagent",
        subagent: {
          id: "call",
          toolName: "yichen_invoke_tool",
          task: "Compute independently.",
          state: "completed",
        },
      },
    ],
  );
  assert.deepEqual(
    normalizeConversationBlocks(
      [{ kind: "progress", progress }],
      [{ ...progress, subagentTask: null }],
    ),
    normalizeConversationBlocks([{ kind: "progress", progress }]),
  );
});

test("a parent terminal does not fabricate successful submission when no tool result arrived", () => {
  let state = aiFloatingReducer(initial(), {
    type: "ai.conversation_update",
    update: progressUpdate(
      "tool_call",
      "yichen_invoke_tool",
      "Compute independently.",
    ),
  });
  state = aiFloatingReducer(state, {
    type: "ai.conversation_update",
    update: {
      request_id: "parent",
      kind: "completed",
      sidecar_sequence: null,
      text: null,
      code: null,
      attachment: null,
      progress: null,
    },
  });
  const message = state.messages.find((item) => item.id === "parent:assistant");
  assert.ok(message);
  const card = message.blocks.find((block) => block.kind === "subagent");
  assert.equal(card?.kind === "subagent" && card.subagent.state, "running");
});
