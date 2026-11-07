import assert from "node:assert/strict";
import test from "node:test";
import { classifyExpectedLocalGroupRefusal } from "../../.validation/final-winwin-acceptance-20261031-a03/staged-current-session.mjs";

test("only the two source-proven local group permission rejections have no-commit proof, without fabricated envelope binding", () => {
  const row = { command: "server.local_capability.invoke", outcome: "rejected", stage: "submitted", code: "remote.capability_forbidden",
    command_id: "upgrade-3af6ff2da937854d", trace_id: "ab28fe86630f440bcfbc3ee81c2cce7a" };
  const fact = { content_id: "server.conversation", action: "conversation.group_dissolve", mutation_id: "632c11cfbd82a85a459f8cf416332423", dispatched: true };
  const host = "b459e82f8f14c5365f525ee954b7f1ff", guest = "09634860cb638cd8274cf950e0f2c9c5";
  const target = { thread_id: "591b4033e5bcbe06d5e60827aa2982fc", kind: "group", creator_member_id: guest };
  assert.equal(classifyExpectedLocalGroupRefusal(row, fact, target, host, guest).command_binding_valid, false);
  assert.equal(classifyExpectedLocalGroupRefusal(row, { ...fact, action: "conversation.group_manage_dissolve" },
    { thread_id: target.thread_id, kind: "public_room" }, host, guest).response_envelope_present, false);
  for (const change of [
    (r, f, t) => { r.outcome = "unknown"; }, (r, f, t) => { r.outcome = "failed"; },
    (r, f, t) => { r.stage = "timed_out_unknown"; }, (r, f, t) => { r.code = "remote.response_unavailable"; },
    (r, f, t) => { r.command = "workspace.remote_capability.invoke"; }, (r, f, t) => { r.trace_id = "bad"; },
    (r, f, t) => { r.late_result = {}; }, (r, f, t) => { f.dispatched = false; },
    (r, f, t) => { f.action = "conversation.message_send"; }, (r, f, t) => { t.creator_member_id = host; },
    (r, f, t) => { t.kind = "direct"; }, (r, f, t) => { f.action = "conversation.group_manage_dissolve"; },
  ]) {
    const r = { ...row }, f = { ...fact }, t = { ...target }; change(r, f, t);
    assert.throws(() => classifyExpectedLocalGroupRefusal(r, f, t, host, guest));
  }
});
