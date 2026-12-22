import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { useReducer, useState } from "react";
import { createRoot } from "react-dom/client";
import type {
  ActivityContextEnvelope,
  RuntimeModeStatus,
  WorkspacePageDeclaration,
} from "../../../../.tmp/yichen-contracts/index.js";
import {
  type AiConversationAttachment,
  type AiConversationMessage,
  aiFloatingReducer,
  initialAiFloatingState,
} from "../../src/ai/ai-floating-state.js";
import { useApplicationStyleSheet } from "../../src/design/application-style.js";
import { defaultVisualPreferences } from "../../src/design/visual-preferences.js";
import { useVisualPreferenceStyle } from "../../src/design/visual-preference-style.js";
import type { ConversationProjectionTarget } from "../../src/modules/conversation/projection-target.js";
import { createAuthenticatedServerRuntimeBundle } from "../../src/platform/authenticated-server-runtime-bundle.js";
import {
  conversationSessionKey,
  type ConversationSessionRef,
  type ConversationSessionSummary,
} from "../../src/platform/conversation-session-runtime.js";
import type {
  PersonalConversationAuthor,
  PersonalConversationRuntimePort,
} from "../../src/platform/personal-conversation-runtime.js";
import {
  ConversationWindowSurface,
  type ConversationWindowSurfaceProps,
} from "../../src/ui/conversation-window-surface.js";
import { useAuthenticatedDesktopStyleSheet } from "../../src/ui/authenticated-desktop-style.js";
import { FullPageLayer } from "../../src/ui/full-page-layer.js";
import type { WorkspaceRosterRuntime } from "../../src/platform/workspace-roster-runtime.js";

// All transcript, directory, and attachment data here are synthetic.
const workspaceId = "a".repeat(32);
const localDevice = "b".repeat(32);
const phoneDevice = "c".repeat(32);
const publicId = "d".repeat(32);
const groupId = "e".repeat(32);
const relatedId = "f".repeat(32);
const nativeBrowser = new URLSearchParams(location.search).has("native_browser");
const outerLayer = new URLSearchParams(location.search).has("outer_layer");
const directoryStartup = new URLSearchParams(location.search).has("directory_startup");
let nativeDirectoryStarted = !directoryStartup;
const firstSession = nativeBrowser ? "202611130230-1" : "fixture-native-primary";
const secondSession = nativeBrowser ? "202611130235-2" : "fixture-native-secondary";
if (nativeBrowser) Object.defineProperty(globalThis, "isTauri", { configurable: true, value: true });
const timestamp = Date.UTC(2026, 10, 8, 2);
const fixture = {
  outerCloses: 0,
  denied: [] as string[],
  ipcReads: [] as string[],
  browserCalls: [] as Array<{ action: string; session: string; viewKey?: string }>,
  historyReads: [] as string[],
  selections: [] as Array<string | null>,
  picked: [] as string[],
  removed: [] as string[],
  sent: [] as Array<{ text: string; includeCurrentView: boolean; surface: string }>,
  personalDirectoryReads: 0,
  visible: false,
  projection: null as {
    kind: ConversationProjectionTarget["kind"];
    workspaceId: string;
    conversationId: string | undefined;
  } | null,
};
declare global {
  interface Window {
    normalConversationRestoreFixture: typeof fixture;
    publishNormalConversationReady?: (workspace: "current" | "stale") => void;
  }
}
window.normalConversationRestoreFixture = fixture;

function deny(operation: string): never {
  fixture.denied.push(operation);
  throw new Error(
    `Not permitted in the synthetic conversation fixture: ${operation}`,
  );
}

function nativeSession(id: string): ConversationSessionRef {
  return {
    authority: "native",
    source_workspace_id: workspaceId,
    conversation_id: id,
  };
}
const sessions = [firstSession, secondSession].map<ConversationSessionSummary>(
  (id, index) => ({
    session: nativeSession(id),
    target: { kind: "beichen" },
    title: index === 0 ? "合成会话：周末计划" : "合成会话：读书笔记",
    state: "open",
    revision: 1,
    created_at_unix_ms: timestamp - (index + 1) * 60_000,
    updated_at_unix_ms: timestamp - index * 60_000,
    capabilities: { send: true, rename: true, close: true },
  }),
);
const browserPages = new Map<string, string>();
const textViews = new Set<string>();
const manualTabs = new Set<string>();
let browserPage = 0;

mockWindows("fixture");
mockIPC(
  (command, args) => {
    if (command === "plugin:window|scale_factor") return 1;
    fixture.ipcReads.push(command);
    if (command === "beichen_visible_text_subscribe" || command === "beichen_visible_text_unsubscribe") {
      const view = args as { viewId: string; workspaceId?: string; sessionId?: string };
      if (command === "beichen_visible_text_unsubscribe") {
        if (!textViews.delete(view.viewId)) deny("unknown text view");
      } else {
        if (view.workspaceId !== workspaceId || (view.sessionId !== firstSession && view.sessionId !== secondSession)
          || !view.viewId || textViews.has(view.viewId)) deny("wrong text view scope");
        textViews.add(view.viewId);
      }
      return null;
    }
    const request = (
      args as {
        request: {
          protocol_version: number;
          command_id: string;
          trace: unknown;
          payload: { state?: string };
        };
      }
    ).request;
    let data: unknown;
    switch (command) {
      case "computer_use_preview_list": {
        const { scope } = request.payload as { scope?: { host: string; workspace_id: string; session_id: string } };
        if (scope?.host !== "beichen" || scope.workspace_id !== workspaceId
          || ![firstSession, secondSession].includes(scope.session_id)) return deny("wrong preview scope");
        data = [];
        break;
      }
      case "beichen_conversation_session_list":
        if (!nativeDirectoryStarted) throw "beichen.conversation_session_source_unavailable";
        data = {
          sessions: request.payload.state === "closed" ? [] : sessions,
          next_cursor: null,
        };
        break;
      case "llm_workbench_task_list":
        data = { tasks: [], next_cursor: null };
        break;
      case "chat_browser_action": {
        if (!nativeBrowser) return deny(command);
        const payload = request.payload as unknown as {
          action: "open_native_conversation"; payload: { session: ConversationSessionRef };
        } | { action: "page"; payload: { page_id: string; action: { action: string; payload?: { view_key?: string; browser_instance_id?: string; authority?: string } } } };
        if (payload.action === "open_native_conversation") {
          const ref = payload.payload.session;
          if (ref.authority !== "native" || ref.source_workspace_id !== workspaceId || ![firstSession, secondSession].includes(ref.conversation_id)) {
            return deny("bad native browser scope");
          }
          fixture.browserCalls.push({ action: payload.action, session: ref.conversation_id });
          const page = "browser-fixture-page-" + ++browserPage;
          browserPages.set(page, ref.conversation_id);
          data = { kind: "opened", page_id: page };
        } else if (payload.action === "page") {
          const { page_id, action } = payload.payload;
          const session = browserPages.get(page_id);
          if (session === undefined) return deny("bad native browser page");
          const key = conversationSessionKey(nativeSession(session));
          const viewKey = action.payload?.view_key;
          fixture.browserCalls.push({ action: action.action, session, ...(viewKey === undefined ? {} : { viewKey }) });
          if (action.action === "close_page") {
            browserPages.delete(page_id);
            data = { kind: "closed" };
          } else if (action.action === "document_offers" || action.action === "public_page_offers") {
            if (action.payload?.authority !== "native") return deny("wrong document scope");
            data = { kind: action.action, offers: [] };
          } else if (action.action === "snapshot" || action.action === "create" || action.action === "close_tab" || action.action === "navigate") {
            if (action.action === "create" && viewKey !== key) return deny("wrong create key");
            if (action.action === "create") manualTabs.add(session);
            const modelTab = "chat-browser-tool-" + "b".repeat(32);
            const manualTab = "chat-browser-" + "c".repeat(32);
            const tab = (browser_instance_id: string, title: string) => ({
              browser_instance_id, title, current_url: null, last_successful_url: null, navigation_state: "idle",
              execution_state: "unloaded", created_at_unix_ms: timestamp, last_used_at_unix_ms: timestamp,
            });
            const instances = session === firstSession && !manualTabs.has(session) ? [tab(modelTab, "本会话模型网页")]
              : manualTabs.has(session) ? [tab(manualTab, "人工新建网页")] : [];
            data = { kind: "projection", used: 2, capacity: 2, created_id: action.action === "create" ? manualTab : null,
              view_keys: Object.fromEntries(instances.map((item) => [item.browser_instance_id, key])),
              snapshot: { schema_version: 1, scope: "local_personal", instances, blocked_popups: [] } };
          } else if (action.action === "sync_surface" || action.action === "release_surface") {
            data = { kind: "surface", result: { browser_instance_id: action.payload?.browser_instance_id,
              attached: false, visible: false, execution_state: "unloaded" } };
          } else return deny("bad native browser action");
        } else return deny("browser page is not bound to a session");
        break;
      }
      default:
        return deny(command);
    }
    return {
      protocol_version: request.protocol_version,
      command_id: request.command_id,
      trace: request.trace,
      outcome: { status: "succeeded", data },
    };
  },
  { shouldMockEvents: true },
);

const self: PersonalConversationAuthor = {
  actor_id: "1".repeat(64),
  actor_kind: "human",
  display_name: "合成用户",
  source_device_id: localDevice,
  source_workspace_id: workspaceId,
  avatar_data_url: null,
};
const related = {
  actor_id: "2".repeat(32),
  actor_kind: "ai" as const,
  display_name: "本机工作区北辰",
  source_device_id: localDevice,
  source_workspace_id: workspaceId,
  conversation_id: relatedId,
  profile_revision: "fixture-1",
};
const phone = {
  ...related,
  actor_id: "3".repeat(32),
  display_name: "测试设备北辰",
  source_device_id: phoneDevice,
  source_workspace_id: "4".repeat(32),
  conversation_id: "5".repeat(32),
};
const group = {
  conversation_id: groupId,
  display_name: "合成协作群",
  creator: self,
  member_count: 2,
  created_at_ms: timestamp,
};
const personalConversation: PersonalConversationRuntimePort = {
  async context() {
    return {
      workspace_id: workspaceId,
      binding_fence: "fixture",
      native_author: self,
      can_manage_groups: false,
    };
  },
  async author() {
    return self;
  },
  async directory() {
    return {
      public_conversation_id: publicId,
      directory_revision: "fixture-1",
      next_cursor: null,
      contacts: [related, phone],
    };
  },
  async history(_, id) {
    fixture.historyReads.push(id);
    const title =
      id === publicId
        ? "公屏"
        : id === groupId
          ? "群聊"
          : id === relatedId
            ? "相关会话"
            : "设备对话";
    return {
      messages: [
        {
          message_id: `fixture:${id}`,
          conversation_id: id,
          body: `合成${title}消息，仅用于界面验证。`,
          created_at_ms: timestamp,
          author: self,
        },
      ],
      next_cursor: null,
    };
  },
  async profile(_, contact) {
    return {
      actor_id: contact.actor_id,
      display_name: contact.display_name,
      source_device_id: contact.source_device_id,
      source_workspace_id: contact.source_workspace_id,
      revision: contact.profile_revision,
      avatar_data_url: null,
    };
  },
  async pending() {
    return [];
  },
  async receipt(_, mutationId) {
    return { status: "not_found", mutation_id: mutationId };
  },
  async publish() {
    return deny("publish");
  },
  async participants() {
    return {
      participants: [],
      directory_revision: "fixture-1",
      next_cursor: null,
    };
  },
  async groups() {
    return {
      groups: [group],
      directory_revision: "fixture-1",
      next_cursor: null,
    };
  },
  async groupMembers() {
    return {
      conversation_id: groupId,
      creator: self,
      participants: [],
      next_cursor: null,
    };
  },
  async createGroup() {
    return deny("createGroup");
  },
  async dissolveGroup() {
    return deny("dissolveGroup");
  },
  async groupReceipt(_, mutationId) {
    return { status: "not_found", mutation_id: mutationId };
  },
  async manageGroups() {
    return { groups: [], directory_revision: "fixture-1", next_cursor: null };
  },
  async manageDissolveGroup() {
    return deny("manageDissolveGroup");
  },
  async pendingGroups() {
    return [];
  },
};
const emptyRoster = { loading: false, rows: [], error: null, coverage: "known_history" } as const;
const serverRuntimes = {
  ...createAuthenticatedServerRuntimeBundle(
    "normal-conversation-fixture",
    async (command) => deny(command),
  ),
  roster: {
    snapshot: () => emptyRoster,
    subscribe: () => () => {},
    async refresh(source) {
      if (source.workspaceId !== workspaceId || source.kind !== "personal") deny("wrong roster scope");
    },
  } satisfies WorkspaceRosterRuntime,
  personalConversation: directoryStartup ? {
    ...personalConversation,
    sessionDirectory: () => ({
      async list() {
        fixture.personalDirectoryReads += 1;
        return { sessions: [], next_cursor: null };
      },
      async mutate() { return deny("personal session mutation"); },
    }),
  } : personalConversation,
};
const workspacePage: WorkspacePageDeclaration = {
  schema_version: 1,
  workspace_id: workspaceId,
  display_name: "合成测试工作区",
  kind: "local_personal",
  fixed_modules: [],
  components: [],
  missing_components: [],
};
const modeStatus: RuntimeModeStatus = {
  mode: "personal",
  revision: 0,
  capability_policy: {
    desktop_workspace: true,
    personal_workspace: true,
    workspace_client: true,
    personal_device_service: true,
    personal_browser: true,
    personal_beichen: true,
    circle_service: false,
    member_registration: false,
    server_forum: false,
    service_gateway: false,
  },
};
const activityContext: ActivityContextEnvelope = {
  projection: {
    schema_version: 1,
    surface: {
      kind: "full_page",
      surface_id: "fixture:conversation",
      title: "合成对话验证",
    },
    workspace: null,
    component: null,
    selection: null,
    available_capabilities: [],
    fields: [],
  },
  authorized_objects: [],
};
const message = (
  id: string,
  role: AiConversationMessage["role"],
  text: string,
): AiConversationMessage => ({
  id: `fixture:${id}`,
  requestId: "fixture-request",
  role,
  attachments: [],
  createdAtUnixMs: timestamp,
  blocks: [{ kind: "text", text }],
});
const firstMessages = [
  {
    ...message("failed", "assistant", ""),
    errorCode: "beichen.agent_model_budget_exceeded",
    blocks: [{ kind: "progress", progress: { id: "fixture:thinking", kind: "thinking", state: "running",
      label: "正在思考", detail: null } }],
  } satisfies AiConversationMessage,
  message("question", "user", "合成测试消息：帮我整理两项周末计划。"),
  message(
    "answer",
    "assistant",
    "这是合成回复，仅用于界面验证。\n\n上午整理书桌，下午在公园散步。",
  ),
];
const secondMessages = [
  message("second", "assistant", "这是第二个会话的合成回复。"),
];
const fakeFile: AiConversationAttachment = {
  attachmentId: "fixture-attachment",
  transferId: "fixture-transfer",
  displayName: "合成附件.txt",
  mediaKind: "file",
  mimeType: "text/plain",
  sizeBytes: 42,
  temporary: true,
  capabilities: [],
};
const markVisible = () => {
  fixture.visible = true;
  return () => {
    fixture.visible = false;
  };
};
const markProjection = (target: ConversationProjectionTarget | null) => {
  fixture.projection = target && {
    kind: target.kind,
    workspaceId: target.workspaceId,
    conversationId: target.conversationId,
  };
};
const presentation: NonNullable<ConversationWindowSurfaceProps["presentation"]> =
  new URLSearchParams(location.search).has("full_page") ? "full_page" : "split";

function Fixture() {
  useApplicationStyleSheet();
  useAuthenticatedDesktopStyleSheet();
  const style = useVisualPreferenceStyle(defaultVisualPreferences, "fixture-voice-owner");
  const [sessionId, setSessionId] = useState<string | null>(directoryStartup ? null : firstSession);
  const [nativeDirectoryReadyWorkspaceId, setNativeDirectoryReadyWorkspaceId] = useState<string | null>(directoryStartup ? null : workspaceId);
  if (directoryStartup) {
    window.publishNormalConversationReady = (workspace) => {
      nativeDirectoryStarted = workspace === "current";
      setNativeDirectoryReadyWorkspaceId(nativeDirectoryStarted ? workspaceId : "9".repeat(32));
    };
  }
  const [localState, dispatch] = useReducer(
    aiFloatingReducer,
    initialAiFloatingState,
  );
  function selectSession(id: string | null) {
    fixture.selections.push(id);
    setSessionId(id);
  }
  const surface = (
    <ConversationWindowSurface
      presentation={presentation}
      nativeBrowserAvailable={nativeBrowser}
      workspacePage={workspacePage}
      serverRuntimes={serverRuntimes}
      modeStatus={modeStatus}
      aiActivityContext={activityContext}
      onProjectionTarget={markProjection}
      aiConversation={{
        state: {
          ...localState,
          historyScope: "fixture-owner",
          assistantName: "本机北辰",
          conversationView: sessionId === null ? "list" : "conversation",
          activeSessionId: sessionId,
          messages:
            sessionId === firstSession
              ? firstMessages
              : sessionId === secondSession
                ? secondMessages
                : [],
        },
        dispatch,
        selectedProjection:
          sessionId === null ? null : nativeSession(sessionId),
        onSelectProjection: (session) =>
          selectSession(session?.conversation_id ?? null),
        onSelectSession: selectSession,
        nativeDirectoryReadyWorkspaceId,
        onRegisterVisibleConversation: markVisible,
        continuousVoicePersonId: "fixture-voice-owner",
        onSend: async (text, _attachments, envelope, includeCurrentView) => {
          fixture.sent.push({ text, includeCurrentView, surface: envelope.projection.surface.surface_id });
        },
        onVoiceCaptured: async () => deny("voice"),
        onRespondInteraction: async () => deny("respondInteraction"),
        onLoadOlderMessages: async () => deny("loadOlderMessages"),
        onRefreshAppearance: () => {},
        onCancel: async () => deny("cancel"),
        onPickAttachments: async (kind) => {
          if (kind !== "file") return deny(`pick:${kind}`);
          fixture.picked.push(kind);
          dispatch({ type: "ai.attachments_staged", attachments: [fakeFile] });
        },
        onDropPaths: async () => deny("dropPaths"),
        onRemoveAttachment: async (attachment) => {
          fixture.removed.push(attachment.attachmentId);
          dispatch({
            type: "ai.attachment_removed",
            attachmentId: attachment.attachmentId,
          });
        },
        onSaveAttachment: async () => deny("saveAttachment"),
      }}
    />
  );
  return (
    <main className="authenticated-shell ui-next desktop-ui-v2" data-color-theme="qionghua-white" data-color-scheme="light"
      style={{ ...style, height: "100%", minWidth: 0 }}>
      {outerLayer ? <FullPageLayer title="合成对话" showTerminal={false}
        onClose={() => { fixture.outerCloses++; }}>{surface}</FullPageLayer> : surface}
    </main>
  );
}

const root = document.getElementById("root");
if (root === null) throw new Error("Missing fixture root");
createRoot(root).render(<Fixture />);
