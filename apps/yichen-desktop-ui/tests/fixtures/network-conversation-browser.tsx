import { useState } from "react";
import { createRoot } from "react-dom/client";
import type {
  ConversationContentCapabilitiesV1,
  ConversationContentV1,
  ConversationFileMetadataPageV1,
  ConversationFilesCapabilitiesV1,
  ServerConversationContentMessagePageV1,
  ServerConversationThreadSummary,
  WorkspacePageDeclaration,
  WorkspaceRemoteCapabilityInvokeRequest,
  WorkspaceRemoteCapabilityInvokeResult,
} from "../../../../.tmp/yichen-contracts/index.js";
import { ConversationSurface } from "../../src/modules/conversation/conversation-surface.js";
import { RemoteBeichenConversation } from "../../src/modules/conversation/remote-beichen-conversation.js";
import type { ConversationVisibleView } from "../../src/modules/conversation/visible-conversation.js";
import {
  type AuthenticatedServerCommandInvoker,
  createAuthenticatedServerRuntimeBundle,
} from "../../src/platform/authenticated-server-runtime-bundle.js";
import type {
  FrameworkMessage,
  FrameworkOutputMetadata,
  FrameworkRun,
} from "../../src/platform/framework-conversation-runtime.js";
import { DesktopRuntimeError } from "../../src/platform/ipc-client.js";
import type { ServerConversationHistoryMessage } from "../../src/platform/server-conversation-runtime.js";
import "../../src/styles.css";
import { frameworkRun } from "./framework-run.js";

const workspaceId = "a".repeat(32);
const selfId = "1".repeat(32);
const frameworkId = "f".repeat(32);
const personalConversationId = "b".repeat(32);
const replacementConversationId = "e".repeat(32);
const threadId = "c".repeat(32);
const publicThreadId = "d".repeat(32);
const messageId = (sequence: number) => sequence.toString(16).padStart(32, "0");
const timestamp = 1_800_000_000_000;
const contentCapabilities: ConversationContentCapabilitiesV1 = {
  version: 1,
  capability: "conversation.media.v1",
  mime_types: ["image/gif", "image/jpeg", "image/png", "image/webp"],
  max_media_bytes: 32 * 1024 * 1024,
  max_images: 4,
  max_parts: 40,
};
const fileCapabilities: ConversationFilesCapabilitiesV1 = {
  version: 1,
  capability: "conversation.files.v1",
  max_file_bytes: 32 * 1024 * 1024,
  max_files: 4,
};
const multipartText = ["V1 first part.", "V1 second part."];
const content = (id: string, ...texts: string[]): ConversationContentV1 => ({
  version: 1,
  parts: texts.map((text, index) => ({
    kind: "text",
    part_id: `part-${id}-${index}`,
    text,
  })),
});
const longSegments = [
  `LONG_HEAD:${"a".repeat(2990)}`,
  "b".repeat(3000),
  `${"c".repeat(2990)}:LONG_TAIL`,
];
const personalMessages: FrameworkMessage[] = [
  {
    message_id: "user-confirm",
    request_id: "confirm",
    role: "user",
    text: "需要确认的请求",
    created_at_unix_ms: timestamp + 1,
  },
  {
    message_id: "user-input",
    request_id: "input",
    role: "user",
    text: "需要补充信息的请求",
    created_at_unix_ms: timestamp + 2,
  },
  {
    message_id: "user-long",
    request_id: "long",
    role: "user",
    text: multipartText.join(""),
    content: content("user-long", ...multipartText),
    created_at_unix_ms: timestamp + 3,
  },
  ...longSegments.map((text, ordinal) => ({
    message_id: `output:${ordinal}`,
    request_id: "long",
    role: "assistant" as const,
    text,
    created_at_unix_ms: timestamp + 4 + ordinal,
    response_id: "long-response",
    response_ordinal: ordinal,
    response_segment_count: 3,
    response_delivery_status: "delivered" as const,
    response_error_code: null,
  })),
];
const serverMessages = personalMessages.map(
  (message, index): ServerConversationHistoryMessage => ({
    message_id: messageId(index + 1),
    thread_id: threadId,
    author_member_id: message.role === "user" ? selfId : frameworkId,
    author_display_name: message.role === "user" ? "我" : "北辰",
    author_role_id: message.role === "user" ? "member" : "framework",
    author_role_label: message.role === "user" ? "成员" : "Beichen",
    author_role_kind: "custom",
    reply_to_message_id: null,
    body_text: message.text,
    thread_sequence: index + 1,
    workspace_event_sequence: index + 1,
    created_at_unix_ms: message.created_at_unix_ms,
    ...(message.content === undefined ? {} : { content: message.content }),
    ...(message.response_id === undefined ||
    message.response_ordinal === undefined ||
    message.response_segment_count === undefined
      ? {}
      : {
          response_id: message.response_id,
          response_ordinal: message.response_ordinal,
          response_segment_count: message.response_segment_count,
          ...(message.response_delivery_status === undefined
            ? {}
            : { response_delivery_status: message.response_delivery_status }),
          ...(message.response_error_code === undefined
            ? {}
            : { response_error_code: message.response_error_code }),
        }),
  }),
);
const runs: FrameworkRun[] = [
  frameworkRun({
    run_id: "run-confirm",
    request_id: "confirm",
    status: "waiting_for_confirmation",
    interaction: {
      interaction_id: "interaction-confirm",
      kind: "confirmation",
      prompt: "批准更新指定文件？",
      subject: "fixture/file.txt",
      expected_format: null,
      expires_at: null,
    },
  }),
  frameworkRun({
    run_id: "run-input",
    request_id: "input",
    status: "waiting_for_input",
    interaction: {
      interaction_id: "interaction-input",
      kind: "input",
      prompt: "补充本次参数",
      subject: null,
      expected_format: null,
      expires_at: null,
    },
  }),
  frameworkRun({
    run_id: "run-long",
    request_id: "long",
    status: "completed",
    terminal: true,
    delivery_status: "delivered",
  }),
];

type NetworkSnapshot = {
  personalMessages: FrameworkMessage[];
  serverMessages: ServerConversationHistoryMessage[];
  runs: FrameworkRun[];
  pageSize: number;
  runPageSize: number;
  legacy: boolean;
  stateError: string | null;
};
let snapshot: NetworkSnapshot = {
  personalMessages,
  serverMessages,
  runs,
  pageSize: 30,
  runPageSize: 100,
  legacy: false,
  stateError: null,
};
let lastRead = 0;
const calls: WorkspaceRemoteCapabilityInvokeRequest[] = [];
const violations: string[] = [];
const acceptedSends = new Map<string, FrameworkMessage>();
let nextReadFailure: { action: string; code: string } | null = null;
let nextDeferredAction: string | null = null;
const deferredReads: Array<() => void> = [];
let sentThroughWithLostReceipt = false;

function requireFixture(condition: unknown, reason: string): asserts condition {
  if (condition) return;
  violations.push(reason);
  throw new Error(reason);
}

function thread(publicRoom = false): ServerConversationThreadSummary {
  const sequence = publicRoom
    ? 0
    : (snapshot.serverMessages.at(-1)?.thread_sequence ?? 0);
  return {
    thread_id: publicRoom ? publicThreadId : threadId,
    kind: publicRoom ? "public_room" : "direct",
    display_name: publicRoom ? "公共聊天室" : "北辰",
    peer_member_id: publicRoom ? null : frameworkId,
    peer_role_id: publicRoom ? null : "framework",
    peer_role_label: publicRoom ? null : "Beichen",
    latest_thread_sequence: sequence,
    latest_workspace_event_sequence: sequence,
    last_read_thread_sequence: publicRoom ? 0 : lastRead,
    unread_count: Math.max(0, sequence - (publicRoom ? 0 : lastRead)),
    last_message_preview: publicRoom
      ? ""
      : (snapshot.serverMessages.at(-1)?.body_text.slice(0, 120) ?? ""),
    updated_at_unix_ms: timestamp,
  };
}

function statePage(
  request: WorkspaceRemoteCapabilityInvokeRequest,
  scope: string,
  visibleRequestIds: readonly string[],
) {
  if (snapshot.legacy) return {};
  if (snapshot.stateError !== null)
    return { framework_state_error: snapshot.stateError };
  const { run_cursor, run_request_ids } = request.arguments;
  requireFixture(
    run_cursor === undefined ||
      (Number.isSafeInteger(run_cursor) && Number(run_cursor) > 0 &&
        Array.isArray(run_request_ids) && run_request_ids.every((id) => typeof id === "string")),
    `${request.action} requires the original Run request IDs on a continuation`,
  );
  const requested = [...new Set(Array.isArray(run_request_ids) ? run_request_ids as string[] : visibleRequestIds)].sort();
  const serverRequestIds = new Map([
    ["confirm", messageId(1)],
    ["input", messageId(2)],
    ["long", messageId(3)],
  ]);
  const runList = snapshot.runs.map((run, index) => ({
    sequence: index + 1,
    run: {
      ...run,
      run_handle: runHandle(scope, run.run_id),
      request_id: scope === threadId ? (serverRequestIds.get(run.request_id) ?? run.request_id) : run.request_id,
    },
  })).reverse().filter(({ sequence, run }) =>
    (run_cursor === undefined || sequence < Number(run_cursor)) &&
    (!run.terminal || requested.includes(run.request_id)),
  );
  const page = runList.slice(0, snapshot.runPageSize);
  return {
    framework_runs: page.map(({ run }) => run),
    runs_next_cursor: page.length < runList.length ? (page.at(-1)?.sequence ?? null) : null,
    run_request_ids: requested,
  };
}

function runHandle(scope: string, runId: string) {
  return `fixture-run-handle:${scope}:${runId}`;
}

function serverWireMessage({
  content: storedContent,
  response_id,
  response_ordinal,
  response_segment_count,
  response_delivery_status,
  response_error_code,
  files,
  ...message
}: ServerConversationHistoryMessage) {
  const parts: FrameworkOutputMetadata = response_id === undefined ? {} : {
    response_id,
    ...(response_ordinal === undefined ? {} : { response_ordinal }),
    ...(response_segment_count === undefined ? {} : { response_segment_count }),
    ...(response_delivery_status === undefined ? {} : { response_delivery_status }),
    ...(response_error_code === undefined ? {} : { response_error_code }),
  };
  return {
    message,
    content: storedContent ?? {
      version: 1,
      parts: [{ kind: "text" as const, part_id: `legacy-${message.message_id}`, text: message.body_text }],
    },
    parts,
  };
}

async function invoke(
  request: WorkspaceRemoteCapabilityInvokeRequest,
): Promise<WorkspaceRemoteCapabilityInvokeResult> {
  calls.push(structuredClone(request));
  const args = request.arguments;
  const framework = request.action.startsWith("framework.");
  requireFixture(
    request.workspace_id === workspaceId && request.content_id === (framework ? "framework.beichen" : "server.conversation"),
    `${request.action} selected the wrong workspace/capability`,
  );
  const mutation = ["framework.send", "framework.respond", "framework.cancel", "conversation.framework_respond",
    "conversation.framework_cancel", "conversation.read_update", "conversation.presence_update"].includes(request.action);
  requireFixture(mutation
    ? request.effect === "mutation" && typeof request.idempotency_key === "string" &&
      /^[a-f0-9]{32}$/u.test(request.idempotency_key) && args.mutation_id === request.idempotency_key
    : request.effect === "read_only" && request.idempotency_key == null,
  `${request.action} mismatched effect or original mutation key`);
  if (framework && request.action !== "framework.profile") {
    requireFixture(args.conversation_id === personalConversationId || args.conversation_id === replacementConversationId,
      `${request.action} missing the authenticated framework conversation ID`);
  }
  if (
    request.effect === "read_only" &&
    nextReadFailure?.action === request.action
  ) {
    const failure = nextReadFailure;
    nextReadFailure = null;
    throw new DesktopRuntimeError(failure.code, "network-fixture");
  }
  let data: unknown;
  switch (request.action) {
    case "framework.profile":
    case "conversation.framework_profile":
      data = {
        enabled: true,
        display_name: "北辰",
        member_id: frameworkId,
        revision: 1,
      };
      break;
    case "framework.messages":
    case "framework.content_messages_v1": {
      const scope = String(args.conversation_id);
      const history = [
        ...snapshot.personalMessages,
        ...[...acceptedSends.values()].filter((message) => message.session_id === scope),
      ];
      const end =
        args.cursor == null
          ? history.length
          : Number(args.cursor) - 1;
      const start = Math.max(0, end - snapshot.pageSize);
      const messages = args.run_cursor == null ? history.slice(start, end) : [];
      data = {
        messages: messages.map(({ content: storedContent, ...message }) => ({
          ...message,
          session_id: message.session_id ?? scope,
          ...(request.action === "framework.messages" ? {} : {
            content: storedContent ?? content(message.message_id, message.text),
          }),
        })),
        next_cursor: args.run_cursor == null && start > 0 ? start + 1 : null,
        ...(args.cursor == null ? statePage(request, scope, messages.flatMap((message) =>
          message.request_id === undefined ? [] : [message.request_id])) : {}),
      };
      break;
    }
    case "conversation.content_capabilities":
      data = { capabilities: contentCapabilities };
      break;
    case "conversation.file_capabilities_v1":
      data = { capabilities: fileCapabilities };
      break;
    case "conversation.file_metadata_v1": {
      const conversationId = args.conversation_id;
      const messageIds = args.message_ids;
      requireFixture(conversationId === threadId && Array.isArray(messageIds) && messageIds.every((id) =>
        snapshot.serverMessages.some((message) => message.message_id === id && message.thread_id === conversationId)),
      "file metadata requested rows outside the selected source conversation");
      const metadata: ConversationFileMetadataPageV1 = { version: 1, conversation_id: conversationId, messages: [] };
      data = { metadata };
      break;
    }
    case "conversation.directory":
      data = {
        directory: {
          public_history_visibility: "all_active_members",
          members: [
            {
              member_id: selfId,
              display_name: "我",
              role_id: "member",
              role_label: "成员",
              is_self: true,
              presence: null,
            },
            {
              member_id: frameworkId,
              display_name: "北辰",
              role_id: "framework",
              role_label: "Beichen",
              is_self: false,
              presence: null,
            },
          ],
          next_after_member_id: null,
        },
      };
      break;
    case "conversation.threads_list":
      data = {
        thread_page: {
          threads: [thread(), thread(true)],
          snapshot_workspace_event_sequence:
            thread().latest_workspace_event_sequence,
          next_before_workspace_event_sequence: null,
          next_before_thread_id: null,
        },
      };
      break;
    case "conversation.messages_list":
    case "conversation.content_messages_list_v1": {
      requireFixture(args.thread_id === threadId || args.thread_id === publicThreadId,
        `${request.action} read the wrong thread`);
      const direct = args.thread_id === threadId;
      const eligible = direct
        ? snapshot.serverMessages.filter(
            (message) =>
              args.before_thread_sequence == null ||
              message.thread_sequence < Number(args.before_thread_sequence),
          )
        : [];
      const start = Math.max(
        0,
        eligible.length - Math.min(Number(args.limit ?? 60), snapshot.pageSize),
      );
      const messages = args.run_cursor == null ? eligible.slice(start) : [];
      const wire = messages.map(serverWireMessage);
      const selector = {
        thread_id: args.thread_id,
        next_before_thread_sequence:
          args.run_cursor == null && start > 0 ? (messages[0]?.thread_sequence ?? null) : null,
      };
      const contentPage: ServerConversationContentMessagePageV1 = {
        version: 1,
        ...selector,
        messages: wire.map(({ message, content }) => ({ message, content })),
      };
      const pageMessageParts = Object.fromEntries(wire.flatMap(({ message, parts }) =>
        parts.response_id === undefined ? [] : [[message.message_id, parts]],
      ));
      data = {
        ...(request.action === "conversation.messages_list" ? {
          message_page: { ...selector, messages: wire.map(({ message, parts }) => ({ ...message, ...parts })) },
        } : {
          content_message_page: contentPage,
          ...(Object.keys(pageMessageParts).length === 0 ? {} : { message_parts: pageMessageParts }),
        }),
        ...(direct && args.before_thread_sequence == null
          ? statePage(request, threadId, messages.map((message) => message.message_id))
          : {}),
      };
      break;
    }
    case "conversation.read_update":
      requireFixture(args.thread_id === threadId && Number.isSafeInteger(args.last_read_thread_sequence) &&
        Number(args.last_read_thread_sequence) > 0 && Number(args.last_read_thread_sequence) <= thread().latest_thread_sequence,
      "read acknowledgement cannot advance another thread or unread source rows");
      lastRead = Math.max(lastRead, Number(args.last_read_thread_sequence));
      data = {
        result: {
          thread_id: args.thread_id,
          last_read_thread_sequence: lastRead,
        },
      };
      break;
    case "conversation.presence_update":
      data = { result: { member_id: selfId, presence: null } };
      break;
    case "framework.respond":
    case "conversation.framework_respond":
    case "framework.cancel":
    case "conversation.framework_cancel": {
      const cancel = request.action.endsWith("cancel");
      const scope = framework ? String(args.conversation_id) : threadId;
      const run = snapshot.runs.find((item) => item.run_id === args.run_id);
      requireFixture((framework || args.thread_id === threadId) && run !== undefined && !run.terminal &&
        args.run_handle === runHandle(scope, run.run_id), `${request.action} acted on an unrelated Run`);
      requireFixture(cancel ? args.interaction_id === undefined :
        run.interaction !== null && args.interaction_id === run.interaction.interaction_id && args.kind === run.interaction.kind,
      `${request.action} used a stale or unrelated interaction`);
      snapshot = {
        ...snapshot,
        runs: snapshot.runs.map((run) =>
          run.run_id !== args.run_id
            ? run
            : {
                ...run,
                status:
                  cancel || args.decision === "reject" ? "cancelled" : "queued",
                revision: run.revision + 1,
                interaction: null,
                terminal: cancel || args.decision === "reject",
                delivery_status:
                  cancel || args.decision === "reject"
                    ? "delivered"
                    : "pending",
              },
        ),
      };
      data = { accepted: true, run_id: args.run_id };
      break;
    }
    case "framework.send": {
      const key = String(args.mutation_id);
      const scope = String(args.conversation_id);
      requireFixture(typeof args.text === "string" && args.text.trim().length > 0, "invalid framework send text");
      const previous = acceptedSends.get(key);
      requireFixture(previous === undefined || (previous.text === args.text && previous.session_id === scope),
        "framework send reused a key for different content or scope");
      if (previous === undefined) {
        acceptedSends.set(key, {
          message_id: `accepted:${key}`,
          request_id: `accepted:${key}`,
          session_id: scope,
          role: "user",
          text: args.text,
          created_at_unix_ms: timestamp + 20 + acceptedSends.size,
        });
      }
      if (sentThroughWithLostReceipt) {
        sentThroughWithLostReceipt = false;
        throw new DesktopRuntimeError("beichen.request_timed_out", "network-fixture");
      }
      data = { accepted: true, duplicate: previous !== undefined };
      break;
    }
    default:
      requireFixture(false, `Unsupported fixture action: ${request.action}`);
  }
  const result = structuredClone({
    content_id: request.content_id,
    action: request.action,
    data,
  });
  if (request.action === nextDeferredAction) {
    nextDeferredAction = null;
    await new Promise<void>((resolve) => deferredReads.push(resolve));
  }
  return result;
}

const invokeCommand: AuthenticatedServerCommandInvoker = async <
  TRequest,
  TResponse,
>(
  tauri: string,
  protocol: string,
  payload: TRequest,
): Promise<TResponse> => {
  requireFixture(tauri === "workspace_remote_capability_invoke" && protocol === "workspace.remote_capability.invoke",
    `Unsupported fixture IPC: ${tauri} (${protocol})`);
  return (await invoke(payload as WorkspaceRemoteCapabilityInvokeRequest)) as TResponse;
};
const serverPage: WorkspacePageDeclaration = {
  schema_version: 1,
  workspace_id: workspaceId,
  display_name: "隔离服务器",
  kind: "server",
  fixed_modules: [
    {
      module_id: "server.conversation",
      display_name: "对话",
      kind: "conversation",
      availability: "available",
      service_mode: "workspace_service",
    },
  ],
  components: [],
  missing_components: [],
};

declare global {
  interface Window {
    networkConversationTest: {
      calls: WorkspaceRemoteCapabilityInvokeRequest[];
      violations: string[];
      setSurface: (surface: "personal" | "server") => void;
      setActive: (active: boolean) => void;
      setSnapshot: (next: Partial<NetworkSnapshot>) => void;
      getSnapshot: () => NetworkSnapshot;
      resumeConnection: () => void;
      replaceRuntime: (switchConversation?: boolean) => void;
      resetCalls: () => void;
      loseNextSendReceipt: () => void;
      failNextRead: (action: string, code: string) => void;
      deferNextRead: (action: string) => void;
      releaseReads: () => void;
      pendingReads: () => number;
      lastVisible: ConversationVisibleView | null;
    };
  }
}

function Fixture() {
  const [surface, setSurface] = useState<"personal" | "server">("personal");
  const [active, setActive] = useState(true);
  const [conversationId, setConversationId] = useState(personalConversationId);
  const [runtimes, setRuntimes] = useState(() =>
    createAuthenticatedServerRuntimeBundle("network-fixture", invokeCommand),
  );
  window.networkConversationTest = {
    calls,
    violations,
    setSurface,
    setActive,
    setSnapshot: (next) => {
      snapshot = { ...snapshot, ...next };
    },
    getSnapshot: () => structuredClone(snapshot),
    resumeConnection: () => runtimes.remoteCapability.connectionState?.resume(workspaceId),
    replaceRuntime: (switchConversation = false) => {
      if (switchConversation) setConversationId(replacementConversationId);
      setRuntimes(
        createAuthenticatedServerRuntimeBundle(
          "network-fixture",
          invokeCommand,
        ),
      );
    },
    resetCalls: () => {
      calls.length = 0;
    },
    failNextRead: (action, code) => {
      nextReadFailure = { action, code };
    },
    loseNextSendReceipt: () => { sentThroughWithLostReceipt = true; },
    deferNextRead: (action) => {
      nextDeferredAction = action;
    },
    releaseReads: () => {
      for (const release of deferredReads.splice(0)) release();
    },
    pendingReads: () => deferredReads.length,
    lastVisible: window.networkConversationTest?.lastVisible ?? null,
  };
  const observe = (view: ConversationVisibleView | null) => {
    window.networkConversationTest.lastVisible = view;
  };
  return (
    <div style={{ height: "620px", width: "760px" }}>
      {surface === "personal" ? (
        <RemoteBeichenConversation
          runtime={runtimes.remoteCapability}
          workspaceId={workspaceId}
          conversationId={conversationId}
          active={active}
          onVisibleMessages={observe}
          visibleMessageOwnership={{
            viewerOwnerId: selfId,
            selfAuthorId: selfId,
            assistantAuthorId: frameworkId,
          }}
        />
      ) : (
        <ConversationSurface
          active={active}
          beichenConversation={null}
          beichenEnabled={false}
          assistantName="北辰"
          assistantAvatar={null}
          serverRuntimes={runtimes}
          workspacePage={serverPage}
          onVisibleMessages={observe}
        />
      )}
    </div>
  );
}

const root = document.getElementById("root");
if (root === null) throw new Error("Missing network fixture root");
createRoot(root).render(<Fixture />);
