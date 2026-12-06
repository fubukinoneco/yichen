import assert from "node:assert/strict";
import test from "node:test";
import type { BeichenConversationUpdate } from "../../../.tmp/yichen-contracts/index.js";
import { initialAiFloatingState } from "../src/ai/ai-floating-state.js";
import { reduceNativeConversation, selectNativeConversation } from "../src/ai/native-conversation-sessions.js";

function update(requestId: string, kind: BeichenConversationUpdate["kind"], text: string | null = null): BeichenConversationUpdate {
  return { request_id: requestId, sidecar_sequence: kind === "delta" ? 1 : null, kind, text, code: null, attachment: null, progress: null };
}

test("switching a native view preserves the original draft and settles an inactive request before ACK", () => {
  let value = selectNativeConversation(initialAiFloatingState, new Map(), "first");
  value = reduceNativeConversation(value.aiFloating, value.aiSessions, { type: "ai.request_started", sessionId: "first", requestId: "req-a", text: "question A", attachments: [] });
  value = reduceNativeConversation(value.aiFloating, value.aiSessions, { type: "ai.draft_changed", value: "draft A" });
  value = selectNativeConversation(value.aiFloating, value.aiSessions, "second");
  value = reduceNativeConversation(value.aiFloating, value.aiSessions, { type: "ai.draft_changed", value: "draft B" });
  value = reduceNativeConversation(value.aiFloating, value.aiSessions, { type: "ai.conversation_update", update: update("req-a", "started") });
  assert.equal(value.aiFloating.activeRequestId, null);
  assert.equal(value.aiSessions.get("first")?.activeRequestId, "req-a");
  value = reduceNativeConversation(value.aiFloating, value.aiSessions, {
    type: "ai.terminal_delivery_received", delivery: { delivery_id: "req-a", session_id: "first", user_text: "question A", attachments: [],
      created_at_unix_ms: 1, updates: [update("req-a", "delta", "answer A"), update("req-a", "completed")] },
  });
  assert.equal(value.aiFloating.activeSessionId, "second");
  assert.equal(value.aiFloating.draft, "draft B");
  assert.deepEqual(value.aiFloating.messages, []);
  assert.deepEqual(value.aiFloating.terminalDeliveryAckIds, ["req-a"]);
  value = selectNativeConversation(value.aiFloating, value.aiSessions, "first");
  assert.equal(value.aiFloating.draft, "draft A");
  assert.deepEqual(value.aiFloating.pendingRequestIds, []);
  assert(value.aiFloating.messages.some((message) => message.blocks.some((block) => block.kind === "text" && block.text === "answer A")));
});

test("a staged attachment callback stays with the original composer and no unknown update selects a session", () => {
  let value = selectNativeConversation(initialAiFloatingState, new Map(), "first");
  value = reduceNativeConversation(value.aiFloating, value.aiSessions, { type: "ai.attachments_staging_started" });
  value = selectNativeConversation(value.aiFloating, value.aiSessions, "second");
  value = reduceNativeConversation(value.aiFloating, value.aiSessions, { type: "ai.attachments_stage_failed", code: "beichen.attachment_stage_failed" }, "first");
  assert.equal(value.aiFloating.errorCode, null);
  assert.equal(value.aiSessions.get("first")?.errorCode, "beichen.attachment_stage_failed");
  const before = value.aiFloating;
  value = reduceNativeConversation(value.aiFloating, value.aiSessions, { type: "ai.conversation_update", update: update("unknown", "started") });
  assert.equal(value.aiFloating, before);
});
