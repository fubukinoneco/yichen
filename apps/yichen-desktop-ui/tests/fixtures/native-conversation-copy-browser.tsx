import { createRoot } from "react-dom/client";
import { aiFloatingReducer, initialAiFloatingState, type AiConversationMessage } from "../../src/ai/ai-floating-state.js";
import { createAuthenticatedServerRuntimeBundle } from "../../src/platform/authenticated-server-runtime-bundle.js";
import { nativeConversationDirectory, type ConversationDirectoryPort } from "../../src/platform/conversation-session-runtime.js";
import { ConversationWindowSurface, type ConversationWindowSurfaceProps } from "../../src/ui/conversation-window-surface.js";
import "../../src/design/tokens.css";
import "../../src/styles.css";

const workspaceId = "1".repeat(32);
const sessionId = "qa-copy-browser";
const ids = {
  user: "conversation-0123456789abcdef",
  model: "conversation-fedcba9876543210",
  failure: "conversation-0011223344556677",
  running: "conversation-9988776655443322",
};
const userText = "  北辰用户探针：正文第一段\n\n正文第二段。  ";
const modelHead = "\n\n**北辰历史答复探针**\n\n";
const modelTail = "完整长文。".repeat(6_800) + "\n\n北辰正文尾段。 ";
const runningText = "北辰进行中有可见正文。";
const messages: readonly AiConversationMessage[] = [
  { id: "user", requestId: ids.user, role: "user", blocks: [{ kind: "text", text: userText }], attachments: [] },
  { id: "model", requestId: ids.model, role: "assistant", blocks: [{ kind: "text", text: modelHead },
    { kind: "progress", progress: { id: "fixture-tool-progress", kind: "status", state: "completed", label: "不是正文", detail: null } },
    { kind: "text", text: modelTail }], attachments: [] },
  { id: "process", requestId: ids.running, role: "assistant", blocks: [
    { kind: "progress", progress: { id: "fixture-only-progress", kind: "status", state: "running", label: "仅进度", detail: null } },
  ], attachments: [] },
  { id: "system", requestId: "fixture-system", role: "system", blocks: [{ kind: "text", text: "系统提示，不是聊天正文" }], attachments: [] },
];
const base = { ...initialAiFloatingState, activeSessionId: sessionId, conversationView: "conversation" as const,
  messages, lastRequestId: ids.model };
const scenario = new URLSearchParams(location.search).get("scenario");
const state = scenario === "failed"
  ? aiFloatingReducer(aiFloatingReducer(base, { type: "ai.request_started", requestId: ids.failure, sessionId,
    text: "模拟未接纳，退回草稿。", attachments: [] }),
  { type: "ai.request_submit_failed", requestId: ids.failure, code: "beichen.request_failed" })
  : scenario === "running" ? { ...base, activeRequestId: ids.running, pendingRequestIds: [ids.running],
    messages: [...messages, { id: "running", requestId: ids.running, role: "assistant" as const,
      blocks: [{ kind: "text" as const, text: runningText }], attachments: [] }] }
    : base;

Object.assign(nativeConversationDirectory, {
  list: async ({ state }) => ({
    sessions: [{ session: { authority: "native", source_workspace_id: workspaceId, conversation_id: sessionId },
      target: { kind: "beichen" }, title: "隔离北辰会话", state, revision: 1, created_at_unix_ms: 100, updated_at_unix_ms: 100,
      capabilities: { send: state === "open", rename: state === "open", close: state === "open" } }], next_cursor: null,
  }),
} satisfies Pick<ConversationDirectoryPort, "list">);
const unexpected = async () => { throw new Error("The copy fixture must not access a native runtime"); };
const noop = async () => {};
const props: ConversationWindowSurfaceProps = {
  presentation: "full_page",
  workspacePage: { schema_version: 1, workspace_id: workspaceId, display_name: "隔离个人工作区", kind: "local_personal",
    fixed_modules: [], components: [], missing_components: [] },
  serverRuntimes: createAuthenticatedServerRuntimeBundle("copy-browser-fixture", unexpected),
  modeStatus: { mode: "personal", revision: 0, capability_policy: {
    desktop_workspace: true, personal_workspace: true, workspace_client: true, personal_device_service: true,
    personal_browser: true, personal_beichen: true, circle_service: false, member_registration: false, server_forum: false, service_gateway: false,
  } },
  aiActivityContext: { projection: { schema_version: 1, surface: { kind: "desktop", surface_id: "fixture", title: "Fixture" },
    workspace: null, component: null, selection: null, available_capabilities: [], fields: [] }, authorized_objects: [] },
  aiConversation: { state, nativeDirectoryReadyWorkspaceId: workspaceId, dispatch: () => {},
    onSend: unexpected, onVoiceCaptured: unexpected, onRespondInteraction: unexpected, onLoadOlderMessages: noop, onRefreshAppearance: noop,
    onCancel: unexpected, onPickAttachments: unexpected, onDropPaths: unexpected, onRemoveAttachment: unexpected, onSaveAttachment: unexpected },
};
Object.assign(window, { nativeCopyFixture: { ids, userText, modelText: modelHead + modelTail, runningText } });
createRoot(document.getElementById("root")!).render(<main className="ui-next" style={{ height: "100dvh", position: "relative" }}>
  <ConversationWindowSurface {...props} />
</main>);
