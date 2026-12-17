import assert from "node:assert/strict";
import test from "node:test";
import { parseWorkbenchConversationLink, workbenchConversationId, WORKBENCH_LINK_LIMIT } from "../src/platform/workbench-conversation-link.js";
import { conversationTextLinks } from "../src/ai/conversation-targets.js";
import { createInteractiveConversationRuntime, type InteractiveSession } from "../src/platform/interactive-conversation-runtime.js";

const workspace = "本机/我的 工作区";
const project = "1".repeat(32), conversation = "2".repeat(32), agent = "3".repeat(32);
const legacy = `yichen://workbench/${encodeURIComponent(workspace)}/${project}/${conversation}?agent_uid=${agent}`;
const legacyTarget = { workspace, project, conversation, agent };
const shortId = Buffer.from(conversation, "hex").toString("base64url");
const short = `yichen://wb/${shortId}.${"A".repeat(16)}`;

test("legacy links retain the exact scope; short links preserve all 128 ID bits", () => {
  assert.deepEqual(parseWorkbenchConversationLink(legacy), legacyTarget);
  assert.equal(short.length, 51);
  assert.equal(workbenchConversationId(shortId), conversation);
  assert.equal(workbenchConversationId(shortId.slice(0, -1) + "B"), null);
  assert.deepEqual(parseWorkbenchConversationLink(short), { shortId, conversation });
  const samePrefixDifferentTail = conversation.slice(0, -1) + "3";
  assert.equal(workbenchConversationId(Buffer.from(samePrefixDifferentTail, "hex").toString("base64url")), samePrefixDifferentTail);
  for (const text of [legacy + "&extra=1", legacy + "#suffix", legacy.replace("agent_uid=", "agent="),
    legacy.replace(encodeURIComponent(workspace), "%00"), legacy.replace(encodeURIComponent(workspace), "%FF"),
    short + "#suffix", short.replace(shortId, shortId.slice(0, -1) + "B")]) {
    assert.equal(parseWorkbenchConversationLink(text), null);
    assert.equal(conversationTextLinks(text)[0]?.conversationProblem, "invalid");
  }
  assert.equal(parseWorkbenchConversationLink(short + "\n"), null);
  const links = conversationTextLinks("请联系 " + legacy + "，或者[同一对话](" + short + ")。");
  assert.deepEqual(links.map(link => link.conversation), [legacyTarget, { shortId, conversation }]);
});

test("an oversized address is represented as a local problem, with no raw value to open", () => {
  const oversized = "yichen://wb/" + "A".repeat(WORKBENCH_LINK_LIMIT * 48);
  assert.equal(parseWorkbenchConversationLink(oversized), null);
  const [first, next] = conversationTextLinks(`${oversized} ${short}`);
  assert.equal(first?.conversationProblem, "too_long");
  assert.equal(first?.url, "");
  assert.equal(first?.end, oversized.length);
  assert.equal(next?.conversation?.conversation, conversation);
});

test("the client resolves one exact owner target and rejects an unrelated receipt", async () => {
  const session: InteractiveSession = { project_id: project, logical_project: false, owner_epoch: 5, permission_mode: "user_approval",
    title: "验证", state: "open", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1,
    session: { authority: "workbench", source_workspace_id: workspace, conversation_id: conversation }, target: { kind: "workbench" },
    capabilities: { rename: false, close: false, send: false } };
  const calls: unknown[] = [];
  let response: unknown = { link: short };
  const runtime = createInteractiveConversationRuntime(async (native, protocol, body) => {
    calls.push({ native, protocol, body });
    return response;
  }, { nativeSessionLinks: true });
  assert.deepEqual(await runtime.copySessionLink!(session), { link: short, shortId });
  assert.deepEqual(calls, [{ native: "conversation_framework_session_link_copy", protocol: "conversation.framework.session.link.copy",
    body: { project_id: project, conversation_id: conversation, owner_epoch: 5 } }]);
  await assert.rejects(runtime.resolveSessionLink!(legacy, "unrelated workspace"));
  await assert.rejects(runtime.resolveSessionLink!(short + "A".repeat(WORKBENCH_LINK_LIMIT), workspace));
  assert.equal(calls.length, 1);
  response = { session };
  assert.deepEqual(await runtime.resolveSessionLink!(short, workspace), session);
  assert.deepEqual(calls[1], { native: "conversation_framework_session_link_resolve", protocol: "conversation.framework.session.link.resolve", body: { link: short } });
  response = { session: { ...session, session: { ...session.session, source_workspace_id: "unrelated workspace" } } };
  await assert.rejects(runtime.resolveSessionLink!(short, workspace));
  response = { session: { ...session, session: { ...session.session, conversation_id: "9".repeat(32) } } };
  await assert.rejects(runtime.resolveSessionLink!(short, workspace));
  response = { session: { ...session, project_id: "9".repeat(32) } };
  await assert.rejects(runtime.resolveSessionLink!(legacy, workspace));
});
