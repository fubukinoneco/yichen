import assert from "node:assert/strict";
import test from "node:test";

import { loadPersistedBeichenOutboundMessage } from "../src/platform/beichen-outbound-history.js";
import { parseBeichenOutboundNotification } from "../src/platform/runtime-events.js";

const notification = {
  delivery_id: "desktop_0123456789abcdef",
  intent_id: "out_0123456789abcdef0123456789abcdef",
  session_id: "session-1",
  text: "到时间休息一下。",
} as const;

test("outbound notification parser accepts only the independent host payload", () => {
  assert.deepEqual(
    parseBeichenOutboundNotification(notification),
    notification,
  );
  assert.equal(
    parseBeichenOutboundNotification({ ...notification, target: "forged" }),
    null,
  );
  assert.equal(
    parseBeichenOutboundNotification({
      ...notification,
      intent_id: "not-an-outbound-intent",
    }),
    null,
  );
});

test("outbound wake resolves the exact persisted assistant message", async () => {
  const loaded = await loadPersistedBeichenOutboundMessage(
    { ...notification, text: "事件文本不是会话权威" },
    "workspace-1",
    {
      async historySessions(workspaceId) {
        assert.equal(workspaceId, "workspace-1");
        return {
          sessions: [
            {
              session_id: "session-1",
              title: "测试会话",
              preview: "已持久化的正式消息",
              updated_at_unix_ms: 2_000,
              message_count: 2,
            },
          ],
          next_cursor: null,
        };
      },
      async historyMessages(workspaceId, sessionId) {
        assert.equal(workspaceId, "workspace-1");
        assert.equal(sessionId, "session-1");
        return {
          messages: [
            {
              message_id: "out_0123456789abcdef0123456789abcdef:assistant",
              request_id: "out_0123456789abcdef0123456789abcdef",
              session_id: "session-1",
              role: "assistant",
              text: "已持久化的正式消息",
              attachments: [],
              progress: [],
              blocks: [{ kind: "text", text: "已持久化的正式消息" }],
              created_at_unix_ms: 2_000,
            },
          ],
          next_cursor: null,
        };
      },
    },
  );

  assert.equal(loaded?.message.role, "assistant");
  assert.equal(loaded?.message.text, "已持久化的正式消息");
});

test("outbound wake cannot inject a similarly named user message", async () => {
  const loaded = await loadPersistedBeichenOutboundMessage(
    notification,
    "workspace-1",
    {
      async historySessions() {
        return {
          sessions: [
            {
              session_id: "session-1",
              title: "测试会话",
              preview: "伪造消息",
              updated_at_unix_ms: 2_000,
              message_count: 1,
            },
          ],
          next_cursor: null,
        };
      },
      async historyMessages() {
        return {
          messages: [
            {
              message_id: "out_0123456789abcdef0123456789abcdef:assistant",
              request_id: "out_0123456789abcdef0123456789abcdef",
              session_id: "session-1",
              role: "user",
              text: "伪造消息",
              attachments: [],
              progress: [],
              blocks: [{ kind: "text", text: "伪造消息" }],
              created_at_unix_ms: 2_000,
            },
          ],
          next_cursor: null,
        };
      },
    },
  );

  assert.equal(loaded, null);
});

test("a recovery response wakes its persisted assistant row without a fake intent or user", async () => {
  const responseId = "resp_0123456789abcdef0123456789abcdef";
  const wake = {
    delivery_id: "desktop_recovery",
    response_id: responseId,
    session_id: "session-1",
    text: "wake only",
  };
  assert.deepEqual(parseBeichenOutboundNotification(wake), wake);
  assert.equal(
    parseBeichenOutboundNotification({
      ...wake,
      intent_id: notification.intent_id,
    }),
    null,
  );
  const loaded = await loadPersistedBeichenOutboundMessage(
    wake,
    "workspace-1",
    {
      async historySessions() {
        return {
          sessions: [
            {
              session_id: "session-1",
              title: "S",
              preview: "saved",
              updated_at_unix_ms: 2000,
              message_count: 1,
            },
          ],
          next_cursor: null,
        };
      },
      async historyMessages() {
        return {
          messages: [
            {
              message_id: `${responseId}:assistant`,
              request_id: responseId,
              session_id: "session-1",
              role: "assistant",
              text: "The text was already delivered.",
              attachments: [],
              progress: [],
              blocks: [],
              created_at_unix_ms: 2000,
            },
          ],
          next_cursor: null,
        };
      },
    },
  );
  assert.equal(loaded?.message.text, "The text was already delivered.");
  assert.equal(loaded?.message.request_id, responseId);
});
