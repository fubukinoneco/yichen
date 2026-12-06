import assert from "node:assert/strict";
import test from "node:test";
import type { BeichenConversationTerminalDelivery, BeichenConversationUpdate } from "../../../.tmp/yichen-contracts/index.js";
import { aiFloatingReducer, initialAiFloatingState, type AiFloatingState, type AiConversationMessage } from "../src/ai/ai-floating-state.js";

const update = (kind: BeichenConversationUpdate["kind"], fields: Partial<BeichenConversationUpdate> = {}): BeichenConversationUpdate => ({
  request_id: "question", sidecar_sequence: null, kind, text: null, code: null, attachment: null, progress: null, ...fields,
});
const apply = (state: AiFloatingState, value: BeichenConversationUpdate) => aiFloatingReducer(state, { type: "ai.conversation_update", update: value });
const start = (state = initialAiFloatingState) => aiFloatingReducer(state, { type: "ai.request_started", requestId: "question", sessionId: "session", text: "开始", attachments: [] });
const body = (messages: readonly AiConversationMessage[]) => messages.filter(message => message.role === "assistant" && message.requestId === "question")
  .flatMap(message => message.blocks.flatMap(block => block.kind === "text" ? [block.text] : [])).join("");
const question = (confirmation = false) => update("interaction", { interaction: {
  run_id: "run", interaction_id: "ask", kind: confirmation ? "confirmation" : "input", prompt: "请指定目标文件", ...(confirmation ? { subject: "修改审批" } : {}), metadata: {},
} });
const delivery = (updates: BeichenConversationUpdate[]): BeichenConversationTerminalDelivery => ({
  delivery_id: "question", session_id: "session", user_text: "开始", attachments: [], updates, created_at_unix_ms: 100,
});

for (const confirmation of [false, true]) test(`an ${confirmation ? "approval" : "input"} question is ordinary assistant text, survives an answer and cannot be duplicated or reactivated by replay`, () => {
  let state = apply(start(), question(confirmation));
  const expected = `${confirmation ? "修改审批\n\n" : ""}请指定目标文件`;
  assert.equal(body(state.messages), expected);
  const original = state.messages.find(message => message.role === "assistant")!;
  state = aiFloatingReducer(state, { type: "ai.request_started", requestId: "answer", sessionId: "session", text: "报告.txt", attachments: [], interactionId: "ask" });
  state = apply(state, update("started", { request_id: "answer" }));
  state = apply(state, update("completed", { request_id: "answer" }));
  assert.equal(state.pendingInteraction, null);
  assert.equal(state.requestInteractions.length, 0);
  assert.equal(body(state.messages), expected);
  assert.deepEqual(state.messages.find(message => message.id === original.id), original);
  assert.equal(state.messages.find(message => message.id === "answer:user")?.role, "user");
  const replay = { type: "ai.terminal_delivery_received" as const, delivery: delivery([question(confirmation)]) };
  state = aiFloatingReducer(state, replay);
  state = aiFloatingReducer(state, replay);
  assert.equal(body(state.messages), expected);
  assert.equal(state.pendingInteraction, null);
  assert.equal(state.requestInteractions.length, 0);
  state = aiFloatingReducer(state, { type: "ai.history_messages_synced", sessionId: "session", messages: [{ ...original, blocks: [] }] });
  assert.equal(body(state.messages), expected, "an older history projection cannot erase a live question");
});

test("history-only replay preserves ordered text, tool progress, attachment and question without adding a duplicate tail", () => {
  const updates = [update("delta", { text: "先核对上下文" }), update("status", { progress: { item_id: "tool", kind: "tool_result", state: "completed", label: "已读取目标", detail: null } }),
    update("attachment", { attachment: { attachment_id: "asset", transfer_id: "asset", display_name: "image.png", media_kind: "image", mime_type: "image/png", size_bytes: 1, temporary: false, capabilities: ["preview"] } }), question(true)];
  const live = updates.reduce(apply, start());
  const initial = aiFloatingReducer(initialAiFloatingState, { type: "ai.history_session_opened", sessionId: "session" });
  const restored = aiFloatingReducer(initial, { type: "ai.history_messages_loaded", sessionId: "session", messages: live.messages, nextCursor: null, prepend: false });
  const replayed = aiFloatingReducer(restored, { type: "ai.terminal_delivery_received", delivery: delivery(updates) });
  assert.deepEqual(replayed.messages, live.messages);
  assert.equal(body(replayed.messages), "先核对上下文\n\n修改审批\n\n请指定目标文件");
  assert.equal(replayed.messages.filter(message => message.role === "assistant").flatMap(message => message.blocks).filter(block => block.kind === "attachment").length, 1);
});

test("interaction text deduplication is request-bound, not a guess based on another exchange", () => {
  const previous = apply(start(), question());
  const next = aiFloatingReducer(previous, { type: "ai.request_started", requestId: "second", sessionId: "session", text: "另一项请求", attachments: [] });
  const state = apply(next, update("interaction", { ...question(), request_id: "second", interaction: { ...question().interaction!, run_id: "second-run", interaction_id: "second-ask" } }));
  assert.equal(state.messages.filter(message => message.role === "assistant").length, 2);
  assert.equal(state.messages.filter(message => message.role === "assistant").flatMap(message => message.blocks).filter(block => block.kind === "text" && block.text === "请指定目标文件").length, 2);
});
