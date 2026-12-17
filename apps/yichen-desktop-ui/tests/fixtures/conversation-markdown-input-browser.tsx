import { useReducer, useState } from "react";
import { createRoot } from "react-dom/client";
import type { ActivityContextEnvelope, ServerConversationMember, ServerConversationThreadSummary, WorkspacePageDeclaration,
  WorkspaceRemoteCapabilityInvokeRequest } from "../../../../.tmp/yichen-contracts/index.js";
import { aiFloatingReducer, initialAiFloatingState } from "../../src/ai/ai-floating-state.js";
import { ConversationSurface } from "../../src/modules/conversation/conversation-surface.js";
import { InteractiveConversationComposer } from "../../src/modules/conversation/interactive-conversation-composer.js";
import { PersonalConversationSurface } from "../../src/modules/conversation/personal-conversation.js";
import { RemoteBeichenConversation } from "../../src/modules/conversation/remote-beichen-conversation.js";
import { createAuthenticatedServerRuntimeBundle } from "../../src/platform/authenticated-server-runtime-bundle.js";
import type { FrameworkMessage } from "../../src/platform/framework-conversation-runtime.js";
import type { PersonalConversationAuthor, PersonalConversationMessage, PersonalConversationRuntimePort } from "../../src/platform/personal-conversation-runtime.js";
import type { ServerConversationHistoryMessage, ServerConversationRuntimePort } from "../../src/platform/server-conversation-runtime.js";
import { AiConversationSurface } from "../../src/ui/ai-floating-layer.js";
import "../../src/design/tokens.css";
import "../../src/styles.css";

const workspaceId = "a".repeat(32);
const publicId = "b".repeat(32);
const groupId = "c".repeat(32);
const directId = "d".repeat(32);
const time = 1_800_000_000_000;
const sends: { host: string; target: string; text: string; key: string | undefined }[] = [];
const personalSends: { body: string; replyId: string | null; mutationId: string }[] = [];
const serverRows: ServerConversationHistoryMessage[] = [];
const frameworkRows: FrameworkMessage[] = [];
const actor: PersonalConversationAuthor = { actor_id: "1".repeat(64), actor_kind: "human", display_name: "设备本人",
  source_workspace_id: workspaceId, source_device_id: "2".repeat(32), avatar_data_url: null };
const bot: PersonalConversationAuthor = { ...actor, actor_id: "9".repeat(32), actor_kind: "ai", display_name: "同源设备北辰" };
const originalId = "3".repeat(32);
const responseId = "8".repeat(32);
const [head, tail] = ["开头 **权", "威分段** 结束"].map((body, response_ordinal): PersonalConversationMessage => ({
  message_id: response_ordinal === 0 ? originalId : "4".repeat(32), conversation_id: publicId, author: bot,
  body, created_at_ms: time, response_id: responseId, response_ordinal, response_segment_count: 2, response_delivery_status: "delivered",
})) as [PersonalConversationMessage, PersonalConversationMessage];
const personalRows: PersonalConversationMessage[] = [];
const messageId = () => sends.length.toString(16).padStart(32, "0");
const unsupported = async (): Promise<never> => { throw new Error("Unexpected fixture operation"); };
const personal: PersonalConversationRuntimePort = {
  async context() { return { workspace_id: workspaceId, binding_fence: "fixture", native_author: actor, can_manage_groups: false }; },
  async author() { return actor; },
  async directory() { return { public_conversation_id: publicId, directory_revision: "1", contacts: [], next_cursor: null }; },
  async history(_workspace, conversationId) {
    return { messages: personalRows.filter((row) => row.conversation_id === conversationId), next_cursor: null };
  },
  async presentationCapabilities() { return { version: 1, reply_to_message_id: true, message_parts: true }; },
  async presentationHistory(_workspace, conversationId, cursor) {
    if (conversationId !== publicId) return { messages: personalRows.filter((row) => row.conversation_id === conversationId), next_cursor: null };
    return cursor === "reply-head" ? { messages: [head], next_cursor: null } : {
      messages: [tail, ...personalRows.filter((row) => row.conversation_id === conversationId)], next_cursor: "reply-head",
    };
  },
  profile: unsupported,
  async pending() { return []; },
  async receipt(_, mutationId) { return { status: "not_found", mutation_id: mutationId }; },
  async publish(_, input) {
    sends.push({ host: "personal", target: input.conversation_id, text: input.body, key: input.mutation_id });
    personalSends.push({ body: input.body, replyId: input.reply_to_message_id ?? null, mutationId: input.mutation_id });
    const message = { ...input, message_id: messageId(), author: actor, created_at_ms: time + sends.length };
    personalRows.push(message);
    return { message, status: "published", mutation_id: input.mutation_id };
  },
  async participants() { return { participants: [], directory_revision: "1", next_cursor: null }; },
  async groups() { return { groups: [{ conversation_id: groupId, display_name: "个人示例群", creator: actor,
    member_count: 2, created_at_ms: time }], directory_revision: "1", next_cursor: null }; },
  groupMembers: unsupported,
  createGroup: unsupported,
  dissolveGroup: unsupported,
  groupReceipt: unsupported,
  manageGroups: unsupported,
  manageDissolveGroup: unsupported,
  async pendingGroups() { return []; },
};

const selfId = "3".repeat(32);
const peerId = "4".repeat(32);
const members: ServerConversationMember[] = [
  { member_id: selfId, display_name: "服务器本人", role_id: "member", role_label: "成员", is_self: true, presence: null },
  { member_id: peerId, display_name: "私聊搭档", role_id: "member", role_label: "成员", is_self: false, presence: null },
];
function thread(thread_id: string, kind: ServerConversationThreadSummary["kind"], display_name: string): ServerConversationThreadSummary {
  return { thread_id, kind, display_name, peer_member_id: kind === "direct" ? peerId : null, peer_role_id: kind === "direct" ? "member" : null,
    peer_role_label: kind === "direct" ? "成员" : null, latest_thread_sequence: 0, latest_workspace_event_sequence: 0,
    last_read_thread_sequence: 0, unread_count: 0, last_message_preview: "", updated_at_unix_ms: time };
}
const threads = [thread(publicId, "public_room", "服务器公屏"), thread(groupId, "group", "服务器示例群"), thread(directId, "direct", "私聊搭档")];
const server: ServerConversationRuntimePort = {
  async directory() { return { members, next_after_member_id: null, public_history_visibility: "all_active_members", current_business_account_id: selfId }; },
  async threads() { return { threads, snapshot_workspace_event_sequence: sends.length, next_before_thread_id: null, next_before_workspace_event_sequence: null }; },
  async messages(_, id) { return { thread_id: id, messages: serverRows.filter((row) => row.thread_id === id), next_before_thread_sequence: null }; },
  async sendMessage(_, input, lease) {
    const id = input.target.kind === "public_room" ? publicId : input.target.kind === "direct_member" ? directId : input.target.thread_id;
    const existing = threads.find((item) => item.thread_id === id);
    if (!existing) throw new Error("Unknown fixture thread");
    const key = lease.keyFor(JSON.stringify(input));
    sends.push({ host: "server", target: id, text: input.bodyText, key });
    const sequence = serverRows.filter((item) => item.thread_id === id).length + 1;
    const message: ServerConversationHistoryMessage = { message_id: messageId(), thread_id: id, author_member_id: selfId,
      author_display_name: "服务器本人", author_role_id: "member", author_role_label: "成员", author_role_kind: "member",
      reply_to_message_id: input.replyToMessageId ?? null, body_text: input.bodyText, thread_sequence: sequence,
      workspace_event_sequence: sends.length, created_at_unix_ms: time + sends.length };
    serverRows.push(message);
    return { thread: { ...existing, latest_thread_sequence: sequence, latest_workspace_event_sequence: sends.length }, message };
  },
  async markRead(_, threadId, sequence) { return { thread_id: threadId, last_read_thread_sequence: sequence }; },
  async updatePresence(_, presence) { return { member_id: selfId, presence: presence && {
    state: presence.state, status_text: presence.status_text, pixel_room: presence.pixel_room,
    updated_at_unix_ms: time, expires_at_unix_ms: time + presence.ttl_ms,
  } }; },
};

const runtime = createAuthenticatedServerRuntimeBundle("markdown-fixture", async <TRequest, TResponse>(_: string, _protocol: string, raw: TRequest) => {
  const { action, content_id, idempotency_key, arguments: args } = raw as WorkspaceRemoteCapabilityInvokeRequest;
  let data: unknown;
  if (action === "framework.profile") data = { enabled: true, display_name: "示例远端北辰" };
  else if (action === "conversation.framework_profile") data = { enabled: false };
  else if (action === "framework.content_messages_v1") data = { messages: frameworkRows.filter((row) => row.session_id === args.conversation_id), next_cursor: null };
  else if (action === "framework.send") {
    if (typeof args.text !== "string" || typeof args.conversation_id !== "string" || typeof args.mutation_id !== "string" || idempotency_key !== args.mutation_id)
      throw new Error("Not a valid fixture framework.send request");
    sends.push({ host: "remote-beichen", target: args.conversation_id, text: args.text, key: idempotency_key });
    frameworkRows.push({ message_id: messageId(), session_id: args.conversation_id,
      role: "user", text: args.text, created_at_unix_ms: time + sends.length });
    data = { accepted: true };
  } else throw new Error(`Unexpected fixture operation: ${action}`);
  return { action, content_id, data } as TResponse;
});
const serverRuntimes = { ...runtime, remoteConversation: server };
const serverPage: WorkspacePageDeclaration = { schema_version: 1, workspace_id: workspaceId, kind: "server", display_name: "测试服务器",
  fixed_modules: [{ module_id: "server.conversation", display_name: "对话", kind: "conversation", availability: "available", service_mode: "workspace_service" }],
  components: [], missing_components: [] };
const activityContext: ActivityContextEnvelope = { projection: { schema_version: 1,
  surface: { kind: "full_page", surface_id: "fixture", title: "格式夹具" }, workspace: null, component: null,
  selection: null, available_capabilities: [], fields: [] }, authorized_objects: [] };
const ignore = async () => {};

declare global {
  interface Window {
    markdownInputFixture: { sends: typeof sends; setScope: (other: boolean) => void; setReadOnly: (readOnly: boolean) => void;
      setApproval: (approval: boolean) => void; personalSends: typeof personalSends };
  }
}

function Fixture() {
  const host = new URLSearchParams(location.search).get("host");
  const [other, setScope] = useState(false);
  const [readOnly, setReadOnly] = useState(false);
  const [approval, setApproval] = useState(false);
  const [workbench, setWorkbench] = useState("");
  const [native, dispatch] = useReducer(aiFloatingReducer, { ...initialAiFloatingState, conversationView: "conversation" as const });
  window.markdownInputFixture = { sends, setScope, setReadOnly, setApproval, personalSends };
  return <main>
    {host === "personal" ? <PersonalConversationSurface active workspaceId={workspaceId} workspaceName="个人设备"
      runtime={personal} /> : host === "server" ? <ConversationSurface active workspacePage={serverPage} serverRuntimes={serverRuntimes}
      beichenConversation={null} beichenEnabled={false} assistantName="北辰" assistantAvatar={null} /> : host === "native" ?
      <AiConversationSurface active readOnly={readOnly} richMediaEnabled={false} activityContext={activityContext} dispatch={dispatch}
        state={approval ? { ...native, pendingInteraction: { kind: "confirmation", runId: "fixture-run", interactionId: "fixture-approval",
          prompt: "测试审批", subject: null, expectedFormat: null, expiresAtUnixMs: null, metadata: {} } } : native}
        onSend={async (text) => { sends.push({ host: "native", target: "ordinary", text, key: undefined }); dispatch({ type: "ai.draft_changed", value: "" }); }}
        onVoiceCaptured={ignore} onRespondInteraction={ignore} onLoadOlderMessages={ignore} onRefreshAppearance={ignore} onCancel={ignore}
        onPickAttachments={ignore} onDropPaths={ignore} onRemoveAttachment={ignore} onSaveAttachment={ignore} /> : host === "workbench" ?
      <div className="fixture-workbench"><InteractiveConversationComposer value={workbench} onChange={setWorkbench} readOnly={readOnly}
        catalog={{ defaultModelRef: "fixture", models: [{ modelRef: "fixture", displayName: "示例模型", channelName: "示例渠道" }] }}
        choice={{ kind: "default" }} onSelectModel={() => {}} permission={{ mode: "user_approval", onChange: () => {} }}
        files={{ items: [{ id: "fixture-file", displayName: "说明.txt", sizeBytes: 12 }], choosing: false, onChoose: () => {}, onRemove: () => {} }}
        onSend={({ text, modelRef, attachmentIds }) => {
          if (modelRef !== null || attachmentIds.length !== 1 || attachmentIds[0] !== "fixture-file")
            throw new Error("Composer changed default-model or attachment arguments");
          sends.push({ host: "workbench", target: "ordinary", text, key: undefined }); setWorkbench("");
        }} /></div> :
      <RemoteBeichenConversation active runtime={runtime.remoteCapability} workspaceId={workspaceId}
        conversationId={(other ? "e" : "f").repeat(64)} readOnly={readOnly} />}
  </main>;
}

createRoot(document.getElementById("root")!).render(<Fixture />);
