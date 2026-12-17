import assert from "node:assert/strict";
import test from "node:test";
import type {
  BeichenConversationTerminalDelivery,
  BeichenConversationUpdate,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  type AiFloatingState,
  aiFloatingReducer,
  initialAiFloatingState,
  messageText,
} from "../src/ai/ai-floating-state.js";
import { reduceNativeConversation, selectNativeConversation } from "../src/ai/native-conversation-sessions.js";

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
): AiFloatingState {
  return aiFloatingReducer(state, {
    type: "ai.conversation_update",
    update: value,
  });
}

function startedPair(): AiFloatingState {
  let state = initialAiFloatingState;
  for (const requestId of ["old", "next"])
    state = aiFloatingReducer(state, {
      type: "ai.request_started",
      requestId,
      sessionId: "session",
      text: requestId,
      attachments: [],
    });
  return apply(state, update("next", "started"));
}

function interaction(requestId = "old"): BeichenConversationUpdate {
  return update(requestId, "interaction", {
    interaction: {
      run_id: "old-run",
      interaction_id: "old-confirmation",
      kind: "confirmation",
      prompt: "Confirm the old request only.",
      subject: "Original request",
      metadata: {},
    },
  });
}

function delivery(
  value: BeichenConversationUpdate,
): BeichenConversationTerminalDelivery {
  return {
    delivery_id: value.request_id,
    session_id: "session",
    user_text: value.request_id,
    attachments: [],
    updates: [value],
    created_at_unix_ms: 100,
  };
}

test("late old interaction does not capture the new active composer and remains request-owned", () => {
  let state = apply(startedPair(), interaction());
  assert.equal(state.activeRequestId, "next");
  assert.equal(state.pendingInteraction, null);
  assert.equal(state.statusText, "正在处理");
  assert.equal(state.requestInteractions[0]?.requestId, "old");
  assert.equal(state.requestInteractions[0]?.interaction.runId, "old-run");
  state = apply(state, update("next", "completed"));
  assert.equal(state.pendingInteraction?.interactionId, "old-confirmation");
  assert.equal(state.pendingInteraction?.runId, "old-run");
});

test("terminal replay retains the same old confirmation without changing the active request", () => {
  const live = apply(startedPair(), interaction());
  const replay = aiFloatingReducer(startedPair(), {
    type: "ai.terminal_delivery_received",
    delivery: delivery(interaction()),
  });
  assert.deepEqual(replay.requestInteractions, live.requestInteractions);
  assert.equal(replay.activeRequestId, "next");
  assert.equal(replay.pendingInteraction, null);
  assert.equal(replay.statusText, live.statusText);
});

test("reopening after an approved continuation restores the exact terminal, not the old approval or preview", () => {
  const awaiting = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.terminal_delivery_received", delivery: delivery(interaction()),
  });
  const pending = aiFloatingReducer(awaiting, {
    type: "ai.request_started", requestId: "resume", sessionId: "session", text: "Confirm",
    attachments: [], interactionId: "old-confirmation",
  });
  assert.equal(pending.interactionResponseRequestId, "resume");
  // The renderer misses immediate Started and terminal events while away.
  const away = selectNativeConversation(pending, new Map(), "another-session");
  const final = `F32 渡口92 [[cite:web-source:${"a".repeat(64)}]]`;
  const receipt = { ...delivery(update("resume", "completed")), updates: [
    update("resume", "started"), update("resume", "delta", { sidecar_sequence: 10, text: final }),
    update("resume", "completed"),
  ] };
  const stored = reduceNativeConversation(away.aiFloating, away.aiSessions,
    { type: "ai.terminal_delivery_received", delivery: receipt });
  assert.equal(stored.aiFloating.activeSessionId, "another-session");
  assert.deepEqual(stored.aiFloating.messages, []);
  const opened = selectNativeConversation(stored.aiFloating, stored.aiSessions, "session").aiFloating;
  const replayed = aiFloatingReducer(opened, { type: "ai.terminal_delivery_received", delivery: delivery(interaction()) });
  assert.deepEqual(replayed.requestInteractions, []);
  assert.equal(replayed.pendingInteraction, null);
  assert.equal(replayed.interactionResponseRequestId, null);
  assert.equal(replayed.activeRequestId, null);
  assert.deepEqual(replayed.pendingRequestIds, []);
  const response = replayed.messages.filter((message) => message.requestId === "resume" && message.role === "assistant");
  assert.equal(response.length, 1);
  assert.equal(messageText(response[0]!), final);
  assert.equal(response[0]?.nativePublicBody, true);
});

test("late old failures are visible on their own message without replacing the new request error", () => {
  let state = apply(
    startedPair(),
    update("next", "failed", { code: "beichen.next_failed" }),
  );
  state = apply(state, update("old", "failed", { code: "beichen.old_failed" }));
  assert.equal(state.activeRequestId, null);
  assert.equal(state.errorCode, "beichen.next_failed");
  assert.equal(
    state.messages.find(
      (message) => message.requestId === "old" && message.role === "assistant",
    )?.errorCode,
    "beichen.old_failed",
  );
  assert.equal(
    state.messages.find(
      (message) => message.requestId === "next" && message.role === "assistant",
    )?.errorCode,
    "beichen.next_failed",
  );
});

test("late completed replay cannot clear a newer failed request even when no request is active", () => {
  const failed = apply(
    startedPair(),
    update("next", "failed", { code: "beichen.next_failed" }),
  );
  for (const kind of ["completed", "cancelled"] as const) {
    const live = apply(failed, update("old", kind));
    const replay = aiFloatingReducer(failed, {
      type: "ai.terminal_delivery_received",
      delivery: delivery(update("old", kind)),
    });
    assert.equal(live.errorCode, "beichen.next_failed");
    assert.equal(replay.errorCode, "beichen.next_failed");
    assert.equal(live.statusText, failed.statusText);
    assert.equal(replay.statusText, failed.statusText);
  }
});

test("malformed old interaction fails only its owning request", () => {
  const state = apply(startedPair(), update("old", "interaction"));
  assert.equal(state.activeRequestId, "next");
  assert.equal(state.errorCode, null);
  assert.equal(state.statusText, "正在处理");
  assert.equal(
    state.messages.find((message) => message.id === "old:assistant")?.errorCode,
    "beichen.interaction_payload_invalid",
  );
});

test("original interaction survives resume admission and replay but cannot resurrect after resume starts", () => {
  let state = apply(startedPair(), interaction());
  state = apply(state, update("next", "completed"));
  state = aiFloatingReducer(state, {
    type: "ai.request_started",
    requestId: "resume",
    sessionId: "session",
    text: "Confirm",
    attachments: [],
    interactionId: "old-confirmation",
  });
  assert.equal(state.pendingInteraction?.interactionId, "old-confirmation");
  assert.equal(state.interactionResponseRequestId, "resume");
  state = aiFloatingReducer(state, {
    type: "ai.terminal_delivery_received",
    delivery: delivery(interaction()),
  });
  assert.equal(state.interactionResponseRequestId, "resume");
  state = apply(state, update("resume", "started"));
  assert.equal(state.pendingInteraction, null);
  assert.deepEqual(state.requestInteractions, []);
  state = aiFloatingReducer(state, {
    type: "ai.terminal_delivery_received",
    delivery: delivery(interaction()),
  });
  assert.equal(state.pendingInteraction, null);
  assert.deepEqual(state.requestInteractions, []);
});

test("a rejected resume restores the original interaction instead of silently approving or dropping it", () => {
  let state = apply(startedPair(), interaction());
  state = apply(state, update("next", "completed"));
  state = aiFloatingReducer(state, {
    type: "ai.request_started",
    requestId: "resume",
    sessionId: "session",
    text: "Confirm",
    attachments: [],
    interactionId: "old-confirmation",
  });
  state = aiFloatingReducer(state, {
    type: "ai.request_submit_failed",
    requestId: "resume",
    code: "beichen.queue_full",
  });
  assert.equal(state.pendingInteraction?.runId, "old-run");
  assert.equal(state.pendingInteraction?.interactionId, "old-confirmation");
  assert.equal(state.interactionResponseRequestId, null);
});

test("replayed resume-start evidence clears the original approval even when the live event was missed", () => {
  let state = apply(startedPair(), interaction());
  state = apply(state, update("next", "completed"));
  state = aiFloatingReducer(state, {
    type: "ai.request_started",
    requestId: "resume",
    sessionId: "session",
    text: "Confirm",
    attachments: [],
    interactionId: "old-confirmation",
  });
  state = aiFloatingReducer(state, {
    type: "ai.terminal_delivery_received",
    delivery: {
      ...delivery(update("resume", "completed")),
      updates: [update("resume", "started"), update("resume", "completed")],
    },
  });
  assert.equal(state.pendingInteraction, null);
  assert.equal(state.interactionResponseRequestId, null);
  assert.deepEqual(state.requestInteractions, []);
  state = aiFloatingReducer(state, {
    type: "ai.terminal_delivery_received",
    delivery: delivery(interaction()),
  });
  assert.equal(state.pendingInteraction, null);
  assert.deepEqual(state.requestInteractions, []);
});

test("failed or cancelled resume before start restores the same approval without changing authorization", () => {
  for (const kind of ["failed", "cancelled"] as const) {
    let state = apply(startedPair(), interaction());
    state = apply(state, update("next", "completed"));
    state = aiFloatingReducer(state, {
      type: "ai.request_started",
      requestId: "resume",
      sessionId: "session",
      text: "Confirm",
      attachments: [],
      interactionId: "old-confirmation",
    });
    for (const replay of [false, true]) {
      const restored = replay
        ? aiFloatingReducer(state, {
            type: "ai.terminal_delivery_received",
            delivery: delivery(update("resume", kind)),
          })
        : apply(state, update("resume", kind));
      assert.equal(restored.pendingInteraction?.runId, "old-run");
      assert.equal(
        restored.pendingInteraction?.interactionId,
        "old-confirmation",
      );
      assert.equal(restored.interactionResponseRequestId, null);
    }
  }
});

test("expired old interactions remain readable but do not lock the idle composer or hide the next interaction", () => {
  let state = apply(startedPair(), interaction());
  const old = state.requestInteractions[0];
  assert.ok(old);
  state = {
    ...state,
    requestInteractions: [
      { ...old, interaction: { ...old.interaction, expiresAtUnixMs: 100 } },
    ],
  };
  state = apply(state, update("next", "completed"));
  state = aiFloatingReducer(state, {
    type: "ai.interaction_clock_changed",
    nowUnixMs: 200,
  });
  assert.equal(state.pendingInteraction, null);
  assert.equal(state.requestInteractions[0]?.expired, true);
  assert.equal(
    state.requestInteractions[0]?.interaction.prompt,
    "Confirm the old request only.",
  );
  state = aiFloatingReducer(state, {
    type: "ai.terminal_delivery_received",
    delivery: delivery(
      update("another", "interaction", {
        interaction: {
          run_id: "another-run",
          interaction_id: "another-confirmation",
          kind: "confirmation",
          prompt: "Confirm another request.",
          metadata: {},
        },
      }),
    ),
  });
  assert.equal(state.pendingInteraction?.interactionId, "another-confirmation");
  state = aiFloatingReducer(state, {
    type: "ai.terminal_delivery_received",
    delivery: delivery(interaction()),
  });
  assert.equal(state.pendingInteraction?.interactionId, "another-confirmation");
  assert.equal(state.requestInteractions.length, 2);
});

test("independent attachment errors stay foreground-visible across old and current request terminals", () => {
  let state = aiFloatingReducer(startedPair(), {
    type: "ai.attachment_save_failed",
    code: "beichen.attachment_save_failed",
  });
  assert.equal(state.errorRequestId, null);
  state = apply(state, update("old", "completed"));
  assert.equal(state.errorCode, "beichen.attachment_save_failed");
  state = apply(state, update("next", "completed"));
  assert.equal(state.errorCode, "beichen.attachment_save_failed");
});
