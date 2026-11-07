import assert from "node:assert/strict";
import test from "node:test";
import { validateReverseSend, findExactReverseMessage } from "../../.validation/final-winwin-reverse-text-20261031-a01/runner.mjs";

test("reverse direct text binds the actual ordinary peer, thread, message ID, original owner author and exact body", () => {
  const intent = { body_text: "WINWIN_REVERSE_HUMAN_FIXTURE" };
  const sent = { thread: { thread_id: "a".repeat(32), kind: "direct", peer_member_id: "09634860cb638cd8274cf950e0f2c9c5" },
    message: { thread_id: "a".repeat(32), message_id: "b".repeat(32), author_member_id: "b459e82f8f14c5365f525ee954b7f1ff", body_text: intent.body_text } };
  assert.equal(validateReverseSend(sent, intent), sent);
  assert.equal(findExactReverseMessage([sent.message], sent), sent.message);
  assert.equal(findExactReverseMessage([], sent), null);
  for (const change of [
    (r) => { r.thread.kind = "group"; }, (r) => { r.thread.peer_member_id = "0".repeat(32); },
    (r) => { r.message.message_id = "bad"; }, (r) => { r.message.thread_id = "c".repeat(32); },
    (r) => { r.message.author_member_id = "0".repeat(32); }, (r) => { r.message.body_text += "other"; },
  ]) { const result = structuredClone(sent); change(result); assert.throws(() => validateReverseSend(result, intent)); }
  for (const change of [
    (m) => { m.thread_id = "c".repeat(32); }, (m) => { m.author_member_id = "0".repeat(32); }, (m) => { m.body_text += "other"; },
  ]) { const message = { ...sent.message }; change(message); assert.throws(() => findExactReverseMessage([message], sent)); }
  assert.throws(() => findExactReverseMessage([sent.message, sent.message], sent));
});
