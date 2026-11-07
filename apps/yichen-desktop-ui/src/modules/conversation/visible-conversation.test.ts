import assert from "node:assert/strict";
import test from "node:test";
import type {
  ServerConversationMessage,
  ServerConversationThreadSummary,
} from "../../../../../.tmp/yichen-contracts/index.js";
import {
  type AiConversationMessage,
  initialAiFloatingState,
} from "../../ai/ai-floating-state.js";
import {
  projectVisibleAiConversation,
  projectVisibleRemoteBeichenConversation,
  projectVisibleServerConversation,
  sameVisibleConversation,
} from "./visible-conversation.js";

const ownership = {
  viewerOwnerId: "person-a",
  selfAuthorId: "owner",
  assistantAuthorId: "beichen",
};
const thread = (
  kind: "direct" | "public_room",
  id = "current",
): ServerConversationThreadSummary => ({
  thread_id: id,
  kind,
  display_name: "当前会话",
  peer_member_id: kind === "direct" ? "peer" : null,
  peer_role_id: null,
  peer_role_label: null,
  latest_thread_sequence: 4,
  latest_workspace_event_sequence: 4,
  last_read_thread_sequence: 0,
  unread_count: 4,
  last_message_preview: "",
  updated_at_unix_ms: 4,
});
const message = (
  id: string,
  author: string,
  threadId = "current",
): ServerConversationMessage => ({
  message_id: id,
  thread_id: threadId,
  author_member_id: author,
  author_display_name: author,
  author_role_id: "member",
  author_role_label: "成员",
  author_role_kind: "member",
  reply_to_message_id: null,
  body_text: `${id}-body`,
  thread_sequence: Number(id) || 1,
  workspace_event_sequence: 1,
  created_at_unix_ms: 1,
});
const aiMessage = (
  id: string,
  role: "user" | "assistant" | "system",
): AiConversationMessage => ({
  id,
  requestId: id,
  role,
  blocks: [{ kind: "text", text: `${id}-body` }],
  attachments: [],
});

test("local task-boundary audit history is not projected as personal assistant speech", () => {
  const view = projectVisibleAiConversation({
    active: true, workspaceId: "workspace-a", ownership,
    state: {
      ...initialAiFloatingState, historyScope: "person-a", activeSessionId: "selected-session",
      conversationView: "conversation", messages: [
        aiMessage("assistant-result", "assistant"), aiMessage("local-audit", "system"),
      ],
    },
  });
  assert.deepEqual(view?.latestMessages.map((item) => item.id), ["assistant-result"]);
  assert.equal(JSON.stringify(view).includes("local-audit"), false);
});

test("visible direct conversation contains only current self and peer, latest once per author", () => {
  const view = projectVisibleServerConversation({
    active: true,
    workspaceId: "workspace",
    selfMemberId: "self",
    thread: thread("direct"),
    messages: [
      message("1", "self"),
      message("2", "peer"),
      message("3", "self"),
      message("4", "stranger"),
      message("5", "peer", "another-private"),
    ],
  });
  assert.equal(view?.scope, "direct");
  assert.equal(view?.viewerOwnerId, "self");
  assert.equal(view?.peerMemberId, "peer");
  assert.deepEqual(
    view?.latestMessages.map((item) => [
      item.id,
      item.authorId,
      item.direction,
      item.isSelf,
    ]),
    [
      ["2", "peer", "incoming", false],
      ["3", "self", "outgoing", true],
    ],
  );
  assert.equal(JSON.stringify(view).includes("another-private"), false);
  assert.equal(JSON.stringify(view).includes("stranger"), false);
});

test("public projection is selected-thread-only, preserves canonical AI authors and is bounded", () => {
  const messages = Array.from({ length: 45 }, (_, index) =>
    message(String(index + 1), `author-${index}`),
  );
  messages.push(message("46", "framework-canonical-id"));
  const view = projectVisibleServerConversation({
    active: true,
    workspaceId: "workspace",
    selfMemberId: "self",
    thread: thread("public_room"),
    messages,
  });
  assert.equal(view?.latestMessages.length, 32);
  assert.equal(view?.latestMessages.at(-1)?.authorId, "framework-canonical-id");
  assert.equal(view?.scope, "public_room");
  assert.equal(view?.peerMemberId, null);
});

test("server speech binds the verified framework member without rewriting public message authors", () => {
  const frameworkMessage = {
    ...message("1", "framework-real-member"),
    author_display_name: "北辰",
    author_role_id: "framework",
    author_role_kind: "custom" as const,
  };
  const options = {
    active: true,
    workspaceId: "workspace",
    selfMemberId: "self",
    thread: thread("public_room"),
    messages: [frameworkMessage],
  };
  const view = projectVisibleServerConversation({
    ...options,
    assistantAuthorId: "framework-real-member",
  });
  assert.equal(view?.assistantAuthorId, "framework-real-member");
  assert.equal(view?.latestMessages[0]?.authorId, "framework-real-member");
  assert.equal(view?.latestMessages[0]?.authorName, "北辰");
  const unbound = projectVisibleServerConversation(options);
  assert.equal(unbound?.assistantAuthorId, undefined);
  assert.equal(
    unbound !== null && Object.hasOwn(unbound, "assistantAuthorId"),
    false,
  );
  assert.equal(unbound?.latestMessages[0]?.authorId, "framework-real-member");
});

test("framework binding does not authorize virtual or third-party authors in a direct thread", () => {
  const view = projectVisibleServerConversation({
    active: true,
    workspaceId: "workspace",
    selfMemberId: "self",
    assistantAuthorId: "framework-real-member",
    thread: { ...thread("direct"), peer_member_id: "framework-real-member" },
    messages: [
      message("1", "self"),
      message("2", "framework-real-member"),
      message("3", "beichen:server"),
      message("4", "another-framework"),
    ],
  });
  assert.equal(view?.assistantAuthorId, "framework-real-member");
  assert.equal(view?.peerMemberId, "framework-real-member");
  assert.deepEqual(
    view?.latestMessages.map((item) => item.authorId),
    ["self", "framework-real-member"],
  );
  assert.equal(JSON.stringify(view).includes("beichen:server"), false);
  assert.equal(JSON.stringify(view).includes("another-framework"), false);
});

test("framework binding changes invalidate the visible context even when messages are unchanged", () => {
  const view = projectVisibleServerConversation({
    active: true,
    workspaceId: "workspace",
    selfMemberId: "self",
    assistantAuthorId: "framework-real-member",
    thread: thread("public_room"),
    messages: [message("1", "framework-real-member")],
  });
  assert.ok(view);
  assert.equal(
    sameVisibleConversation(view, {
      ...view,
      assistantAuthorId: "framework-real-member",
    }),
    true,
  );
  assert.equal(
    sameVisibleConversation(view, {
      ...view,
      assistantAuthorId: "framework-new-member",
    }),
    false,
  );
  const { assistantAuthorId: _assistantAuthorId, ...unbound } = view;
  assert.equal(sameVisibleConversation(view, unbound), false);
});

test("hidden, unavailable, unmapped and switched conversation contexts do not expose old data", () => {
  const base = {
    active: true,
    workspaceId: "workspace",
    selfMemberId: "self",
    thread: thread("direct"),
    messages: [message("1", "peer")],
  };
  assert.equal(
    projectVisibleServerConversation({ ...base, active: false }),
    null,
  );
  assert.equal(
    projectVisibleServerConversation({ ...base, selfMemberId: null }),
    null,
  );
  assert.equal(
    projectVisibleServerConversation({ ...base, thread: null }),
    null,
  );
  assert.equal(
    projectVisibleServerConversation({
      ...base,
      thread: { ...thread("direct"), peer_member_id: null },
    }),
    null,
  );
  assert.deepEqual(
    projectVisibleServerConversation({
      ...base,
      thread: thread("direct", "new-thread"),
    })?.latestMessages,
    [],
  );
});

test("personal AI observer exposes only own selected session text, never progress, tools or attachments", () => {
  const answer: AiConversationMessage = {
    ...aiMessage("answer", "assistant"),
    blocks: [
      { kind: "text", text: "已显示的答复" },
      {
        kind: "progress",
        progress: {
          id: "secret-tool",
          kind: "tool_result",
          state: "completed",
          label: "private-tool-label",
          detail: "secret-payload",
        },
      },
      {
        kind: "subagent",
        subagent: {
          id: "secret-subagent",
          toolName: "secret-tool",
          task: "secret-task",
          state: "completed",
        },
      },
    ],
  };
  const state = {
    ...initialAiFloatingState,
    historyScope: "person-a",
    activeSessionId: "selected-session",
    conversationView: "conversation" as const,
    messages: [aiMessage("question", "user"), answer],
    assistantName: "北辰",
  };
  const view = projectVisibleAiConversation({
    active: true,
    workspaceId: "workspace-a",
    ownership,
    state,
  });
  assert.equal(view?.threadId, "selected-session");
  assert.deepEqual(
    view?.latestMessages.map((item) => [item.authorId, item.body]),
    [
      ["owner", "question-body"],
      ["beichen", "已显示的答复"],
    ],
  );
  assert.equal(JSON.stringify(view).includes("secret"), false);
  assert.equal(
    projectVisibleAiConversation({
      active: true,
      workspaceId: "workspace-a",
      ownership: undefined,
      state,
    }),
    null,
  );
  assert.equal(
    projectVisibleAiConversation({
      active: true,
      workspaceId: "workspace-a",
      ownership,
      state: { ...state, historyScope: "person-b" },
    }),
    null,
  );
  assert.equal(
    projectVisibleAiConversation({
      active: true,
      workspaceId: "workspace-a",
      ownership,
      state: { ...state, conversationView: "list" },
    }),
    null,
  );
});

test("personal AI streaming and queued assistant outputs are not promoted into finished speech", () => {
  const state = {
    ...initialAiFloatingState,
    historyScope: "person-a",
    activeSessionId: "selected-session",
    conversationView: "conversation" as const,
    messages: [
      aiMessage("finished", "assistant"),
      aiMessage("question", "user"),
      aiMessage("stream", "assistant"),
    ],
    activeRequestId: "stream",
  };
  const options = {
    active: true,
    workspaceId: "workspace-a",
    ownership,
    state,
  };
  assert.deepEqual(
    projectVisibleAiConversation(options)?.latestMessages.map(
      (item) => item.id,
    ),
    ["finished", "question"],
  );
  assert.deepEqual(
    projectVisibleAiConversation({
      ...options,
      state: { ...state, activeRequestId: null, pendingRequestIds: ["stream"] },
    })?.latestMessages.map((item) => item.id),
    ["finished", "question"],
  );
  assert.deepEqual(
    projectVisibleAiConversation({
      ...options,
      state: { ...state, activeRequestId: null },
    })?.latestMessages.map((item) => item.id),
    ["question", "stream"],
  );
});

test("trusted-device observer never adds entry-device identity and filters other framework sessions", () => {
  const view = projectVisibleRemoteBeichenConversation({
    active: true,
    workspaceId: "workspace-a",
    ownership,
    assistantName: "A北辰",
    messages: [
      {
        message_id: "old",
        session_id: "other",
        role: "assistant",
        text: "other-session-secret",
        created_at_unix_ms: 1,
      },
      {
        message_id: "question",
        session_id: "selected",
        role: "user",
        text: "A提问",
        created_at_unix_ms: 2,
      },
      {
        message_id: "answer",
        session_id: "selected",
        role: "assistant",
        text: "A答复",
        created_at_unix_ms: 3,
      },
    ],
  });
  assert.equal(view?.workspaceId, "workspace-a");
  assert.equal(view?.viewerOwnerId, "person-a");
  assert.equal(view?.threadId, "selected");
  assert.deepEqual(
    view?.latestMessages.map((item) => item.authorId),
    ["owner", "beichen"],
  );
  assert.equal(JSON.stringify(view).includes("other-session-secret"), false);
});

test("visible conversation equality distinguishes ownership, thread, direction and actual text without serializing payload", () => {
  const view = projectVisibleServerConversation({
    active: true,
    workspaceId: "workspace",
    selfMemberId: "self",
    thread: thread("direct"),
    messages: [message("1", "peer")],
  });
  assert.notEqual(view, null);
  if (view === null) return;
  assert.equal(
    sameVisibleConversation(view, {
      ...view,
      latestMessages: [...view.latestMessages],
    }),
    true,
  );
  assert.equal(
    sameVisibleConversation(view, { ...view, workspaceId: "other" }),
    false,
  );
  assert.equal(
    sameVisibleConversation(view, { ...view, viewerOwnerId: "other-viewer" }),
    false,
  );
  assert.equal(
    sameVisibleConversation(view, { ...view, threadId: "other-thread" }),
    false,
  );
  assert.equal(sameVisibleConversation(view, null), false);
  assert.equal(sameVisibleConversation(undefined, undefined), true);
  const first = view.latestMessages[0];
  assert.notEqual(first, undefined);
  if (first === undefined) return;
  assert.equal(
    sameVisibleConversation(view, {
      ...view,
      latestMessages: [{ ...first, body: "changed" }],
    }),
    false,
  );
});
