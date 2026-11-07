import assert from "node:assert/strict";
import test from "node:test";
import { validateAuthenticatedConversationMember } from "./mainline-existing-host-two-client.mjs";

test("conversation IDs match control member aliases, not owner business accounts, without widening roles", () => {
  const control = { members: [
    { member_id: "b459e82f8f14c5365f525ee954b7f1ff", business_account_id: "297bc3bbbcc620fbbd2dfa1f94efeed67a75f1180c73ee662e0776ec878a6c991",
      role: "owner", primary_role_id: "core_administrator", status: "active" },
    { member_id: "09634860cb638cd8274cf950e0f2c9c5", business_account_id: "09634860cb638cd8274cf950e0f2c9c5",
      role: "member", primary_role_id: "member", status: "active" },
  ] };
  for (const [index, localHost] of [[0, true], [1, false]]) {
    const endpoint = { memberId: control.members[index].member_id, localHost };
    const self = { member_id: endpoint.memberId, is_self: true, role_id: control.members[index].primary_role_id };
    assert.equal(validateAuthenticatedConversationMember(control, endpoint, self).member_id, endpoint.memberId);
    for (const change of [
      (c, e, s) => { c.members[index].status = "disabled"; },
      (c, e, s) => { c.members[index].role = localHost ? "member" : "administrator"; },
      (c, e, s) => { c.members[index].primary_role_id = "other"; },
      (c, e, s) => { c.members[index].member_id = "0".repeat(32); },
      (c, e, s) => { c.members.push({ ...c.members[index] }); },
      (c, e, s) => { s.member_id = "1".repeat(32); },
      (c, e, s) => { s.is_self = false; },
    ]) {
      const c = structuredClone(control), e = { ...endpoint }, s = { ...self };
      change(c, e, s);
      assert.throws(() => validateAuthenticatedConversationMember(c, e, s));
    }
  }
  const owner = control.members[0];
  assert.throws(() => validateAuthenticatedConversationMember(control,
    { memberId: owner.business_account_id, localHost: true },
    { member_id: owner.business_account_id, is_self: true, role_id: "core_administrator" }));
});
