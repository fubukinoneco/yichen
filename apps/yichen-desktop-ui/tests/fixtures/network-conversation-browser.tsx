import { useState } from "react";
import { createRoot } from "react-dom/client";
import type {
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
  FrameworkRun,
} from "../../src/platform/framework-conversation-runtime.js";
import { DesktopRuntimeError } from "../../src/platform/ipc-client.js";
import type { ServerConversationHistoryMessage } from "../../src/platform/server-conversation-runtime.js";
import "../../src/styles.css";
import { frameworkRun } from "./framework-run.js";

const workspaceId = "a".repeat(32);
const selfId = "1".repeat(32);
const frameworkId = "f".repeat(32);
const threadId = "c".repeat(32);
const publicThreadId = "d".repeat(32);
const messageId = (sequence: number) => sequence.toString(16).padStart(32, "0");
const timestamp = 1_800_000_000_000;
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
    text: "完整长回复",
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
let nextReadFailure: { action: string; code: string } | null = null;
let nextDeferredAction: string | null = null;
const deferredReads: Array<() => void> = [];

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
  server: boolean,
) {
  const args = request.arguments as { run_cursor?: number };
  if (snapshot.legacy) return {};
  if (snapshot.stateError !== null)
    return { framework_state_error: snapshot.stateError };
  const start = args.run_cursor ?? 0;
  const end = start + snapshot.runPageSize;
  const requestIds = new Map([
    ["confirm", messageId(1)],
    ["input", messageId(2)],
    ["long", messageId(3)],
  ]);
  const runList = server
    ? snapshot.runs.map((run) => ({
        ...run,
        request_id: requestIds.get(run.request_id) ?? run.request_id,
      }))
    : snapshot.runs;
  return {
    framework_runs: runList.slice(start, end),
    runs_next_cursor: end < runList.length ? end : null,
    run_request_ids: runList.map((run) => run.request_id),
  };
}

async function invoke(
  request: WorkspaceRemoteCapabilityInvokeRequest,
): Promise<WorkspaceRemoteCapabilityInvokeResult> {
  calls.push(structuredClone(request));
  if (
    request.effect === "read_only" &&
    nextReadFailure?.action === request.action
  ) {
    const failure = nextReadFailure;
    nextReadFailure = null;
    throw new DesktopRuntimeError(failure.code, "network-fixture");
  }
  const args = request.arguments as Record<string, unknown>;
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
    case "framework.messages": {
      const end =
        args.cursor == null
          ? snapshot.personalMessages.length
          : Number(args.cursor) - 1;
      const start = Math.max(0, end - snapshot.pageSize);
      data = {
        messages:
          args.run_cursor == null
            ? snapshot.personalMessages.slice(start, end)
            : [],
        next_cursor: args.run_cursor == null && start > 0 ? start + 1 : null,
        ...(args.cursor == null ? statePage(request, false) : {}),
      };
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
    case "conversation.messages_list": {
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
      data = {
        message_page: {
          thread_id: args.thread_id,
          messages,
          next_before_thread_sequence:
            args.run_cursor == null && start > 0
              ? messages[0]?.thread_sequence
              : null,
        },
        ...(direct && args.before_thread_sequence == null
          ? statePage(request, true)
          : { framework_runs: [], runs_next_cursor: null }),
      };
      break;
    }
    case "conversation.read_update":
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
    case "framework.send":
      data = { accepted: true };
      break;
    default:
      throw new Error(`Unsupported fixture action: ${request.action}`);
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
  _tauri: string,
  _protocol: string,
  payload: TRequest,
): Promise<TResponse> =>
  (await invoke(
    payload as WorkspaceRemoteCapabilityInvokeRequest,
  )) as TResponse;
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
      setSurface: (surface: "personal" | "server") => void;
      setActive: (active: boolean) => void;
      setSnapshot: (next: Partial<NetworkSnapshot>) => void;
      getSnapshot: () => NetworkSnapshot;
      replaceRuntime: () => void;
      resetCalls: () => void;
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
  const [runtimes, setRuntimes] = useState(() =>
    createAuthenticatedServerRuntimeBundle("network-fixture", invokeCommand),
  );
  window.networkConversationTest = {
    calls,
    setSurface,
    setActive,
    setSnapshot: (next) => {
      snapshot = { ...snapshot, ...next };
    },
    getSnapshot: () => structuredClone(snapshot),
    replaceRuntime: () =>
      setRuntimes(
        createAuthenticatedServerRuntimeBundle(
          "network-fixture",
          invokeCommand,
        ),
      ),
    resetCalls: () => {
      calls.length = 0;
    },
    failNextRead: (action, code) => {
      nextReadFailure = { action, code };
    },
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
