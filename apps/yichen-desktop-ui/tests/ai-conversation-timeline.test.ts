import assert from "node:assert/strict";
import test from "node:test";
import type {
  BeichenConversationTerminalDelivery,
  BeichenConversationUpdate,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  type AiConversationMessage,
  type AiConversationProgress,
  type AiConversationReasoning,
  type AiFloatingState,
  aiFloatingReducer,
  initialAiFloatingState,
  messageText,
} from "../src/ai/ai-floating-state.js";

function start(
  state: AiFloatingState,
  requestId: string,
  createdAtUnixMs?: number,
) {
  return aiFloatingReducer(state, {
    type: "ai.request_started",
    requestId,
    sessionId: "session",
    text: requestId,
    attachments: [],
    ...(createdAtUnixMs === undefined ? {} : { createdAtUnixMs }),
  });
}

function update(
  requestId: string,
  kind: BeichenConversationUpdate["kind"],
  fields: Partial<BeichenConversationUpdate> = {},
): BeichenConversationUpdate {
  return {
    request_id: requestId,
    kind,
    sidecar_sequence: null,
    text: null,
    code: null,
    attachment: null,
    progress: null,
    ...fields,
  };
}

function apply(
  state: AiFloatingState,
  value: BeichenConversationUpdate,
  createdAtUnixMs?: number,
) {
  return aiFloatingReducer(state, {
    type: "ai.conversation_update",
    update: value,
    ...(createdAtUnixMs === undefined ? {} : { createdAtUnixMs }),
  });
}

function progress(
  requestId: string,
  id: string,
  sequence: number,
  kind: "tool_call" | "tool_result" = "tool_call",
) {
  return update(requestId, "status", {
    sidecar_sequence: sequence,
    progress: {
      item_id: id,
      kind,
      state: kind === "tool_call" ? "running" : "completed",
      label: id,
      detail: "read_file",
    },
  });
}

function delivery(
  requestId: string,
  updates: ReadonlyArray<BeichenConversationUpdate>,
) {
  return {
    delivery_id: requestId,
    session_id: "session",
    user_text: requestId,
    attachments: [],
    created_at_unix_ms: 1,
    updates: [...updates],
  } satisfies BeichenConversationTerminalDelivery;
}

function reasoning(
  id: string,
  scope: AiConversationReasoning["scope"] = "reply",
): AiConversationProgress {
  return {
    id: `reasoning:${id}`,
    kind: "thinking",
    state: "completed",
    label: "Reasoning",
    detail: null,
    reasoning: {
      text: `Debug reasoning ${id}`,
      invocation_id: id,
      scope,
      tool_call_ids: scope === "tool_round" ? ["old-tool"] : [],
      observed_at_unix_ms: 30,
      truncated: false,
    },
  };
}

test("history backfill keeps a local failed exchange before a later successful exchange", () => {
  let state = apply(
    start(initialAiFloatingState, "failed"),
    update("failed", "failed", {
      code: "beichen.model_route_unavailable",
    }),
  );
  state = apply(
    start(state, "success"),
    update("success", "delta", { text: "Correct reply" }),
  );
  state = apply(state, update("success", "completed"));
  const before = state.messages.map((message) => message.id);
  const synced = aiFloatingReducer(state, {
    type: "ai.history_messages_synced",
    sessionId: "session",
    messages: state.messages
      .filter((message) => message.requestId === "success")
      .map((message) => ({
        ...message,
        createdAtUnixMs: message.role === "user" ? 100 : 200,
      })),
  });
  assert.deepEqual(
    synced.messages.map((message) => message.id),
    before,
  );
  assert.equal(
    synced.messages[1]?.errorCode,
    "beichen.model_route_unavailable",
  );
  assert.deepEqual(synced.messages.map(messageText), [
    "failed",
    "",
    "success",
    "Correct reply",
  ]);
});

test("new process items and body follow an interruption while a tool result updates its original row", () => {
  let state = apply(
    start(initialAiFloatingState, "old", 10),
    progress("old", "old-tool", 1),
    20,
  );
  assert.equal(state.messages[1]?.blocks[0]?.kind, "progress");
  assert.equal(messageText(state.messages[1]!), "");
  state = start(state, "next", 30);
  state = apply(state, progress("old", "old-tool", 2, "tool_result"), 40);
  assert.equal(state.messages.length, 3);
  state = apply(state, progress("old", "new-tool", 3), 50);
  state = apply(
    state,
    update("old", "delta", { sidecar_sequence: 4, text: "After interruption" }),
    60,
  );
  assert.deepEqual(
    state.messages.map((message) => message.id),
    ["old:user", "old:assistant", "next:user", "old:assistant:1"],
  );
  assert.equal(
    state.messages[1]?.blocks[0]?.kind === "progress" &&
      state.messages[1].blocks[0].progress.state,
    "completed",
  );
  assert.equal(state.messages[3]?.createdAtUnixMs, 50);
  assert.equal(messageText(state.messages[3]!), "After interruption");
});

test("late grouped history backfill cannot collapse completed interleaved fragments", () => {
  let state = apply(
    start(initialAiFloatingState, "old"),
    progress("old", "old-tool", 1),
  );
  state = start(state, "next");
  state = apply(
    state,
    update("old", "delta", { sidecar_sequence: 2, text: "After" }),
  );
  state = apply(state, update("old", "completed"));
  state = apply(state, update("next", "completed"));
  const incoming = state.messages
    .filter((message) => message.id !== "old:assistant:1")
    .map((message) => ({
      ...message,
      createdAtUnixMs: message.requestId === "old" ? 10 : 20,
      ...(message.id === "old:assistant"
        ? {
            blocks: [
              ...message.blocks,
              { kind: "text" as const, text: "Stale grouped answer" },
            ],
          }
        : {}),
    }));
  const before = state.messages.map((message) => message.id);
  for (const type of [
    "ai.history_messages_synced",
    "ai.history_messages_loaded",
  ] as const) {
    const backfilled =
      type === "ai.history_messages_synced"
        ? aiFloatingReducer(state, {
            type,
            sessionId: "session",
            messages: incoming,
          })
        : aiFloatingReducer(state, {
            type,
            sessionId: "session",
            messages: incoming,
            nextCursor: null,
            prepend: false,
          });
    assert.deepEqual(
      backfilled.messages.map((message) => message.id),
      before,
    );
    assert.deepEqual(backfilled.messages.map(messageText), [
      "old",
      "",
      "next",
      "After",
    ]);
  }
});

test("terminal replay preserves interleaved live fragments and appends an unseen tail exactly once", () => {
  const first = progress("old", "old-tool", 1);
  const second = update("old", "delta", {
    sidecar_sequence: 2,
    text: "Before",
  });
  const third = update("old", "delta", { sidecar_sequence: 3, text: "After" });
  const terminal = update("old", "completed");
  let state = apply(apply(start(initialAiFloatingState, "old"), first), second);
  state = start(state, "next");
  state = apply(state, third);
  state = apply(state, update("next", "started"));
  state = apply(
    state,
    update("next", "delta", { sidecar_sequence: 1, text: "New reply" }),
  );
  state = apply(state, terminal);
  const originalIds = state.messages.map((message) => message.id);
  const recovered = delivery("old", [
    first,
    second,
    third,
    update("old", "delta", { sidecar_sequence: 4, text: "Missed tail" }),
    terminal,
  ]);
  state = aiFloatingReducer(state, {
    type: "ai.terminal_delivery_received",
    delivery: recovered,
  });
  assert.deepEqual(
    state.messages.slice(0, originalIds.length).map((message) => message.id),
    originalIds,
  );
  assert.deepEqual(state.messages.map(messageText), [
    "old",
    "Before",
    "next",
    "After",
    "New reply",
    "Missed tail",
  ]);
  assert.equal(state.activeRequestId, "next");
  const repeated = aiFloatingReducer(state, {
    type: "ai.terminal_delivery_received",
    delivery: recovered,
  });
  assert.deepEqual(repeated.messages, state.messages);
  assert.deepEqual(
    repeated.appliedConversationUpdates,
    state.appliedConversationUpdates,
  );
  assert.deepEqual(repeated.terminalDeliveryAckIds, ["old"]);
});

test("null-sequence replay uses occurrence counts rather than losing repeated live text or an unseen repeat", () => {
  const repeat = update("old", "delta", { text: "Again. " });
  let state = apply(
    apply(start(initialAiFloatingState, "old"), repeat),
    repeat,
  );
  const recovered = delivery("old", [
    repeat,
    repeat,
    repeat,
    update("old", "completed"),
  ]);
  state = aiFloatingReducer(state, {
    type: "ai.terminal_delivery_received",
    delivery: recovered,
  });
  assert.equal(messageText(state.messages[1]!), "Again. Again. Again. ");
  const repeated = aiFloatingReducer(state, {
    type: "ai.terminal_delivery_received",
    delivery: recovered,
  });
  assert.deepEqual(repeated.messages, state.messages);
});

test("a complete owner receipt restores a missed middle fragment before acknowledging the request", () => {
  const a = update("old", "delta", { sidecar_sequence: 1, text: "A" });
  const b = update("old", "delta", { sidecar_sequence: 2, text: "B" });
  const c = update("old", "delta", { sidecar_sequence: 3, text: "C" });
  const terminal = update("old", "completed", { sidecar_sequence: 4 });
  const received = { type: "ai.terminal_delivery_received" as const, delivery: delivery("old", [a, b, c, terminal]) };
  for (const live of [[a, c], [c, a, b]]) {
    let state = start(initialAiFloatingState, "old");
    for (const value of live) state = apply(state, value);
    state = start(state, "next");
    state = apply(state, update("next", "started", { sidecar_sequence: 1 }));
    state = apply(state, update("next", "delta", { sidecar_sequence: 2, text: "Later" }));
    assert.equal(state.activeRequestId, "next");
    const recovered = aiFloatingReducer(state, received);
    assert.deepEqual(recovered.messages.map(messageText), ["old", "ABC", "next", "Later"]);
    assert.equal(recovered.activeRequestId, "next");
    assert.deepEqual(recovered.terminalDeliveryAckIds, ["old"]);
    assert.deepEqual(aiFloatingReducer(recovered, received).messages, recovered.messages);
  }
});

test("a known terminal still closes process rows recovered from an unseen delivery tail", () => {
  const terminal = update("old", "completed");
  let state = apply(start(initialAiFloatingState, "old"), terminal);
  state = aiFloatingReducer(state, {
    type: "ai.terminal_delivery_received",
    delivery: delivery("old", [progress("old", "missed-process", 1), terminal]),
  });
  const row = state.messages[1]?.blocks[0];
  assert.equal(row?.kind === "progress" && row.progress.state, "completed");
});

test("retransmitted numbered output does not duplicate body text", () => {
  const value = update("old", "delta", { sidecar_sequence: 1, text: "Once" });
  const state = apply(start(initialAiFloatingState, "old"), value);
  assert.equal(apply(state, value), state);
});

test("logical stream numbering retains later poll replies and makes terminal recovery idempotent", () => {
  for (const toolCount of [0, 15]) {
    const requestId = `polled-${toolCount}`;
    let sequence = 0;
    const updates: BeichenConversationUpdate[] = [
      update(requestId, "status", {
        sidecar_sequence: sequence++,
        progress: {
          item_id: "thinking",
          kind: "thinking",
          state: "running",
          label: "Thinking",
          detail: null,
        },
      }),
    ];
    for (let index = 0; index < toolCount; index += 1) {
      updates.push(
        progress(requestId, `tool-${index}`, sequence++),
        progress(requestId, `tool-${index}`, sequence++, "tool_result"),
      );
    }
    updates.push(
      update(requestId, "delta", {
        sidecar_sequence: sequence++,
        text: "Confirmed reply",
      }),
      update(requestId, "completed"),
    );
    let state = start(initialAiFloatingState, requestId);
    for (const value of updates.slice(0, toolCount === 0 ? 1 : 5)) {
      state = apply(state, value);
    }
    const terminalDelivery = delivery(requestId, updates);
    state = aiFloatingReducer(state, {
      type: "ai.terminal_delivery_received",
      delivery: terminalDelivery,
    });
    assert.deepEqual(state.messages.map(messageText), [
      requestId,
      "Confirmed reply",
    ]);
    assert.equal(state.pendingRequestIds.length, 0);
    assert.equal(state.activeRequestId, null);
    const progressRows = state.messages.flatMap((message) =>
      message.blocks.flatMap((block) =>
        block.kind === "progress" ? [block.progress] : [],
      ),
    );
    assert.equal(progressRows.length, toolCount + 1);
    assert.ok(progressRows.every((item) => item.state === "completed"));
    const replayed = aiFloatingReducer(state, {
      type: "ai.terminal_delivery_received",
      delivery: terminalDelivery,
    });
    assert.deepEqual(replayed.messages, state.messages);
    assert.deepEqual(replayed.terminalDeliveryAckIds, [requestId]);
  }
});

test("history-only terminal replay reuses durable body and tool rows rather than duplicating them", () => {
  const state: AiFloatingState = {
    ...initialAiFloatingState,
    activeSessionId: "session",
    messages: [
      {
        id: "old:user",
        requestId: "old",
        role: "user",
        blocks: [{ kind: "text", text: "old" }],
        attachments: [],
      },
      {
        id: "old:assistant",
        requestId: "old",
        role: "assistant",
        attachments: [],
        blocks: [
          {
            kind: "progress",
            progress: {
              id: "old-tool",
              kind: "tool_result",
              state: "completed",
              label: "old-tool",
              detail: "read_file",
            },
          },
          { kind: "text", text: "Durable answer" },
        ],
      },
    ],
  };
  const recovered = delivery("old", [
    progress("old", "old-tool", 1),
    progress("old", "old-tool", 2, "tool_result"),
    update("old", "delta", { sidecar_sequence: 3, text: "Durable answer" }),
    update("old", "completed"),
  ]);
  const replayed = aiFloatingReducer(state, {
    type: "ai.terminal_delivery_received",
    delivery: recovered,
  });
  assert.deepEqual(replayed.messages, [state.messages[0], { ...state.messages[1], nativePublicBody: true }]);
  assert.equal(
    replayed.messages[1]?.blocks[0]?.kind === "progress" &&
      replayed.messages[1].blocks[0].progress.state,
    "completed",
  );
});

test("attachment placement remains chronological and repeated attachment IDs do not create new fragments", () => {
  const file = {
    attachment_id: "file",
    transfer_id: "transfer",
    display_name: "report.txt",
    media_kind: "file" as const,
    mime_type: "text/plain",
    size_bytes: 1,
    temporary: true,
    capabilities: ["save_as" as const],
  };
  let state = apply(
    start(initialAiFloatingState, "old"),
    update("old", "attachment", { attachment: file }),
  );
  state = start(state, "next");
  state = apply(
    state,
    update("old", "attachment", {
      attachment: { ...file, attachment_id: "file-2" },
    }),
  );
  state = apply(state, update("old", "delta", { text: "After file" }));
  assert.deepEqual(
    state.messages.map((message) => [
      message.requestId,
      message.attachments.length,
      messageText(message),
    ]),
    [
      ["old", 0, "old"],
      ["old", 1, ""],
      ["next", 0, "next"],
      ["old", 1, "After file"],
    ],
  );
  assert.deepEqual(state.messages.at(-1)?.blocks.map((block) => block.kind), ["attachment", "text"]);
  const repeated = apply(
    state,
    update("old", "attachment", { attachment: file }),
  );
  assert.deepEqual(repeated.messages, state.messages);
});

test("a submitted subagent result updates the original task across an interruption", () => {
  const call = progress("old", "delegation", 1);
  call.progress = {
    ...call.progress!,
    detail: "yichen_invoke_tool",
    subagent_task: "Compute independently.",
  };
  let state = apply(start(initialAiFloatingState, "old"), call);
  state = start(state, "next");
  const result = progress("old", "delegation", 2, "tool_result");
  result.progress = { ...result.progress!, detail: "yichen_invoke_tool" };
  state = apply(state, result);
  assert.equal(state.messages.length, 3);
  assert.deepEqual(state.messages[1]?.blocks, [
    {
      kind: "subagent",
      subagent: {
        id: "delegation",
        toolName: "yichen_invoke_tool",
        task: "Compute independently.",
        state: "completed",
      },
    },
  ]);
});

test("CoT read-view supplementation and hiding leave ordinary live fragments and body order unchanged", () => {
  let state = apply(
    start(initialAiFloatingState, "old", 10),
    progress("old", "old-tool", 1),
    20,
  );
  state = start(state, "next", 30);
  state = apply(
    state,
    update("old", "delta", { sidecar_sequence: 2, text: "Final body" }),
    40,
  );
  state = apply(state, update("old", "completed"));
  const originalIds = state.messages.map((message) => message.id);
  const toolReasoning = reasoning("internal", "tool_round");
  const replyReasoning = reasoning("public");
  const source: AiConversationMessage = {
    id: "old:assistant",
    requestId: "old",
    role: "assistant",
    attachments: [],
    blocks: [
      { kind: "progress", progress: toolReasoning },
      state.messages[1]!.blocks[0]!,
      { kind: "progress", progress: replyReasoning },
      { kind: "text", text: "Final body" },
    ],
  };
  const action = {
    type: "ai.history_messages_synced" as const,
    sessionId: "session",
    messages: [source],
    cotEnabled: true,
  };
  state = aiFloatingReducer(state, action);
  assert.deepEqual(
    state.messages.map((message) => message.id),
    originalIds,
  );
  assert.equal(state.cotEnabled, true);
  assert.deepEqual(
    state.messages[1]?.blocks.map((block) =>
      block.kind === "progress" ? block.progress.id : block.kind,
    ),
    ["reasoning:internal", "old-tool"],
  );
  assert.deepEqual(
    state.messages[3]?.blocks.map((block) =>
      block.kind === "progress" ? block.progress.id : block.kind,
    ),
    ["reasoning:public", "text"],
  );
  assert.deepEqual(state.messages.map(messageText), [
    "old",
    "",
    "next",
    "Final body",
  ]);
  assert.equal(aiFloatingReducer(state, action), state);
  const hidden = aiFloatingReducer(state, { ...action, cotEnabled: false });
  assert.equal(hidden.cotEnabled, false);
  assert.deepEqual(
    hidden.messages.map((message) => message.id),
    originalIds,
  );
  assert.deepEqual(hidden.messages.map(messageText), [
    "old",
    "",
    "next",
    "Final body",
  ]);
  assert.equal(
    hidden.messages.some((message) =>
      message.blocks.some(
        (block) =>
          block.kind === "progress" && block.progress.reasoning != null,
      ),
    ),
    false,
  );
});

test("CoT OFF visibility updates clear cached debug rows even when no request is active", () => {
  let state: AiFloatingState = {
    ...initialAiFloatingState,
    cotEnabled: true,
    cotTruncated: true,
    messages: [
      {
        id: "old:assistant",
        requestId: "old",
        role: "assistant",
        attachments: [],
        blocks: [
          { kind: "progress", progress: reasoning("reply") },
          { kind: "text", text: "Public body" },
        ],
      },
    ],
  };
  const visibilityUpdate = {
    ...update("no-active-request", "status"),
    cot_enabled: false,
  } as BeichenConversationUpdate & { cot_enabled: boolean };
  state = apply(state, visibilityUpdate);
  assert.equal(state.cotEnabled, false);
  assert.equal(state.cotTruncated, false);
  assert.deepEqual(state.messages[0]?.blocks, [
    { kind: "text", text: "Public body" },
  ]);
});

test("late live CoT debug catch-up stays beside its tool round across a user insertion", () => {
  for (const subagent of [false, true]) {
    const call = progress("old", "old-tool", 1);
    if (subagent)
      call.progress = {
        ...call.progress!,
        detail: "yichen_invoke_tool",
        subagent_task: "Delegate independently.",
      };
    let state = apply(start(initialAiFloatingState, "old", 10), call, 20);
    state = start(state, "next", 30);
    state = apply(state, update("next", "started"));
    state = apply(
      state,
      update("next", "delta", { sidecar_sequence: 1, text: "New public body" }),
      40,
    );
    const ids = state.messages.map((message) => message.id);
    const bodies = state.messages.map(messageText);
    const debug = reasoning("late-on", "tool_round");
    state = apply(
      state,
      update("old", "status", {
        sidecar_sequence: 2,
        cot_enabled: true,
        progress: {
          item_id: debug.id,
          kind: debug.kind,
          state: debug.state,
          label: debug.label,
          detail: debug.detail,
          reasoning: {
            ...debug.reasoning!,
            tool_call_ids: [...debug.reasoning!.tool_call_ids],
          },
        },
      }),
      50,
    );
    assert.deepEqual(
      state.messages.map((message) => message.id),
      ids,
    );
    assert.deepEqual(state.messages.map(messageText), bodies);
    assert.equal(state.messages[1]?.createdAtUnixMs, 20);
    assert.equal(
      state.messages[1]?.blocks[0]?.kind === "progress" &&
        state.messages[1].blocks[0].progress.id,
      "reasoning:late-on",
    );
    assert.equal(
      state.messages[1]?.blocks[1]?.kind,
      subagent ? "subagent" : "progress",
    );
    assert.equal(state.activeRequestId, "next");
    state = apply(state, progress("old", "new-ordinary-tool", 3), 60);
    assert.equal(state.messages.at(-1)?.id, "old:assistant:1");
    const final = state.messages.at(-1)?.blocks[0];
    assert.equal(
      final?.kind === "progress" && final.progress.id,
      "new-ordinary-tool",
    );
  }
});
