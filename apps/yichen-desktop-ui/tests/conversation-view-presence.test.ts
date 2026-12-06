import assert from "node:assert/strict";
import test from "node:test";
import type { ServerConversationMember } from "../../../.tmp/yichen-contracts/index.js";
import { conversationPresenceLabel } from "../src/modules/conversation/conversation-surface.js";

test("conversation view presence never claims workspace disconnection", () => {
  const member: ServerConversationMember = {
    member_id: "1".repeat(32),
    display_name: "Member",
    role_id: "member",
    role_label: "Member",
    is_self: false,
    presence: null,
  };
  assert.equal(conversationPresenceLabel(member), "暂无状态");
  member.presence = {
    state: "available",
    status_text: "",
    pixel_room: null,
    updated_at_unix_ms: 1_000,
    expires_at_unix_ms: 61_000,
  };
  assert.equal(conversationPresenceLabel(member), "对话活跃");
  member.presence.status_text = "正在处理消息";
  assert.equal(conversationPresenceLabel(member), "正在处理消息");
});
