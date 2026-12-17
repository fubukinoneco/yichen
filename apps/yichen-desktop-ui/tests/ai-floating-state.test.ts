import assert from "node:assert/strict";
import test from "node:test";
import type { BeichenConversationUpdate } from "../../../.tmp/yichen-contracts/index.js";

import {
  AI_ATTACHMENT_MAX_COUNT,
  AI_FLOATING_MIN_HEIGHT,
  AI_FLOATING_MIN_WIDTH,
  type AiConversationAttachment,
  aiFloatingReducer,
  initialAiFloatingState,
  messageText,
  normalizeConversationBlocks,
} from "../src/ai/ai-floating-state.js";

function textBlocks(text: string) {
  return text.length > 0 ? [{ kind: "text" as const, text }] : [];
}

test("history retry retains the initial page until success or session change", () => {
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.history_session_opened",
    sessionId: "history-a",
  });
  for (const retryCode of ["beichen.conversation_history_busy", "beichen.conversation_history_unavailable"]) {
    state = aiFloatingReducer(state, { type: "ai.history_loading", retryCode });
    assert.equal(state.historyLoading, true);
    assert.equal(state.historyRetryCode, retryCode);
    assert.equal(state.errorCode, null);
  }
  const other = aiFloatingReducer(state, {
    type: "ai.history_session_opened",
    sessionId: "history-b",
  });
  assert.equal(other.historyRetryCode, null);
  const success = aiFloatingReducer(state, {
    type: "ai.history_messages_loaded",
    sessionId: "history-a",
    messages: [],
    nextCursor: 17,
    prepend: false,
  });
  assert.equal(success.historyLoading, false);
  assert.equal(success.historyRetryCode, null);
  assert.equal(success.messagesCursor, 17);
  const failedPage = aiFloatingReducer(success, {
    type: "ai.history_failed",
    code: "beichen.conversation_history_unavailable",
  });
  assert.equal(failedPage.historyLoading, false);
  assert.equal(failedPage.errorCode, "beichen.conversation_history_unavailable");
});

test("background history sync preserves old pages, live output, cursor, draft and deduplicates", () => {
  const existing = {
    ...initialAiFloatingState,
    activeSessionId: "desktop-conversation",
    messagesCursor: 12,
    draft: "unsent draft",
    pendingRequestIds: ["live"],
    messages: [
      {
        id: "old:assistant",
        requestId: "old",
        role: "assistant" as const,
        blocks: textBlocks("older page"),
        attachments: [],
        createdAtUnixMs: 10,
      },
      {
        id: "live:assistant",
        requestId: "live",
        role: "assistant" as const,
        blocks: textBlocks("live output"),
        attachments: [],
      },
    ],
  };
  const liveMessage = existing.messages[1];
  assert.ok(liveMessage);
  const action = {
    type: "ai.history_messages_synced" as const,
    sessionId: "desktop-conversation",
    messages: [
      {
        ...liveMessage,
        blocks: textBlocks("stale snapshot"),
        createdAtUnixMs: 30,
      },
      {
        id: "out_new:assistant",
        requestId: "out_new",
        role: "assistant" as const,
        blocks: textBlocks("proactive result"),
        attachments: [],
        createdAtUnixMs: 20,
      },
    ],
  };
  const synced = aiFloatingReducer(existing, action);
  assert.deepEqual(synced.messages.map(messageText), [
    "older page",
    "proactive result",
    "live output",
  ]);
  assert.equal(synced.messagesCursor, 12);
  assert.equal(synced.draft, "unsent draft");
  assert.deepEqual(synced.pendingRequestIds, ["live"]);
  assert.equal(aiFloatingReducer(synced, action), synced);
  assert.equal(
    aiFloatingReducer(existing, { ...action, sessionId: "other" }),
    existing,
  );
});

test("a later catch-up page cannot move previously synchronized live messages to the end", () => {
  const liveMessage = {
    id: "live:assistant",
    requestId: "live",
    role: "assistant" as const,
    blocks: textBlocks("original output"),
    attachments: [],
  };
  const existing = {
    ...initialAiFloatingState,
    activeSessionId: "desktop-conversation",
    messages: [liveMessage],
  };
  const first = aiFloatingReducer(existing, {
    type: "ai.history_messages_synced",
    sessionId: "desktop-conversation",
    messages: [
      {
        ...liveMessage,
        blocks: textBlocks("stale snapshot"),
        createdAtUnixMs: 10,
      },
    ],
  });
  assert.equal(first.messages[0]?.createdAtUnixMs, 10);
  assert.equal(
    messageText(first.messages[0] ?? liveMessage),
    "original output",
  );
  const second = aiFloatingReducer(first, {
    type: "ai.history_messages_synced",
    sessionId: "desktop-conversation",
    messages: [
      {
        id: "out_new:assistant",
        requestId: "out_new",
        role: "assistant",
        blocks: textBlocks("new proactive output"),
        attachments: [],
        createdAtUnixMs: 20,
      },
    ],
  });
  assert.deepEqual(second.messages.map(messageText), [
    "original output",
    "new proactive output",
  ]);
});

test("initial history arriving after a request starts preserves live output and draft", () => {
  const liveMessage = {
    id: "live:assistant",
    requestId: "live",
    role: "assistant" as const,
    blocks: textBlocks("streamed output"),
    attachments: [],
  };
  const existing = {
    ...initialAiFloatingState,
    activeSessionId: "desktop-conversation",
    pendingRequestIds: ["live"],
    messages: [liveMessage],
    draft: "next message",
    historyLoading: true,
  };
  const result = aiFloatingReducer(existing, {
    type: "ai.history_messages_loaded",
    sessionId: "desktop-conversation",
    nextCursor: 12,
    prepend: false,
    messages: [
      {
        ...liveMessage,
        blocks: textBlocks("stale snapshot"),
        createdAtUnixMs: 20,
      },
      {
        id: "old:assistant",
        requestId: "old",
        role: "assistant",
        blocks: textBlocks("older history"),
        attachments: [],
        createdAtUnixMs: 10,
      },
    ],
  });
  assert.deepEqual(result.messages.map(messageText), [
    "older history",
    "streamed output",
  ]);
  assert.equal(result.draft, "next message");
  assert.deepEqual(result.pendingRequestIds, ["live"]);
  assert.equal(result.historyLoading, false);
});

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

function progressBlocks(
  items: ReadonlyArray<{
    id: string;
    kind: "status" | "thinking" | "tool_call" | "tool_result";
    state: "running" | "completed" | "failed";
    label: string;
    detail: string | null;
  }>,
) {
  return items.map((item) => ({ kind: "progress" as const, progress: item }));
}

test("history blocks use matching canonical progress without changing their order", () => {
  const running = {
    id: "thinking-1",
    kind: "thinking" as const,
    state: "running" as const,
    label: "Thinking",
    detail: null,
  };
  const completed = { ...running, state: "completed" as const };
  const failed = { ...running, id: "tool-2", state: "failed" as const };
  const blocks = [
    ...progressBlocks([running]),
    ...textBlocks("answer"),
    ...progressBlocks([failed]),
  ];
  assert.deepEqual(normalizeConversationBlocks(blocks, [completed, failed]), [
    ...progressBlocks([completed]),
    ...textBlocks("answer"),
    ...progressBlocks([failed]),
  ]);
  assert.equal(
    blocks[0]?.kind === "progress" && blocks[0].progress.state,
    "running",
  );
});

test("history reconciliation does not guess the state of unmatched progress", () => {
  const running = {
    id: "unmatched",
    kind: "thinking" as const,
    state: "running" as const,
    label: "Thinking",
    detail: null,
  };
  const blocks = progressBlocks([running]);
  assert.deepEqual(
    normalizeConversationBlocks(blocks, [
      { ...running, id: "different", state: "completed" },
    ]),
    blocks,
  );
  assert.deepEqual(normalizeConversationBlocks(blocks), blocks);
});

function attachment(
  attachmentId: string,
  displayName = `${attachmentId}.txt`,
): AiConversationAttachment {
  return {
    attachmentId,
    transferId: `transfer-${attachmentId}`,
    displayName,
    mediaKind: "file",
    mimeType: "text/plain",
    sizeBytes: 12,
    temporary: true,
    capabilities: ["save_as", "favorite"],
  };
}

test("AI float opens independently and remains fully inside the viewport", () => {
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.toggle",
  });
  state = aiFloatingReducer(state, {
    type: "ai.move",
    x: 5000,
    y: -100,
  });

  assert.equal(state.open, true);
  assert.equal(state.rect.y, 0);
  assert.ok(state.rect.x + state.rect.width <= state.viewport.width);
});

test("contextual subpages can open the AI float idempotently", () => {
  const opened = aiFloatingReducer(initialAiFloatingState, { type: "ai.open" });
  assert.equal(opened.open, true);
  assert.equal(aiFloatingReducer(opened, { type: "ai.open" }), opened);
});

test("AI float resizing honors stable Windows minimum dimensions", () => {
  const state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.resize",
    rect: { x: 0, y: 0, width: 20, height: 20 },
  });

  assert.equal(state.rect.width, AI_FLOATING_MIN_WIDTH);
  assert.equal(state.rect.height, AI_FLOATING_MIN_HEIGHT);
});

test("viewport changes recover an off-screen AI float", () => {
  const state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.viewport_changed",
    viewport: { width: 800, height: 500 },
  });

  assert.ok(state.rect.x >= 0);
  assert.ok(state.rect.y >= 0);
  assert.ok(state.rect.x + state.rect.width <= 800);
  assert.ok(state.rect.y + state.rect.height <= 500);
});

test("the untouched contextual AI float follows the bottom-right viewport anchor", () => {
  const state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.viewport_changed",
    viewport: { width: 1_600, height: 1_000 },
  });

  assert.equal(state.rect.x + state.rect.width, 1_584);
  assert.equal(state.rect.y + state.rect.height, 984);
});

test("AI conversation binds one request and appends ordered response deltas", () => {
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.draft_changed",
    value: "hello",
  });
  state = aiFloatingReducer(state, {
    type: "ai.request_started",
    requestId: "request-01",
    sessionId: "session-01",
    text: "hello",
    attachments: [],
  });
  state = aiFloatingReducer(state, {
    type: "ai.conversation_update",
    update: {
      request_id: "request-01",
      sidecar_sequence: 0,
      kind: "delta",
      text: "first",
      code: null,
      attachment: null,
      progress: null,
    },
  });
  state = aiFloatingReducer(state, {
    type: "ai.conversation_update",
    update: {
      request_id: "request-01",
      sidecar_sequence: 1,
      kind: "delta",
      text: " second",
      code: null,
      attachment: null,
      progress: null,
    },
  });
  state = aiFloatingReducer(state, {
    type: "ai.conversation_update",
    update: {
      request_id: "request-01",
      sidecar_sequence: null,
      kind: "completed",
      text: null,
      code: null,
      attachment: null,
      progress: null,
    },
  });

  assert.equal(state.draft, "");
  assert.equal(state.messages[0]?.role, "user");
  assert.equal(
    state.messages[1] === undefined ? "" : messageText(state.messages[1]),
    "first second",
  );
  assert.equal(state.activeRequestId, null);
});

test("typed interaction survives terminal replay and clears only after resume starts", () => {
  const interactionUpdate = {
    request_id: "request-wait",
    sidecar_sequence: null,
    kind: "interaction" as const,
    text: null,
    code: null,
    attachment: null,
    progress: null,
    interaction: {
      run_id: "run-wait",
      interaction_id: "wait-01",
      kind: "confirmation" as const,
      prompt: "允许写入文件吗？",
      subject: "write_file",
      expires_at_unix_ms: 1_800_000_000_000,
      metadata: { tool_call_id: "call-01" },
    },
  };
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.terminal_delivery_received",
    delivery: {
      delivery_id: "request-wait",
      session_id: "session-wait",
      user_text: "write it",
      attachments: [],
      updates: [interactionUpdate],
      created_at_unix_ms: 10,
    },
  });

  assert.equal(state.pendingInteraction?.interactionId, "wait-01");
  assert.equal(state.pendingInteraction?.expiresAtUnixMs, 1_800_000_000_000);
  assert.equal(state.statusText, "等待确认");
  state = aiFloatingReducer(state, {
    type: "ai.request_started",
    requestId: "request-resume",
    sessionId: "session-wait",
    text: "确认执行",
    attachments: [],
    interactionId: "wait-01",
  });
  assert.equal(state.pendingInteraction?.interactionId, "wait-01");
  state = aiFloatingReducer(state, {
    type: "ai.conversation_update",
    update: {
      request_id: "request-resume",
      sidecar_sequence: null,
      kind: "started",
      text: null,
      code: null,
      attachment: null,
      progress: null,
    },
  });
  assert.equal(state.pendingInteraction, null);
});

test("AI conversation ignores events for another active request", () => {
  const active = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.request_started",
    requestId: "request-01",
    sessionId: "session-01",
    text: "hello",
    attachments: [],
  });
  const unchanged = aiFloatingReducer(active, {
    type: "ai.conversation_update",
    update: {
      request_id: "request-02",
      sidecar_sequence: 0,
      kind: "delta",
      text: "wrong",
      code: null,
      attachment: null,
      progress: null,
    },
  });

  assert.equal(unchanged, active);
});

test("a late terminal delivery rebuilds its session and final reply before ACK", () => {
  const delivery = {
    delivery_id: "request-replay",
    session_id: "session-replay",
    user_text: "late question",
    attachments: [],
    updates: [
      {
        request_id: "request-replay",
        sidecar_sequence: 1,
        kind: "delta" as const,
        text: "final reply",
        code: null,
        attachment: null,
        progress: null,
      },
      {
        request_id: "request-replay",
        sidecar_sequence: null,
        kind: "completed" as const,
        text: null,
        code: null,
        attachment: null,
        progress: null,
      },
    ],
    created_at_unix_ms: 10,
  };
  const rebuilt = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.terminal_delivery_received",
    delivery,
  });

  assert.equal(rebuilt.activeSessionId, "session-replay");
  assert.equal(rebuilt.messages[0]?.requestId, "request-replay");
  assert.equal(
    rebuilt.messages[1] === undefined ? "" : messageText(rebuilt.messages[1]),
    "final reply",
  );
  assert.deepEqual(rebuilt.terminalDeliveryAckIds, ["request-replay"]);
  assert.equal(rebuilt.activeRequestId, null);

  const acknowledged = aiFloatingReducer(rebuilt, {
    type: "ai.terminal_delivery_acknowledged",
    deliveryId: "request-replay",
  });
  assert.deepEqual(acknowledged.terminalDeliveryAckIds, []);
  assert.equal(aiFloatingReducer(acknowledged, {
    type: "ai.terminal_delivery_acknowledged",
    deliveryId: "request-replay",
  }), acknowledged);
  const notPending = aiFloatingReducer({
    ...rebuilt,
    terminalDeliveryAckIds: ["request-replay", "another-delivery"],
  }, {
    type: "ai.terminal_delivery_not_pending",
    deliveryId: "request-replay",
  });
  assert.deepEqual(notPending.terminalDeliveryAckIds, ["another-delivery"]);
  assert.equal(notPending.messages, rebuilt.messages);
});

for (const label of ["确认执行", "拒绝执行", "取消任务"]) {
  test(`terminal replay preserves the durable interaction receipt: ${label}`, () => {
    const live = aiFloatingReducer(initialAiFloatingState, {
      type: "ai.request_started",
      requestId: "request-decision",
      sessionId: "session-decision",
      text: label,
      attachments: [],
    });
    for (const state of [initialAiFloatingState, live]) {
      const replayed = aiFloatingReducer(state, {
        type: "ai.terminal_delivery_received",
        delivery: {
          delivery_id: "request-decision",
          session_id: "session-decision",
          user_text: label,
          attachments: [],
          updates: [
            {
              request_id: "request-decision",
              sidecar_sequence: null,
              kind: "completed",
              text: null,
              code: null,
              attachment: null,
              progress: null,
            },
          ],
          created_at_unix_ms: 12,
        },
      });
      const receipts = replayed.messages.filter((item) => item.role === "user");
      assert.equal(receipts.length, 1);
      assert.equal(messageText(receipts[0]!), label);
    }
  });
}

test("live terminal followed by replay replaces rather than duplicates the reply", () => {
  let live = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.request_started",
    requestId: "request-live-replay",
    sessionId: "session-live-replay",
    text: "question",
    attachments: [],
  });
  for (const update of [
    {
      request_id: "request-live-replay",
      sidecar_sequence: 1,
      kind: "delta" as const,
      text: "one answer",
      code: null,
      attachment: null,
      progress: null,
    },
    {
      request_id: "request-live-replay",
      sidecar_sequence: null,
      kind: "completed" as const,
      text: null,
      code: null,
      attachment: null,
      progress: null,
    },
  ]) {
    live = aiFloatingReducer(live, {
      type: "ai.conversation_update",
      update,
    });
  }
  const replayed = aiFloatingReducer(live, {
    type: "ai.terminal_delivery_received",
    delivery: {
      delivery_id: "request-live-replay",
      session_id: "session-live-replay",
      user_text: "question",
      attachments: [],
      updates: [
        {
          request_id: "request-live-replay",
          sidecar_sequence: 1,
          kind: "delta",
          text: "one answer",
          code: null,
          attachment: null,
          progress: null,
        },
        {
          request_id: "request-live-replay",
          sidecar_sequence: null,
          kind: "completed",
          text: null,
          code: null,
          attachment: null,
          progress: null,
        },
      ],
      created_at_unix_ms: 11,
    },
  });

  assert.equal(replayed.messages.length, 2);
  assert.equal(
    replayed.messages[1] === undefined ? "" : messageText(replayed.messages[1]),
    "one answer",
  );
  assert.deepEqual(replayed.terminalDeliveryAckIds, ["request-live-replay"]);
});

test("terminal replay never interrupts a different visible history session", () => {
  const viewingHistory = {
    ...initialAiFloatingState,
    conversationView: "conversation" as const,
    activeSessionId: "session-being-read",
    messages: [
      {
        id: "history-message",
        requestId: "history-request",
        role: "assistant" as const,
        blocks: [{ kind: "text" as const, text: "keep visible" }],
        attachments: [],
      },
    ],
  };
  const unchanged = aiFloatingReducer(viewingHistory, {
    type: "ai.terminal_delivery_received",
    delivery: {
      delivery_id: "request-other-session",
      session_id: "session-other",
      user_text: "other",
      attachments: [],
      updates: [
        {
          request_id: "request-other-session",
          sidecar_sequence: 1,
          kind: "delta",
          text: "other answer",
          code: null,
          attachment: null,
          progress: null,
        },
        {
          request_id: "request-other-session",
          sidecar_sequence: null,
          kind: "completed",
          text: null,
          code: null,
          attachment: null,
          progress: null,
        },
      ],
      created_at_unix_ms: 12,
    },
  });

  assert.equal(unchanged, viewingHistory);
  assert.deepEqual(unchanged.terminalDeliveryAckIds, []);
});

test("AI conversation keeps accepted messages queued and activates them in FIFO order", () => {
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.request_started",
    requestId: "request-01",
    sessionId: "session-01",
    text: "first",
    attachments: [],
  });
  state = aiFloatingReducer(state, {
    type: "ai.request_started",
    requestId: "request-02",
    sessionId: "session-01",
    text: "second",
    attachments: [],
  });
  assert.equal(state.activeRequestId, null);
  assert.deepEqual(state.pendingRequestIds, ["request-01", "request-02"]);

  state = aiFloatingReducer(state, {
    type: "ai.conversation_update",
    update: {
      request_id: "request-01",
      sidecar_sequence: null,
      kind: "started",
      text: null,
      code: null,
      attachment: null,
      progress: null,
    },
  });
  assert.equal(state.activeRequestId, "request-01");
  assert.deepEqual(state.pendingRequestIds, ["request-01", "request-02"]);

  state = aiFloatingReducer(state, {
    type: "ai.conversation_update",
    update: {
      request_id: "request-01",
      sidecar_sequence: null,
      kind: "completed",
      text: null,
      code: null,
      attachment: null,
      progress: null,
    },
  });
  assert.equal(state.activeRequestId, null);
  assert.deepEqual(state.pendingRequestIds, ["request-02"]);

  state = aiFloatingReducer(state, {
    type: "ai.conversation_update",
    update: {
      request_id: "request-02",
      sidecar_sequence: null,
      kind: "started",
      text: null,
      code: null,
      attachment: null,
      progress: null,
    },
  });
  assert.equal(state.activeRequestId, "request-02");
  assert.deepEqual(state.pendingRequestIds, ["request-02"]);

  state = aiFloatingReducer(state, {
    type: "ai.conversation_update",
    update: {
      request_id: "request-02",
      sidecar_sequence: null,
      kind: "completed",
      text: null,
      code: null,
      attachment: null,
      progress: null,
    },
  });
  assert.equal(state.activeRequestId, null);
  assert.deepEqual(state.pendingRequestIds, []);
});

test("submission failure removes only the rejected queued request", () => {
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.request_started",
    requestId: "request-01",
    sessionId: "session-01",
    text: "first",
    attachments: [],
  });
  state = aiFloatingReducer(state, {
    type: "ai.request_started",
    requestId: "request-02",
    sessionId: "session-01",
    text: "second",
    attachments: [],
  });
  state = aiFloatingReducer(state, {
    type: "ai.request_submit_failed",
    requestId: "request-02",
    code: "beichen.conversation_queue_full",
  });

  assert.deepEqual(state.pendingRequestIds, ["request-01"]);
  assert.equal(state.messages[0]?.requestId, "request-01");
  assert.equal(state.draft, "second");
});

test("queued input leaves the running request's public text and tool steps live", () => {
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.request_started",
    requestId: "old",
    sessionId: "shared-session",
    text: "first task",
    attachments: [],
  });
  const apply = (
    kind: BeichenConversationUpdate["kind"],
    fields: Partial<BeichenConversationUpdate> = {},
  ) => {
    state = aiFloatingReducer(state, {
      type: "ai.conversation_update",
      update: update("old", kind, fields),
    });
  };
  apply("started");
  apply("delta", { text: "First, I will check the records." });
  state = aiFloatingReducer(state, {
    type: "ai.request_started",
    requestId: "next",
    sessionId: "shared-session",
    text: "also check the second record",
    attachments: [],
  });
  for (const [kind, progressState] of [
    ["tool_call", "running"],
    ["tool_result", "completed"],
  ] as const) {
    apply("status", {
      progress: {
        item_id: "old:tool-1",
        kind,
        state: progressState,
        label: "read_records",
        detail: null,
      },
    });
    const message = state.messages.find(
      (item) =>
        item.requestId === "old" &&
        item.blocks.some(
          (block) =>
            block.kind === "progress" && block.progress.id === "old:tool-1",
        ),
    );
    assert.ok(message);
    assert.ok(
      message.blocks.some(
        (block) =>
          block.kind === "progress" && block.progress.state === progressState,
      ),
    );
    assert.equal(state.activeRequestId, "old");
    assert.deepEqual(state.pendingRequestIds, ["old", "next"]);
  }
  apply("delta", { text: "\n\nThe first record is present." });
  const messages = state.messages.filter(
    (item) => item.requestId === "old" && item.role === "assistant",
  );
  assert.equal(messages.length, 2);
  assert.equal(
    messages.map(messageText).join(""),
    "First, I will check the records.\n\nThe first record is present.",
  );
  assert.ok(
    state.messages.findIndex((item) => item.id === "old:assistant") <
      state.messages.findIndex((item) => item.id === "next:user"),
  );
  assert.ok(
    state.messages.findIndex((item) => item.id === "next:user") <
      state.messages.findIndex((item) => item.id === messages[1]?.id),
  );
  assert.equal(
    state.messages.some((item) => item.id === "next:assistant"),
    false,
  );
});

test("late output and handoff completion cannot finish the following request's progress", () => {
  let state = initialAiFloatingState;
  for (const requestId of ["old", "next"]) {
    state = aiFloatingReducer(state, {
      type: "ai.request_started",
      requestId,
      sessionId: "shared-session",
      text: requestId,
      attachments: [],
    });
    state = aiFloatingReducer(state, {
      type: "ai.conversation_update",
      update: update(requestId, "started"),
    });
    state = aiFloatingReducer(state, {
      type: "ai.conversation_update",
      update: update(requestId, "status", {
        progress: {
          item_id: `${requestId}:thinking`,
          kind: "thinking",
          state: "running",
          label: "正在思考",
          detail: null,
        },
      }),
    });
  }
  const activeProgress = state.progressItems;
  state = aiFloatingReducer(state, {
    type: "ai.conversation_update",
    update: update("old", "status", { text: "旧轮进度" }),
  });
  assert.notEqual(state.statusText, "旧轮进度");
  const activeStatus = state.statusText;
  state = aiFloatingReducer(state, {
    type: "ai.conversation_update",
    update: update("old", "delta", { text: "已完成第一项核对。" }),
  });
  assert.equal(state.statusText, activeStatus);
  state = aiFloatingReducer(state, {
    type: "ai.conversation_update",
    update: update("old", "completed", {
      completion_reason: "later_same_path_input",
    }),
  });
  assert.equal(state.activeRequestId, "next");
  assert.deepEqual(state.pendingRequestIds, ["next"]);
  assert.deepEqual(state.progressItems, activeProgress);
  const oldMessages = state.messages.filter(
    (message) => message.requestId === "old" && message.role === "assistant",
  );
  const nextMessage = state.messages.find(
    (message) => message.id === "next:assistant",
  );
  assert.ok(oldMessages.length === 2 && nextMessage);
  assert.equal(oldMessages.map(messageText).join(""), "已完成第一项核对。");
  assert.ok(
    state.messages.indexOf(nextMessage) <
      state.messages.indexOf(oldMessages[1]!),
  );
  assert.ok(
    oldMessages
      .flatMap((message) => message.blocks)
      .some(
        (block) =>
          block.kind === "progress" && block.progress.label === "已接续",
      ),
  );
  assert.ok(
    nextMessage.blocks.some(
      (block) =>
        block.kind === "progress" && block.progress.state === "running",
    ),
  );
});

test("handoff terminal replay preserves stage text once and does not close the next input", () => {
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.request_started",
    requestId: "next",
    sessionId: "shared-session",
    text: "继续核对第二项",
    attachments: [],
  });
  state = aiFloatingReducer(state, {
    type: "ai.conversation_update",
    update: update("next", "started"),
  });
  const delivery = {
    delivery_id: "old",
    session_id: "shared-session",
    user_text: "先核对第一项",
    attachments: [],
    created_at_unix_ms: 1,
    updates: [
      update("old", "delta", { text: "第一项已核对。" }),
      update("old", "completed", {
        completion_reason: "later_same_path_input",
      }),
    ],
  };
  for (let replay = 0; replay < 2; replay += 1) {
    state = aiFloatingReducer(state, {
      type: "ai.terminal_delivery_received",
      delivery,
    });
  }
  const messages = state.messages.filter(
    (message) => message.id === "old:assistant",
  );
  assert.equal(messages.length, 1);
  assert.equal(messageText(messages[0]!), "第一项已核对。");
  assert.equal(
    messages[0]!.blocks.filter(
      (block) =>
        block.kind === "progress" && block.progress.id === "old:handoff",
    ).length,
    1,
  );
  assert.equal(state.activeRequestId, "next");
  assert.deepEqual(state.pendingRequestIds, ["next"]);
});

test("repair mode clears stale request activity while preserving the failure", () => {
  const state = {
    ...initialAiFloatingState,
    activeRequestId: "request-01",
    pendingRequestIds: ["request-01", "request-02"],
    statusText: "正在思考",
    errorCode: "beichen.health_failed",
    progressItems: [
      {
        id: "thinking-01",
        kind: "thinking" as const,
        state: "running" as const,
        label: "正在思考",
        detail: null,
      },
    ],
  };

  const repaired = aiFloatingReducer(state, {
    type: "ai.repair_mode_entered",
  });

  assert.equal(repaired.activeRequestId, null);
  assert.deepEqual(repaired.pendingRequestIds, []);
  assert.equal(repaired.statusText, null);
  assert.deepEqual(repaired.progressItems, []);
  assert.equal(repaired.errorCode, "beichen.health_failed");
});

test("pending requests keep the live session visible", () => {
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.request_started",
    requestId: "request-01",
    sessionId: "session-live",
    text: "first",
    attachments: [],
  });
  const unchanged = aiFloatingReducer(state, {
    type: "ai.history_session_opened",
    sessionId: "session-history",
  });
  assert.equal(unchanged, state);

  state = aiFloatingReducer(state, { type: "ai.history_back" });
  assert.equal(state.conversationView, "conversation");
  assert.equal(state.activeSessionId, "session-live");
});

test("staged attachments remain pending until an explicit send", () => {
  const attachment = {
    attachmentId: "attachment-01",
    transferId: "transfer-01",
    displayName: "photo.png",
    mediaKind: "image" as const,
    mimeType: "image/png",
    sizeBytes: 1024,
    temporary: true,
    capabilities: ["save_as" as const, "favorite" as const],
  };
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.attachments_staging_started",
  });
  state = aiFloatingReducer(state, {
    type: "ai.attachments_staged",
    attachments: [attachment],
  });

  assert.equal(state.messages.length, 0);
  assert.deepEqual(state.pendingAttachments, [attachment]);

  state = aiFloatingReducer(state, {
    type: "ai.request_started",
    requestId: "request-attachment-only",
    sessionId: "session-attachment-only",
    text: "",
    attachments: state.pendingAttachments,
  });

  assert.equal(state.pendingAttachments.length, 0);
  assert.equal(
    state.messages[0] === undefined ? "" : messageText(state.messages[0]),
    "",
  );
  assert.equal(state.messages[0]?.attachments[0]?.displayName, "photo.png");
});

test("attachment conversation events append assistant files without text", () => {
  const active = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.request_started",
    requestId: "request-01",
    sessionId: "session-01",
    text: "make a report",
    attachments: [],
  });
  const state = aiFloatingReducer(active, {
    type: "ai.conversation_update",
    update: {
      request_id: "request-01",
      sidecar_sequence: 1,
      kind: "attachment",
      text: null,
      code: null,
      attachment: {
        attachment_id: "attachment-out-01",
        transfer_id: "transfer-out-01",
        display_name: "report.pdf",
        media_kind: "file",
        mime_type: "application/pdf",
        size_bytes: 2048,
        temporary: true,
        capabilities: ["save_as", "favorite"],
      },
      progress: null,
    },
  });

  assert.equal(state.messages[1]?.role, "assistant");
  assert.equal(
    state.messages[1] === undefined ? "" : messageText(state.messages[1]),
    "",
  );
  assert.equal(state.messages[1]?.attachments[0]?.displayName, "report.pdf");
});

test("only a live assistant audio attachment is queued for one autoplay", () => {
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.request_started",
    requestId: "request-voice",
    sessionId: "session-voice",
    text: "请用语音回答",
    attachments: [],
  });
  state = aiFloatingReducer(state, {
    type: "ai.conversation_update",
    update: {
      request_id: "request-voice",
      sidecar_sequence: 2,
      kind: "completed",
      text: "好的",
      code: null,
      attachment: {
        attachment_id: "assistant-voice-01",
        transfer_id: "transfer-voice-01",
        display_name: "reply.wav",
        media_kind: "audio",
        mime_type: "audio/wav",
        size_bytes: 4096,
        temporary: true,
        capabilities: ["save_as", "preview"],
      },
      progress: null,
    },
  });

  assert.equal(state.activeRequestId, null);
  assert.deepEqual(state.pendingAutoPlayAudioAttachmentIds, [
    "assistant-voice-01",
  ]);

  state = aiFloatingReducer(state, {
    type: "ai.audio_autoplay_consumed",
    attachmentId: "assistant-voice-01",
  });
  assert.deepEqual(state.pendingAutoPlayAudioAttachmentIds, []);

  state = aiFloatingReducer(state, {
    type: "ai.history_session_opened",
    sessionId: "historical-session",
  });
  state = aiFloatingReducer(state, {
    type: "ai.history_messages_loaded",
    sessionId: "historical-session",
    messages: [
      {
        id: "historical-request:assistant",
        requestId: "historical-request",
        role: "assistant",
        blocks: textBlocks("历史语音"),
        attachments: [
          {
            attachmentId: "historical-voice",
            transferId: "historical-transfer",
            displayName: "historical.wav",
            mediaKind: "audio",
            mimeType: "audio/wav",
            sizeBytes: 4096,
            temporary: false,
            capabilities: ["preview"],
          },
        ],
      },
    ],
    nextCursor: null,
    prepend: false,
  });
  assert.deepEqual(state.pendingAutoPlayAudioAttachmentIds, []);
});

test("stage audio is queued in order across insertion without replaying consumed audio", () => {
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.request_started",
    requestId: "A",
    sessionId: "S",
    text: "A",
    attachments: [],
  });
  const audio = (id: string) => ({
    attachment_id: id,
    transfer_id: `transfer-${id}`,
    display_name: `${id}.wav`,
    media_kind: "audio" as const,
    mime_type: "audio/wav",
    size_bytes: 64,
    temporary: true,
    capabilities: ["preview" as const],
  });
  const deliver = (requestId: string, id: string) => {
    state = aiFloatingReducer(state, {
      type: "ai.conversation_update",
      update: update(requestId, "attachment", { attachment: audio(id) }),
    });
  };
  deliver("A", "stage-1");
  state = aiFloatingReducer(state, {
    type: "ai.request_started",
    requestId: "B",
    sessionId: "S",
    text: "B",
    attachments: [],
  });
  deliver("A", "stage-2");
  deliver("B", "stage-3");
  assert.deepEqual(state.pendingAutoPlayAudioAttachmentIds, [
    "stage-1",
    "stage-2",
    "stage-3",
  ]);
  state = aiFloatingReducer(state, {
    type: "ai.audio_autoplay_consumed",
    attachmentId: "stage-1",
  });
  deliver("A", "stage-1");
  assert.deepEqual(state.pendingAutoPlayAudioAttachmentIds, [
    "stage-2",
    "stage-3",
  ]);
  state = aiFloatingReducer(state, {
    type: "ai.conversation_update",
    update: update("A", "cancelled"),
  });
  assert.deepEqual(state.pendingAutoPlayAudioAttachmentIds, ["stage-3"]);
  state = aiFloatingReducer(state, { type: "ai.audio_autoplay_cleared" });
  assert.deepEqual(state.pendingAutoPlayAudioAttachmentIds, []);
});

test("attachment merging preserves user order while removing stable-id duplicates", () => {
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.attachments_staged",
    attachments: [attachment("z9"), attachment("a1")],
  });
  state = aiFloatingReducer(state, {
    type: "ai.attachments_staged",
    attachments: [attachment("m4"), attachment("z9", "duplicate.txt")],
  });

  assert.deepEqual(
    state.pendingAttachments.map((item) => item.attachmentId),
    ["z9", "a1", "m4"],
  );
  assert.equal(state.pendingAttachments[0]?.displayName, "z9.txt");
});

test("cumulative attachment limit rejects the whole overflowing batch", () => {
  const existing = Array.from(
    { length: AI_ATTACHMENT_MAX_COUNT - 1 },
    (_, index) => attachment(`attachment-${index}`),
  );
  const state = aiFloatingReducer(
    { ...initialAiFloatingState, pendingAttachments: existing },
    {
      type: "ai.attachments_staged",
      attachments: [attachment("overflow-1"), attachment("overflow-2")],
    },
  );

  assert.deepEqual(state.pendingAttachments, existing);
  assert.equal(state.errorCode, "beichen.attachment_limit_exceeded");
  assert.equal(state.stagingAttachments, false);
});

test("submission rejection restores both draft and staged attachments", () => {
  const staged = [attachment("restore-me")];
  let state = aiFloatingReducer(
    {
      ...initialAiFloatingState,
      draft: "keep this",
      pendingAttachments: staged,
    },
    {
      type: "ai.request_started",
      requestId: "request-rejected",
      sessionId: "session-rejected",
      text: "keep this",
      attachments: staged,
    },
  );
  state = aiFloatingReducer(state, {
    type: "ai.request_submit_failed",
    requestId: "request-rejected",
    code: "beichen.request_failed",
  });

  assert.equal(state.draft, "keep this");
  assert.deepEqual(state.pendingAttachments, staged);
  assert.equal(state.messages.length, 0);
  assert.equal(state.activeRequestId, null);
  assert.equal(state.errorCode, "beichen.request_failed");
});

test("save-as failure is independent from attachment staging state", () => {
  const state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.attachment_save_failed",
    code: "beichen.attachment_save_failed",
  });

  assert.equal(state.errorCode, "beichen.attachment_save_failed");
  assert.equal(state.stagingAttachments, false);
  assert.deepEqual(state.pendingAttachments, []);
});

test("history pages prepend without duplicating messages", () => {
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.history_session_opened",
    sessionId: "session-01",
  });
  state = aiFloatingReducer(state, {
    type: "ai.history_messages_loaded",
    sessionId: "session-01",
    messages: [
      {
        id: "message-31",
        requestId: "request-31",
        role: "assistant",
        blocks: [
          ...textBlocks("newer"),
          ...progressBlocks([
            {
              id: "tool-history-31",
              kind: "tool_result",
              state: "completed",
              label: "工具已完成：read_file",
              detail: "read_file",
            },
          ]),
        ],
        attachments: [],
      },
    ],
    nextCursor: 31,
    prepend: false,
  });
  state = aiFloatingReducer(state, {
    type: "ai.history_messages_loaded",
    sessionId: "session-01",
    messages: [
      {
        id: "message-01",
        requestId: "request-01",
        role: "user",
        blocks: textBlocks("older"),
        attachments: [],
      },
      {
        id: "message-31",
        requestId: "request-31",
        role: "assistant",
        blocks: textBlocks("duplicate"),
        attachments: [],
      },
    ],
    nextCursor: null,
    prepend: true,
  });

  assert.deepEqual(
    state.messages.map((message) => messageText(message)),
    ["older", "newer"],
  );
  assert.equal(state.messagesCursor, null);
  const historicalProgress = state.messages[1]?.blocks.find(
    (block) => block.kind === "progress",
  );
  assert.equal(
    historicalProgress !== undefined && historicalProgress.kind === "progress"
      ? historicalProgress.progress.id
      : null,
    "tool-history-31",
  );
});

test("persisted outbound assistant messages upsert into the active conversation", () => {
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.history_session_opened",
    sessionId: "session-01",
  });
  state = aiFloatingReducer(state, {
    type: "ai.history_messages_loaded",
    sessionId: "session-01",
    messages: [
      {
        id: "request-01:user",
        requestId: "request-01",
        role: "user",
        blocks: textBlocks("原有用户消息"),
        attachments: [],
      },
    ],
    nextCursor: null,
    prepend: false,
  });
  const refresh = {
    type: "ai.outbound_conversation_refreshed" as const,
    conversation: {
      sessionId: "session-01",
      title: "原有用户消息",
      preview: "北辰主动消息",
      updatedAtUnixMs: 2_000,
      messageCount: 2,
    },
    sessionId: "session-01",
    message: {
      id: "out_0123456789abcdef0123456789abcdef:assistant",
      requestId: "out_0123456789abcdef0123456789abcdef",
      role: "assistant" as const,
      blocks: textBlocks("北辰主动消息"),
      attachments: [],
      createdAtUnixMs: 2_000,
    },
  };
  state = aiFloatingReducer(state, refresh);
  state = aiFloatingReducer(state, refresh);

  assert.equal(state.activeSessionId, "session-01");
  assert.deepEqual(
    state.messages.map((message) => [message.role, messageText(message)]),
    [
      ["user", "原有用户消息"],
      ["assistant", "北辰主动消息"],
    ],
  );
  assert.equal(state.conversations[0]?.messageCount, 2);
});

test("full history reload restores the latest window without collapsing live updates", () => {
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.history_session_opened",
    sessionId: "desktop-conversation",
  });
  state = aiFloatingReducer(state, {
    type: "ai.history_messages_loaded",
    sessionId: "desktop-conversation",
    messages: [
      {
        id: "message-31",
        requestId: "request-31",
        role: "assistant",
        blocks: textBlocks("最新窗口"),
        attachments: [],
      },
    ],
    nextCursor: 31,
    prepend: false,
  });
  state = aiFloatingReducer(state, {
    type: "ai.history_messages_loaded",
    sessionId: "desktop-conversation",
    messages: [
      {
        id: "message-01",
        requestId: "request-01",
        role: "user",
        blocks: textBlocks("已展开的旧消息"),
        attachments: [],
      },
    ],
    nextCursor: null,
    prepend: true,
  });
  state = aiFloatingReducer(state, {
    type: "ai.outbound_conversation_refreshed",
    conversation: {
      sessionId: "desktop-conversation",
      title: "最新窗口",
      preview: "新到达的消息",
      updatedAtUnixMs: 3_000,
      messageCount: 3,
    },
    sessionId: "desktop-conversation",
    message: {
      id: "out_0123456789abcdef0123456789abcdef:assistant",
      requestId: "out_0123456789abcdef0123456789abcdef",
      role: "assistant",
      blocks: textBlocks("新到达的消息"),
      attachments: [],
    },
  });

  assert.deepEqual(state.messages.map(messageText), [
    "已展开的旧消息",
    "最新窗口",
    "新到达的消息",
  ]);
  assert.equal(state.messagesCursor, null);

  state = aiFloatingReducer(state, {
    type: "ai.history_messages_loaded",
    sessionId: "desktop-conversation",
    messages: [
      {
        id: "message-31",
        requestId: "request-31",
        role: "assistant",
        blocks: textBlocks("刷新后的最新窗口"),
        attachments: [],
      },
    ],
    nextCursor: 31,
    prepend: false,
  });

  assert.deepEqual(state.messages.map(messageText), ["刷新后的最新窗口"]);
  assert.equal(state.messagesCursor, 31);
});

test("outbound refresh updates an inactive conversation without switching views", () => {
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.history_session_opened",
    sessionId: "session-current",
  });
  state = aiFloatingReducer(state, {
    type: "ai.history_messages_loaded",
    sessionId: "session-current",
    messages: [
      {
        id: "current:user",
        requestId: "current",
        role: "user",
        blocks: textBlocks("当前会话"),
        attachments: [],
      },
    ],
    nextCursor: null,
    prepend: false,
  });
  state = aiFloatingReducer(state, {
    type: "ai.outbound_conversation_refreshed",
    conversation: {
      sessionId: "session-target",
      title: "目标会话",
      preview: "主动消息",
      updatedAtUnixMs: 3_000,
      messageCount: 3,
    },
    sessionId: "session-target",
    message: {
      id: "out_abcdef0123456789abcdef0123456789:assistant",
      requestId: "out_abcdef0123456789abcdef0123456789",
      role: "assistant",
      blocks: textBlocks("主动消息"),
      attachments: [],
      createdAtUnixMs: 3_000,
    },
  });

  assert.equal(state.activeSessionId, "session-current");
  assert.equal(state.conversationView, "conversation");
  assert.deepEqual(state.messages.map(messageText), ["当前会话"]);
  assert.equal(state.conversations[0]?.sessionId, "session-target");
});

test("structured progress replaces tool start with tool result", () => {
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.request_started",
    requestId: "request-01",
    sessionId: "session-01",
    text: "inspect",
    attachments: [],
  });
  state = aiFloatingReducer(state, {
    type: "ai.conversation_update",
    update: {
      request_id: "request-01",
      sidecar_sequence: 1,
      kind: "status",
      text: "正在调用工具：read_file",
      code: null,
      attachment: null,
      progress: {
        item_id: "tool-01",
        kind: "tool_call",
        state: "running",
        label: "正在调用工具：read_file",
        detail: "read_file",
      },
    },
  });
  state = aiFloatingReducer(state, {
    type: "ai.conversation_update",
    update: {
      request_id: "request-01",
      sidecar_sequence: 2,
      kind: "status",
      text: "工具已完成：read_file",
      code: null,
      attachment: null,
      progress: {
        item_id: "tool-01",
        kind: "tool_result",
        state: "completed",
        label: "工具已完成：read_file",
        detail: "read_file",
      },
    },
  });

  assert.equal(state.progressItems.length, 1);
  assert.equal(state.progressItems[0]?.kind, "tool_result");
  assert.equal(state.progressItems[0]?.state, "completed");
  const assistant = state.messages.find(
    (message) => message.role === "assistant",
  );
  const assistantProgress = assistant?.blocks.filter(
    (block) => block.kind === "progress",
  );
  assert.equal(assistantProgress?.length, 1);
  assert.equal(
    assistantProgress?.[0] !== undefined &&
      assistantProgress[0].kind === "progress"
      ? assistantProgress[0].progress.kind
      : null,
    "tool_result",
  );
});

test("tool and context budget status updates one stable UI row", () => {
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.request_started",
    requestId: "request-budget",
    sessionId: "session-budget",
    text: "inspect",
    attachments: [],
  });
  for (const [sequence, label] of [
    [1, "工具调用 0 / 240，估算输入余量 50,000 tokens"],
    [2, "工具调用 2 / 240，估算输入余量 42,000 tokens"],
  ] as const) {
    state = aiFloatingReducer(state, {
      type: "ai.conversation_update",
      update: {
        request_id: "request-budget",
        sidecar_sequence: sequence,
        kind: "status",
        text: label,
        code: null,
        attachment: null,
        progress: {
          item_id: "agent-budget",
          kind: "status",
          state: "completed",
          label,
          detail: null,
        },
      },
    });
  }

  assert.equal(state.progressItems.length, 1);
  assert.equal(
    state.progressItems[0]?.label,
    "工具调用 2 / 240，估算输入余量 42,000 tokens",
  );
});
