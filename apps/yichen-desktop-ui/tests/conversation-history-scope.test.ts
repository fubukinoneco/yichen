import assert from "node:assert/strict";
import test from "node:test";

import {
  DESKTOP_CONVERSATION_SESSION_ID,
  desktopConversationHistoryScope,
} from "../src/ai/conversation-history-scope.js";

test("desktop history is continuous across personal workspaces for one person", () => {
  assert.equal(
    desktopConversationHistoryScope("person-01", "workspace-01"),
    desktopConversationHistoryScope("person-01", "workspace-02"),
  );
  assert.equal(DESKTOP_CONVERSATION_SESSION_ID, "desktop-conversation");
});

test("desktop history remains isolated by person and needs an active workspace", () => {
  assert.notEqual(
    desktopConversationHistoryScope("person-01", "workspace-01"),
    desktopConversationHistoryScope("person-02", "workspace-01"),
  );
  assert.equal(desktopConversationHistoryScope("person-01", null), null);
});
