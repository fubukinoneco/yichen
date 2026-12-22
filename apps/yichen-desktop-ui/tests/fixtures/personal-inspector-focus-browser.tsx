import { createRoot } from "react-dom/client";
import { useState } from "react";
import { PersonalConversationSurface } from "../../src/modules/conversation/personal-conversation.js";
import { createSessionMutationLedger, UnifiedConversation, type UnifiedConversationSource } from "../../src/modules/conversation/unified-conversation.js";
import type { PersonalConversationAuthor, PersonalConversationRuntimePort } from "../../src/platform/personal-conversation-runtime.js";
import type { ConversationSessionSummary } from "../../src/platform/conversation-session-runtime.js";
import "../../src/design/tokens.css";
import "../../src/styles.css";
import "../../src/modules/conversation/conversation-surface.css";

const fixtureMode = new URLSearchParams(location.search).get("case");
const workspace = "a".repeat(32);
const localWorkspace = fixtureMode === "trusted" ? undefined : fixtureMode === "foreign" ? "f".repeat(32) : workspace;
const personalSource = fixtureMode !== "native";
const actor: PersonalConversationAuthor = { actor_id: "1".repeat(64), actor_kind: "human", display_name: "合成作者",
  source_device_id: "2".repeat(32), source_workspace_id: workspace, avatar_data_url: null };
const peer = { ...actor, actor_id: "3".repeat(64), actor_kind: "ai",
  display_name: "合成会话联系人" } satisfies PersonalConversationAuthor;
const conversationId = "b".repeat(32);
const timestamp = 1_800_000_000_000;
const summary: ConversationSessionSummary = {
  session: { authority: personalSource ? "personal" : "native", source_workspace_id: workspace, conversation_id: conversationId },
  target: personalSource ? { kind: "actor", actor_id: peer.actor_id } : { kind: "beichen" },
  title: "离线个人会话", state: "open", revision: 1, created_at_unix_ms: timestamp, updated_at_unix_ms: timestamp,
  capabilities: { send: true, rename: false, close: false },
};
const attempts: string[] = [];
Object.assign(window, { inspectorFocusFixture: { attempts } });
const forbid = (operation: string) => async (): Promise<never> => {
  attempts.push(operation);
  throw new Error(`Unexpected fixture operation: ${operation}`);
};
const runtime: PersonalConversationRuntimePort = {
  async context() { return { workspace_id: workspace, binding_fence: "local-fixture", native_author: actor, can_manage_groups: false }; },
  async author() { return actor; },
  async directory() { return { public_conversation_id: "c".repeat(32), directory_revision: "fixture", next_cursor: null,
    contacts: [{ ...peer, profile_revision: "fixture", conversation_id: conversationId }] }; },
  async history() { return { messages: [{ message_id: "d".repeat(32), conversation_id: conversationId, body: "仅用于布局验收的合成消息",
    created_at_ms: timestamp, author: peer }], next_cursor: null }; },
  async profile() { return { ...peer, revision: "fixture" }; },
  async pending() { return []; },
  async receipt(_, mutationId) { return { status: "not_found", mutation_id: mutationId }; },
  publish: forbid("publish"),
  async participants() { return { participants: [], directory_revision: "fixture", next_cursor: null }; },
  async groups() { return { groups: [], directory_revision: "fixture", next_cursor: null }; },
  groupMembers: forbid("group members"),
  createGroup: forbid("create group"),
  dissolveGroup: forbid("dissolve group"),
  groupReceipt: forbid("group receipt"),
  manageGroups: forbid("manage groups"),
  manageDissolveGroup: forbid("manage dissolve group"),
  async pendingGroups() { return []; },
};
const sources: readonly UnifiedConversationSource[] = [{ id: "fixture-source", authority: summary.session.authority,
  workspaceId: workspace, label: "合成来源", targets: [{ target: summary.target, name: peer.display_name }],
  port: { async list({ state }) { return { sessions: state === "open" ? [summary] : [], next_cursor: null }; },
    mutate: forbid("mutate session") },
}];
const ledger = createSessionMutationLedger();

function Fixture() {
  const [selected, setSelected] = useState<typeof summary.session | null>(summary.session);
  return <UnifiedConversation active fullPage sources={sources} selected={selected} onSelect={setSelected}
    localPersonalWorkspaceId={localWorkspace} mutationLedger={ledger}
    renderSession={(managedSession, active) => personalSource ? <PersonalConversationSurface
      managedSession={managedSession} active={active} localHost={localWorkspace === workspace}
      workspaceId={workspace} workspaceName="离线个人工作区" runtime={runtime} /> : <p>不挂本机北辰宿主</p>} />;
}

createRoot(document.getElementById("root")!).render(<Fixture />);
