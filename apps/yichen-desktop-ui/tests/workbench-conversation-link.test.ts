import assert from "node:assert/strict";
import test from "node:test";
import { parseWorkbenchConversationLink, workbenchConversationLink } from "../src/platform/workbench-conversation-link.js";
import { conversationTextLinks } from "../src/ai/conversation-targets.js";
import type { InteractiveSession } from "../src/platform/interactive-conversation-runtime.js";

const workspace = "本机/我的 工作区";
const project = "1".repeat(32), conversation = "2".repeat(32), agent = "3".repeat(32);
const session = { project_id: project, session: { conversation_id: conversation, source_workspace_id: workspace } } as InteractiveSession;

test("internal reference has separate workspace, project, conversation and agent identities", () => {
  const url = workbenchConversationLink(session, agent);
  assert.deepEqual(parseWorkbenchConversationLink(url), { workspace, project, conversation, agent });
  for (const text of [url + "&extra=1", url + "#suffix", url.replace("agent_uid=", "agent="),
    url.replace(encodeURIComponent(workspace), "%00"), url.replace(encodeURIComponent(workspace), "%FF")]) {
    assert.equal(parseWorkbenchConversationLink(text), null);
    assert.equal(conversationTextLinks(text).length, 0);
  }
  const links = conversationTextLinks("请联系 " + url + "，或者[同一对话](" + url + ")。");
  assert.deepEqual(links.map(link => link.conversation), Array(2).fill({ workspace, project, conversation, agent }));
});
