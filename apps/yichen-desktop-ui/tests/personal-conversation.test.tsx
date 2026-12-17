import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import type { WorkspaceRemoteCapabilityInvokeRequest } from "../../../.tmp/yichen-contracts/index.js";
import {
  PersonalConversationSurface,
  PersonalConversationWorkspace,
  localRelatedConversation,
} from "../src/modules/conversation/personal-conversation.js";
import { readPersonalGroups } from "../src/modules/conversation/personal-conversation-groups.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import {
  createPersonalConversationRuntime,
  mergePersonalMessages,
  mergePersonalMessageWindow,
  type PersonalConversationAuthor,
  type PersonalConversationContact,
  type PersonalConversationGroupIntent,
  type PersonalConversationIntent,
  type PersonalConversationMessage,
  personalConversationError,
  personalParticipantKey,
  reconcilePersonalContentPending,
  reconcilePersonalGroupPending,
  reconcilePersonalPending,
  reconcilePersonalFilePending,
} from "../src/platform/personal-conversation-runtime.js";
import { conversationFileLegacyBody, type ConversationFileAttachmentV1 } from "../src/platform/conversation-media-runtime.js";
import { composeHumanConversationContent, conversationContentLegacyBody } from "../src/platform/conversation-content.js";

const workspace = "1".repeat(32);
const conversation = "2".repeat(32);
const mutation = "3".repeat(32);
const fence = "9".repeat(64);
const human: PersonalConversationAuthor = {
  actor_id: "a".repeat(64),
  actor_kind: "human",
  display_name: "Synthetic Human",
  source_device_id: "b".repeat(32),
  source_workspace_id: workspace,
  avatar_data_url: null,
};
const ai: PersonalConversationContact = {
  actor_id: "c".repeat(32),
  actor_kind: "ai",
  display_name: "Synthetic AI",
  source_device_id: "d".repeat(32),
  source_workspace_id: "e".repeat(32),
  conversation_id: "f".repeat(32),
  profile_revision: "1",
};
const published: PersonalConversationMessage = {
  message_id: "4".repeat(32),
  mutation_id: mutation,
  conversation_id: conversation,
  body: "synthetic message",
  created_at_ms: 1_800_000_000_000,
  author: human,
};
const intent: PersonalConversationIntent = {
  request: {
    conversation_id: conversation,
    mutation_id: mutation,
    body: published.body,
    author: human,
  },
  created_at_ms: published.created_at_ms,
};
const file: ConversationFileAttachmentV1 = {
  display_name: "notes.txt",
  file_ref: { version: 1, file_id: "6".repeat(32), sha256: "7".repeat(64), byte_length: 0, mime_type: "text/plain" },
};

function runtimeFixture(
  handler: (
    request: WorkspaceRemoteCapabilityInvokeRequest,
  ) => unknown | Promise<unknown>,
  options: Readonly<{ nativeAuthor?: unknown; remote?: boolean; beforeContext?: () => void }> = {},
) {
  const calls: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const runtime = createPersonalConversationRuntime(
    async <TRequest, TResponse>(
      tauri: string,
      protocol: string,
      raw: TRequest,
    ) => {
      assert.equal(tauri, "personal_conversation_invoke");
      assert.equal(protocol, "conversation.personal.invoke");
      const request = raw as WorkspaceRemoteCapabilityInvokeRequest;
      calls.push(request);
      if (request.action === "personal.context") options.beforeContext?.();
      const data =
        request.action === "personal.context"
          ? {
              workspace_id: request.workspace_id,
              binding_fence: fence,
              native_author: options.nativeAuthor ?? human,
              can_manage_groups: !(options.remote ?? false),
            }
          : await handler(request);
      return {
        content_id: "conversation.personal",
        action: request.action,
        data,
      } as TResponse;
    },
  );
  return { runtime, calls };
}

test("file pending recovery checks only the frozen original receipt and never publishes", async () => {
  const fingerprint = "8".repeat(64);
  const fileBody = conversationFileLegacyBody("notes", [file]);
  const fileIntent = { request: { version: 1, request: { ...intent.request, body: fileBody }, files: [file] },
    request_fingerprint: fingerprint, created_at_ms: published.created_at_ms };
  for (const status of ["published", "not_found", "unknown"] as const) {
    const { runtime, calls } = runtimeFixture((request) => {
      if (request.action === "personal.pending") return { intents: [], group_intents: [], file_intents: [fileIntent] };
      assert.equal(request.action, "pdi.file_receipt_v1");
      assert.deepEqual(request.arguments, { mutation_id: mutation, request_fingerprint: fingerprint, expected_binding: fence });
      if (status === "unknown") throw new Error("connection lost");
      return { version: 1, status, mutation_id: mutation, request_fingerprint: fingerprint,
        ...(status === "published" ? { message: { ...published, body: fileBody }, files: [file] } : {}) };
    });
    const result = await reconcilePersonalFilePending(runtime, workspace);
    assert.equal(result.published.length, status === "published" ? 1 : 0);
    assert.equal(result.unresolved.length, status === "published" ? 0 : 1);
    assert.deepEqual(calls.map((call) => call.action), ["personal.context", "personal.pending", "pdi.file_receipt_v1"]);
    assert.ok(calls.every((call) => call.effect === "read_only"));
  }
});

test("display-cache reads stay native and cannot become an AI or PDI mutation", async () => {
  const calls: Array<{ tauri: string; protocol: string; payload: unknown }> = [];
  const runtime = createPersonalConversationRuntime(async <TRequest, TResponse>(tauri: string, protocol: string, payload: TRequest) => {
    calls.push({ tauri, protocol, payload });
    return { version: 1, binding_fence: fence, messages: [{ ...published, files: [file] }], anchor_message_id: published.message_id } as TResponse;
  });
  assert.ok(runtime.readDisplayCache);
  const cache = await runtime.readDisplayCache(workspace, conversation);
  assert.equal(cache.messages[0]?.message_id, published.message_id);
  assert.deepEqual(cache.messages[0]?.files, [file]);
  assert.deepEqual(calls, [{ tauri: "remote_human_display_cache_read", protocol: "remote_human.display_cache_read",
    payload: { source_kind: "personal", workspace_id: workspace, conversation_id: conversation } }]);
});

test("offline AI rejection is explicit rather than an offline outbox", () => {
  assert.equal(personalConversationError(new DesktopRuntimeError("conversation.target_offline", "conversation")),
    "对方北辰当前未在线，消息未发送；内容已保留。");
  assert.equal(personalConversationError(new DesktopRuntimeError("conversation.files_target_unsupported", "conversation")),
    "当前北辰私聊暂不支持普通附件，内容已保留。");
});

test("startup read and receipt failures do not imply that an operation was sent", () => {
  const unavailable = new DesktopRuntimeError("workspace.business_unavailable", "fixture");
  assert.equal(personalConversationError(unavailable, "read"), "暂时无法读取共享对话。");
  assert.equal(personalConversationError(unavailable, "receipt"), "暂时无法核对共享对话回执。");
  assert.equal(personalConversationError(unavailable), "共享对话暂不可用，未确认的原操作仍保留。");
  const stopped = new DesktopRuntimeError("interconnect.runtime_stopped", "fixture");
  assert.equal(personalConversationError(stopped, "read"), "共享对话服务已停止。");
});

test("native Personal author uses full original principal, never a Server member", async () => {
  const { runtime, calls } = runtimeFixture(() => human);
  assert.deepEqual(await runtime.author(workspace), human);
  assert.deepEqual(calls[0], {
    workspace_id: workspace,
    content_id: "conversation.personal",
    action: "personal.context",
    effect: "read_only",
    arguments: {},
  });
});

test("Personal reads retain canonical directory/history and exact AI source selectors", async () => {
  const { runtime, calls } = runtimeFixture((request) => {
    if (request.action === "pdi.directory")
      return {
        public_conversation_id: conversation,
        directory_revision: "8",
        contacts: [ai],
        next_cursor: null,
      };
    if (request.action === "pdi.history")
      return { messages: [published], next_cursor: "5" };
    return {
      actor_id: ai.actor_id,
      source_device_id: ai.source_device_id,
      source_workspace_id: ai.source_workspace_id,
      revision: "2",
      display_name: "Current AI",
      avatar_data_url: null,
    };
  });
  assert.equal(
    (await runtime.directory(workspace)).contacts[0]?.actor_id,
    ai.actor_id,
  );
  assert.equal(
    (await runtime.history(workspace, conversation)).messages[0]?.author
      .actor_id,
    human.actor_id,
  );
  assert.equal((await runtime.profile(workspace, ai)).avatar_data_url, null);
  assert.deepEqual(calls[3]?.arguments, {
    actor_id: ai.actor_id,
    source_device_id: ai.source_device_id,
    source_workspace_id: ai.source_workspace_id,
    revision: null,
    expected_binding: fence,
  });
  assert.ok(
    calls.every(
      (request) =>
        request.effect === "read_only" && request.idempotency_key === undefined,
    ),
  );
});

test("Personal negotiates presentation once per source and only overlays valid parts on that thread's AI rows", async () => {
  const bot = { ...human, actor_id: ai.actor_id, actor_kind: "ai" as const, source_device_id: ai.source_device_id };
  const originalId = "5".repeat(32);
  const otherId = "6".repeat(32);
  const groupId = "7".repeat(32);
  const head = { ...published, message_id: originalId, author: bot };
  const tail = { ...published, message_id: otherId, author: bot };
  const reply = { ...published, reply_to_message_id: originalId };
  const wrap = (row: PersonalConversationMessage) => ({ message: row, content: composeHumanConversationContent(row.body, []) });
  const part = { response_id: groupId, response_ordinal: 0, response_segment_count: 2, response_delivery_status: "delivered" };
  const { runtime, calls } = runtimeFixture((request) => {
    if (request.action === "pdi.presentation_capabilities_v1")
      return { version: 1, reply_to_message_id: true, message_parts: true };
    assert.equal(request.action, "pdi.presentation_history_v1");
    return { version: 1, next_cursor: "opaque", messages: [head, tail, reply].map(wrap), message_parts: {
      [originalId]: { ...part, body: "never overrides", author: human },
      [otherId]: { ...part, response_ordinal: 2 },
      [reply.message_id]: { ...part, response_ordinal: 1 },
      ["8".repeat(32)]: part,
    } };
  });
  assert.ok(runtime.presentationCapabilities && runtime.presentationHistory);
  const capability = { version: 1, reply_to_message_id: true, message_parts: true };
  assert.deepEqual(await Promise.all([runtime.presentationCapabilities(workspace), runtime.presentationCapabilities(workspace)]), [capability, capability]);
  const page = await runtime.presentationHistory(workspace, conversation, "previous-cursor");
  assert.equal(page.next_cursor, "opaque");
  assert.deepEqual(page.messages.map((entry) => [entry.message_id, entry.response_id, entry.reply_to_message_id]),
    [[originalId, groupId, undefined], [otherId, undefined, undefined], [reply.message_id, undefined, originalId]]);
  assert.equal(page.messages[0]?.body, head.body);
  assert.deepEqual(page.messages[0]?.author, bot);
  assert.deepEqual(calls.map((entry) => entry.action), ["personal.context", "pdi.presentation_capabilities_v1", "pdi.presentation_history_v1"]);
  assert.deepEqual(calls[1]?.arguments, { expected_binding: fence });
  assert.deepEqual(calls[2]?.arguments, { expected_binding: fence, conversation_id: conversation, cursor: "previous-cursor", limit: 40 });
  assert.ok(calls.every((entry) => entry.effect === "read_only"));
  await assert.rejects(runtime.presentationHistory(workspace, "0".repeat(32)), (cause: unknown) =>
    cause instanceof DesktopRuntimeError && cause.code === "conversation.personal.result_invalid");
});

test("old Personal sources remain readable without assuming reply or part support", async () => {
  const { runtime, calls } = runtimeFixture((request) => {
    if (request.action === "pdi.presentation_capabilities_v1")
      throw new DesktopRuntimeError("remote.unsupported_operation", "personal-conversation");
    assert.equal(request.action, "pdi.history");
    return { messages: [published], next_cursor: null };
  });
  assert.ok(runtime.presentationCapabilities);
  assert.equal(await runtime.presentationCapabilities(workspace), null);
  assert.deepEqual(await runtime.history(workspace, conversation), { messages: [published], next_cursor: null });
  assert.equal(await runtime.presentationCapabilities(workspace), null);
  assert.deepEqual(calls.map((entry) => entry.action), ["personal.context", "pdi.presentation_capabilities_v1", "pdi.history"]);
});

test("Personal text, content and file publishes bind the exact same original anchor or refuse the receipt", async () => {
  const anchor = "5".repeat(32);
  const fingerprint = "8".repeat(64);
  const content = composeHumanConversationContent("body", []);
  for (const correct of [true, false]) {
    const expectedReply = correct ? anchor : "6".repeat(32);
    const { runtime, calls } = runtimeFixture((request) => {
      const reply = { ...published, reply_to_message_id: expectedReply };
      const base = { status: "published", mutation_id: mutation };
      if (request.action === "pdi.content_publish_v1") return { ...base, version: 1, request_fingerprint: fingerprint,
        message: { message: { ...reply, body: conversationContentLegacyBody(content) }, content } };
      if (request.action === "pdi.file_publish_v1") return { ...base, version: 1, request_fingerprint: fingerprint,
        message: { ...reply, body: conversationFileLegacyBody("body", [file]) }, files: [file] };
      assert.equal(request.action, "pdi.publish");
      return { ...base, message: reply };
    });
    const write = { conversation_id: conversation, mutation_id: mutation, reply_to_message_id: anchor };
    const promises = [runtime.publish(workspace, { ...write, body: published.body }),
      runtime.publishContent!(workspace, { ...write, content }), runtime.publishFiles!(workspace, { ...write, text: "body", files: [file] })];
    if (correct) assert.ok((await Promise.all(promises)).every((result) => result.status === "published" && result.message.reply_to_message_id === anchor));
    else assert.ok((await Promise.allSettled(promises)).every((result) => result.status === "rejected" && result.reason.code === "conversation.personal.result_invalid"));
    assert.equal(calls.length, 4);
    for (const request of calls.slice(1)) {
      assert.equal(request.arguments.reply_to_message_id, anchor);
      assert.equal(request.arguments.expected_binding, fence);
      assert.equal(request.idempotency_key, mutation);
      assert.equal(Object.hasOwn(request.arguments, "author"), false);
    }
  }
});

test("Personal uncertain replies retain their exact anchor across restart and receipt reconciliation", async () => {
  const anchor = "5".repeat(32), fingerprint = "8".repeat(64);
  const content = composeHumanConversationContent("body", []);
  const original = { ...intent.request, reply_to_message_id: anchor };
  const contentBody = conversationContentLegacyBody(content);
  const fileBody = conversationFileLegacyBody("body", [file]);
  const pendingFields = { request_fingerprint: fingerprint, created_at_ms: published.created_at_ms };
  const { runtime, calls } = runtimeFixture((request) => {
    if (request.action === "personal.pending") return { intents: [{ ...intent, request: original }],
      content_intents: [{ ...pendingFields, request: { version: 1, request: { ...original, body: contentBody }, content } }],
      file_intents: [{ ...pendingFields, request: { version: 1, request: { ...original, body: fileBody }, files: [file] } }] };
    const wrongAnchor = { ...published, reply_to_message_id: "6".repeat(32) };
    const base = { status: "published", mutation_id: mutation };
    const typed = { ...base, version: 1, request_fingerprint: fingerprint };
    if (request.action === "pdi.content_receipt_v1") return { ...typed, message: { message: { ...wrongAnchor, body: contentBody }, content } };
    if (request.action === "pdi.file_receipt_v1") return { ...typed, message: { ...wrongAnchor, body: fileBody }, files: [file] };
    assert.equal(request.action, "pdi.receipt");
    return { ...base, message: wrongAnchor };
  });
  const [plain, rich, attachments] = await Promise.all([reconcilePersonalPending(runtime, workspace),
    reconcilePersonalContentPending(runtime, workspace), reconcilePersonalFilePending(runtime, workspace)]);
  assert.equal(plain.unresolved[0]?.request.reply_to_message_id, anchor);
  assert.equal(rich.unresolved[0]?.request.request.reply_to_message_id, anchor);
  assert.equal(attachments.unresolved[0]?.request.request.reply_to_message_id, anchor);
  assert.ok([plain, rich, attachments].every((resolution) => resolution.published.length === 0));
  assert.ok(calls.every((entry) => entry.effect === "read_only"));
});

test("Personal live polls reuse one context and carry only the original read binding", async () => {
  const { runtime, calls } = runtimeFixture((request) => {
    assert.equal(request.action, "pdi.live_poll");
    return { epoch: (request.arguments as { epoch: string }).epoch, event: null };
  });
  assert.ok(runtime.livePoll);
  assert.deepEqual(await runtime.livePoll(workspace, conversation, "view-a"), {
    epoch: "view-a", event: null,
  });
  await runtime.livePoll(workspace, conversation, "view-b");
  assert.equal(calls.length, 3, "one cold context read plus two polls; no warm context reread");
  assert.deepEqual(calls.map((request) => request.action), [
    "personal.context", "pdi.live_poll", "pdi.live_poll",
  ]);
  for (const [index, request] of calls.slice(1).entries()) {
    assert.equal(request.effect, "read_only");
    assert.equal(request.idempotency_key, undefined);
    assert.deepEqual(request.arguments, {
      conversation_id: conversation,
      epoch: index === 0 ? "view-a" : "view-b",
      expected_binding: fence,
    });
  }
});

test("Personal live rejection neither falls back to history nor retries", async () => {
  const { runtime, calls } = runtimeFixture(() => {
    throw new DesktopRuntimeError("conversation.personal.context_changed", "personal-conversation");
  });
  assert.ok(runtime.livePoll);
  await assert.rejects(runtime.livePoll(workspace, conversation, "view"), (cause: unknown) =>
    cause instanceof DesktopRuntimeError && cause.code === "conversation.personal.context_changed",
  );
  assert.deepEqual(calls.map((request) => request.action), ["personal.context", "pdi.live_poll"]);
});

test("publish projects only body/conversation/original mutation, no browser authority", async () => {
  const { runtime, calls } = runtimeFixture(() => ({
    status: "published",
    mutation_id: mutation,
    message: published,
  }));
  await runtime.publish(workspace, intent.request);
  await runtime.publish(workspace, intent.request);
  assert.equal(calls.length, 3);
  for (const request of calls.filter(
    (entry) => entry.action !== "personal.context",
  )) {
    assert.equal(request.action, "pdi.publish");
    assert.equal(request.effect, "mutation");
    assert.equal(request.idempotency_key, mutation);
    assert.deepEqual(request.arguments, {
      conversation_id: conversation,
      mutation_id: mutation,
      body: published.body,
      expected_binding: fence,
    });
    assert.equal(Object.hasOwn(request.arguments, "author"), false);
  }
});

test("restart reconciliation reads only pending + receipts and never republishes", async () => {
  const { runtime, calls } = runtimeFixture((request) =>
    request.action === "personal.pending"
      ? { intents: [intent] }
      : { status: "not_found", mutation_id: mutation },
  );
  const result = await reconcilePersonalPending(runtime, workspace);
  assert.deepEqual(result.unresolved, [intent]);
  assert.deepEqual(result.published, []);
  assert.deepEqual(
    calls.map((entry) => entry.action),
    ["personal.context", "personal.pending", "pdi.receipt"],
  );
});

test("published receipt removes only matching original pending from view", async () => {
  const { runtime, calls } = runtimeFixture((request) =>
    request.action === "personal.pending"
      ? { intents: [intent] }
      : { status: "published", mutation_id: mutation, message: published },
  );
  assert.deepEqual(await reconcilePersonalPending(runtime, workspace), {
    unresolved: [],
    published: [published],
  });
  assert.ok(calls.every((entry) => entry.action !== "pdi.publish"));
});

test("receipt with a changed native author snapshot never clears pending", async () => {
  const { runtime, calls } = runtimeFixture((request) =>
    request.action === "personal.pending"
      ? { intents: [intent] }
      : {
          status: "published",
          mutation_id: mutation,
          message: {
            ...published,
            author: { ...human, display_name: "Different original author" },
          },
        },
  );
  assert.equal(
    (await reconcilePersonalPending(runtime, workspace)).unresolved.length,
    1,
  );
  assert.ok(calls.every((request) => request.action !== "pdi.publish"));
});

test("receipt error or foreign body stays unresolved even when metadata says no effect", async () => {
  for (const failure of [
    new DesktopRuntimeError("workspace.business_unavailable", "synthetic", {
      category: "internal",
      retryability: "manual",
      safe_params: { outcome_unknown: true },
    }),
    new DesktopRuntimeError("workspace.business_unavailable", "synthetic", {
      category: "internal",
      retryability: "manual",
      safe_params: { outcome_unknown: false },
    }),
    null,
  ]) {
    const { runtime, calls } = runtimeFixture((request) => {
      if (request.action === "personal.pending") return { intents: [intent] };
      if (failure !== null) throw failure;
      return {
        status: "published",
        mutation_id: mutation,
        message: { ...published, body: "foreign body" },
      };
    });
    assert.equal(
      (await reconcilePersonalPending(runtime, workspace)).unresolved.length,
      1,
    );
    assert.ok(calls.every((entry) => entry.action !== "pdi.publish"));
  }
});

test("mutation-conflict copy preserves unknown outcome instead of promising no effect", () => {
  const message = personalConversationError(
    new DesktopRuntimeError(
      "conversation.personal.mutation_conflict",
      "synthetic",
      {
        category: "internal",
        retryability: "manual",
        safe_params: { outcome_unknown: true },
      },
    ),
  );
  assert.ok(message.includes("原未决记录已保留"));
  assert.equal(message.includes("未提交"), false);
});

test("foreign author/source and old internal 32-byte human mapping are rejected", async () => {
  for (const candidate of [
    { ...human, actor_id: "a".repeat(32) },
    { ...human, source_workspace_id: "0".repeat(32) },
    { ...human, actor_kind: "ai" },
  ]) {
    const { runtime } = runtimeFixture(() => candidate, {
      nativeAuthor: candidate,
    });
    await assert.rejects(runtime.author(workspace), DesktopRuntimeError);
  }
  const { runtime } = runtimeFixture(() => ({
    actor_id: ai.actor_id,
    source_device_id: "0".repeat(32),
    source_workspace_id: ai.source_workspace_id,
    revision: "1",
    display_name: "Wrong AI",
  }));
  await assert.rejects(runtime.profile(workspace, ai), DesktopRuntimeError);
});

test("native profile unchanged and explicit avatar clear have different semantics", async () => {
  const { runtime } = runtimeFixture((request) => ({
    actor_id: ai.actor_id,
    source_device_id: ai.source_device_id,
    source_workspace_id: ai.source_workspace_id,
    revision: "2",
    ...(request.arguments.revision === "2"
      ? { not_modified: true }
      : { display_name: "Current AI", avatar_data_url: null }),
  }));
  assert.equal((await runtime.profile(workspace, ai)).avatar_data_url, null);
  assert.equal((await runtime.profile(workspace, ai, "2")).not_modified, true);
  const bad = runtimeFixture(() => ({
    actor_id: ai.actor_id,
    source_device_id: ai.source_device_id,
    source_workspace_id: ai.source_workspace_id,
    revision: "2",
    not_modified: true,
  })).runtime;
  await assert.rejects(bad.profile(workspace, ai), DesktopRuntimeError);
});

test("receipt routing, source history and external avatar URLs fail closed", async () => {
  const wrongId = runtimeFixture(() => ({
    status: "published",
    mutation_id: "0".repeat(32),
    message: published,
  })).runtime;
  await assert.rejects(
    wrongId.receipt(workspace, mutation),
    DesktopRuntimeError,
  );
  const wrongThread = runtimeFixture(() => ({
    messages: [{ ...published, conversation_id: "0".repeat(32) }],
    next_cursor: null,
  })).runtime;
  await assert.rejects(
    wrongThread.history(workspace, conversation),
    DesktopRuntimeError,
  );
  const externalImage = runtimeFixture(() => null, {
    nativeAuthor: {
      ...human,
      avatar_data_url: "https://invalid.example/avatar.png",
    },
  }).runtime;
  await assert.rejects(externalImage.author(workspace), DesktopRuntimeError);
});

test("view merge keeps canonical messages isolated and deduplicated", () => {
  const next = {
    ...published,
    message_id: "5".repeat(32),
    created_at_ms: published.created_at_ms + 1,
  };
  const foreign = {
    ...published,
    message_id: "6".repeat(32),
    conversation_id: "0".repeat(32),
  };
  assert.deepEqual(
    mergePersonalMessages(
      [published],
      [published, foreign, next],
      conversation,
    ).messages,
    [published, next],
  );
});

test("equal-time Human pages preserve their order and the bounded paging direction", () => {
  const rows = Array.from({ length: 440 }, (_, sequence) => ({ ...published,
    message_id: (440 - sequence).toString(16).padStart(32, "0"), created_at_ms: published.created_at_ms }));
  const live = rows.slice(40);
  const earlier = mergePersonalMessages(live, rows.slice(0, 40), conversation, "earlier").messages;
  assert.equal(earlier.length, 400);
  assert.equal(earlier[0]?.message_id, rows[0]?.message_id);
  assert.equal(earlier.at(-1)?.message_id, rows[399]?.message_id);
  const latest = mergePersonalMessages(rows.slice(0, 40), live, conversation).messages;
  assert.equal(latest.length, 400);
  assert.equal(latest[0]?.message_id, rows[40]?.message_id);
  const cache = rows.slice(-160);
  mergePersonalMessages(cache, rows.slice(0, 40), conversation, "earlier");
  assert.equal(cache.length, 160);
  assert.equal(cache[0]?.message_id, rows[280]?.message_id);
  assert.equal(cache.at(-1)?.message_id, rows.at(-1)?.message_id);
});

test("Human history overlap uses incoming page order and exact IDs rather than timestamps", () => {
  const rows = Array.from({ length: 5 }, (_, sequence) => ({ ...published,
    message_id: (5 - sequence).toString(16).padStart(32, "0"),
    created_at_ms: published.created_at_ms - sequence }));
  const updated = { ...rows[2]!, body: "authoritative source row" };
  assert.deepEqual(
    mergePersonalMessages([rows[0]!, rows[2]!, rows[4]!], [rows[1]!, updated, rows[3]!], conversation).messages,
    [rows[0], rows[1], updated, rows[3], rows[4]],
  );
  assert.deepEqual(
    mergePersonalMessages([rows[4]!, rows[0]!, rows[2]!], rows, conversation).messages,
    rows,
  );
  assert.deepEqual(
    mergePersonalMessages(rows.slice(2), rows.slice(0, 3), conversation, "earlier").messages,
    rows,
  );
  assert.deepEqual(
    mergePersonalMessages(rows, [updated, rows[4]!], conversation).messages,
    [rows[0], rows[1], updated, rows[3], rows[4]],
  );
});

test("Personal overflow restores an authoritative opaque page boundary after receipts or refresh", () => {
  const rows = Array.from({ length: 450 }, (_, sequence) => ({ ...published,
    message_id: (450 - sequence).toString(16).padStart(32, "0"), created_at_ms: published.created_at_ms }));
  const page = (messages: ReadonlyArray<typeof published>, next_cursor: string | null) => ({ messages, next_cursor });
  const current = { messages: rows.slice(0, 400), olderCursor: null, needsPageBoundary: false };
  const latestPage = page(rows.slice(410), "opaque-latest-boundary");
  const authority = { messages: rows.slice(370), latestPage,
    oldestPage: page(rows.slice(370, 410), "opaque-window-boundary") };
  const refreshed = mergePersonalMessageWindow(current, authority.messages, conversation, "latest", authority);
  assert.deepEqual(refreshed.messages, authority.messages);
  assert.equal(refreshed.olderCursor, "opaque-window-boundary");
  assert.equal(refreshed.needsPageBoundary, false);

  const receipt = mergePersonalMessageWindow(current, rows.slice(400), conversation);
  assert.equal(receipt.messages.length, 400);
  assert.equal(receipt.needsPageBoundary, true);
  assert.equal(receipt.olderCursor, null);
  const recovered = mergePersonalMessageWindow(receipt, latestPage.messages, conversation, "latest",
    { messages: latestPage.messages, latestPage, oldestPage: latestPage });
  assert.deepEqual(recovered.messages, latestPage.messages);
  assert.equal(recovered.olderCursor, "opaque-latest-boundary");
  assert.equal(recovered.needsPageBoundary, false);

  const oversized = mergePersonalMessageWindow(current, rows.slice(400), conversation, "latest",
    { messages: rows, latestPage, oldestPage: page(rows.slice(0, 40), null) });
  assert.deepEqual(oversized.messages, latestPage.messages);
  assert.equal(oversized.olderCursor, "opaque-latest-boundary");
  const earlierPage = page(rows.slice(370, 410), "opaque-earlier-boundary");
  const earlier = mergePersonalMessageWindow(recovered, earlierPage.messages, conversation, "earlier",
    { messages: earlierPage.messages, latestPage: earlierPage, oldestPage: earlierPage });
  assert.equal(earlier.olderCursor, "opaque-earlier-boundary");
  assert.equal(earlier.needsPageBoundary, false);
  assert.equal(mergePersonalMessageWindow(earlier, authority.messages, conversation, "latest", authority, false, true), earlier);

  const short = { messages: rows.slice(0, 40), olderCursor: null, needsPageBoundary: false };
  const ordinary = mergePersonalMessageWindow(short, rows.slice(40, 50), conversation, "latest", authority);
  assert.deepEqual(ordinary.messages, rows.slice(0, 50));
  assert.equal(ordinary.olderCursor, null);
});

test("one contact entry preserves native capabilities and related history without enabling receiving", () => {
  const runtime = runtimeFixture(() => {
    throw new Error("SSR must not invoke native");
  }).runtime;
  const html = renderToStaticMarkup(
    <PersonalConversationWorkspace
      active
      workspaceId={workspace}
      workspaceName="Synthetic Personal"
      runtimeScope="fixture-native-profile"
      runtime={runtime}
      nativeConversation={{ label: "Native Beichen",
        projection: { kind: "native", workspaceId: workspace, conversationId: "original-native-session" },
        render: () => <div>original-native-capabilities</div> }}
      privateConversation={() => <div>original-private-history</div>}
    />,
  );
  assert.doesNotMatch(html, /role="tablist"|本机私密|共享对话/u);
  assert.match(html, /original-native-capabilities/u);
  assert.match(html, /其他已有会话/u);
  assert.doesNotMatch(html, /original-private-history/u);
  assert.doesNotMatch(html, /pdi\.start_accepting|group_create|member_id/u);
  const shared = renderToStaticMarkup(
    <PersonalConversationSurface
      active
      workspaceId={workspace}
      workspaceName="Synthetic Personal"
      runtime={runtime}
    />,
  );
  assert.match(shared, /个人工作区对话/u);
  assert.match(shared, /搜索联系人与群聊/u);
  assert.doesNotMatch(shared, /conversation-module__chat-header/u);
});

test("native related history requires exact current device and source workspace", () => {
  const local = { ...ai, source_device_id: human.source_device_id,
    source_workspace_id: workspace };
  assert.equal(localRelatedConversation(workspace, human, [ai, local]), local);
  assert.equal(localRelatedConversation(workspace, null, [local]), undefined);
  assert.equal(localRelatedConversation("0".repeat(32), human, [local]), undefined);
  assert.equal(localRelatedConversation(workspace, human, [ai]), undefined);
  assert.equal(localRelatedConversation(workspace, human,
    [{ ...local, source_device_id: "0".repeat(32) }]), undefined);
});

test("group icons are centered and only the actual activity dot uses badge positioning", () => {
  const css = readFileSync("apps/yichen-desktop-ui/src/modules/conversation/conversation-surface.css", "utf8");
  assert.doesNotMatch(css, /__avatar\s*>\s*svg:last-child/u);
  assert.match(css, /__avatar\s*>\s*\.lucide-circle/u);
  for (const file of ["personal-conversation.tsx", "conversation-surface.tsx"]) {
    const source = readFileSync(`apps/yichen-desktop-ui/src/modules/conversation/${file}`, "utf8");
    assert.doesNotMatch(source, /<Hash\b/u);
    assert.match(source, /<Users\b/u);
  }
});

test("actual local surface and native handler wiring do not enter Server or AI/ACK authority", () => {
  const source = readFileSync(
    "apps/yichen-desktop-ui/src/modules/conversation/conversation-surface.tsx",
    "utf8",
  );
  assert.match(
    source,
    /workspacePage\.kind === "local_personal"[\s\S]*?<PersonalConversationWorkspace/u,
  );
  assert.match(
    source,
    /privateConversation=\{\(bodyActive, parent\) => \(\s*<ConversationSurfaceRuntime[\s\S]*?active=\{bodyActive\}\s+sidebarParent=\{parent\}/u,
  );
  const native = readFileSync(
    "apps/yichen-desktop/src-tauri/src/personal_conversation_commands.rs",
    "utf8",
  );
  assert.match(
    native,
    /actor_id: scope\.native\.native_principal_id\.clone\(\)/u,
  );
  assert.match(
    native,
    /pending\.prepare[\s\S]*?check_interconnect_scope\(scope\)[\s\S]*?call\(\s*app,\s*scope,\s*&target/u,
  );
  assert.doesNotMatch(
    native,
    /ServerLicense|ServerSession|personal_ai_publish|personal_ack|set_accepting|with_current_interconnect_scope/u,
  );
});

test("trusted Personal destination keeps actual native author and pending source", async () => {
  const destination = "8".repeat(32);
  const { runtime, calls } = runtimeFixture(
    () => ({ intents: [intent], group_intents: [] }),
    { remote: true },
  );
  assert.deepEqual(await runtime.author(destination), human);
  assert.equal(
    (await runtime.pending(destination))[0]?.request.author.source_workspace_id,
    workspace,
  );
  assert.equal((await runtime.context(destination)).can_manage_groups, false);
  assert.equal(calls.length, 2);
  assert.ok(calls.every((entry) => entry.workspace_id === destination));
  assert.equal(calls[1]?.arguments.expected_binding, fence);
});

test("context fence is native captured once and is never silently refreshed on stale requests", async () => {
  const { runtime, calls } = runtimeFixture(() => {
    throw new DesktopRuntimeError(
      "conversation.personal.context_changed",
      "fixture",
    );
  });
  await assert.rejects(runtime.directory(workspace), DesktopRuntimeError);
  await assert.rejects(runtime.directory(workspace), DesktopRuntimeError);
  assert.equal(
    calls.filter((entry) => entry.action === "personal.context").length,
    1,
  );
  assert.ok(
    calls.slice(1).every((entry) => entry.arguments.expected_binding === fence),
  );
  assert.ok(calls.every((entry) => entry.effect === "read_only"));
});

test("coalesced startup reads recover on the next refresh without replaying an operation", async () => {
  let ready = false;
  const warmup = new DesktopRuntimeError("workspace.business_unavailable", "fixture");
  const { runtime, calls } = runtimeFixture((request) => {
    assert.equal(request.arguments.expected_binding, fence);
    switch (request.action) {
      case "pdi.directory":
        return { public_conversation_id: conversation, directory_revision: "1", contacts: [ai], next_cursor: null };
      case "pdi.groups":
        return { groups: [], directory_revision: "1", next_cursor: null };
      case "personal.pending":
        return { intents: [], group_intents: [], file_intents: [] };
      default:
        assert.fail("startup refresh must not issue a mutation");
    }
  }, { beforeContext: () => { if (!ready) throw warmup; } });
  const refresh = () => Promise.allSettled([
    runtime.context(workspace),
    runtime.directory(workspace),
    readPersonalGroups(runtime, workspace),
    runtime.pending(workspace),
  ]);
  const failed = await refresh();
  assert.ok(failed.every((result) => result.status === "rejected" && result.reason === warmup));
  assert.deepEqual(calls.map((call) => call.action), ["personal.context"]);
  ready = true;
  const recovered = await refresh();
  assert.ok(recovered.every((result) => result.status === "fulfilled"));
  const directory = await runtime.directory(workspace);
  assert.equal(directory.contacts[0]?.actor_id, ai.actor_id);
  assert.deepEqual(calls.map((call) => call.action), [
    "personal.context", "personal.context", "pdi.directory", "pdi.groups", "personal.pending", "pdi.directory",
  ]);
  assert.ok(calls.every((call) => call.effect === "read_only" && call.idempotency_key === undefined));
});

const group = {
  conversation_id: "6".repeat(32),
  display_name: "Synthetic named group",
  creator: human,
  member_count: 2,
  created_at_ms: published.created_at_ms,
};
const groupIntent: PersonalConversationGroupIntent = {
  operation: {
    kind: "group_create",
    author: human,
    request: {
      mutation_id: mutation,
      display_name: group.display_name,
      participants: [
        {
          actor_id: ai.actor_id,
          actor_kind: "ai",
          source_device_id: ai.source_device_id,
          source_workspace_id: ai.source_workspace_id,
        },
      ],
    },
  },
  created_at_ms: published.created_at_ms,
  created_with_binding: "8".repeat(64),
};

test("Personal groups and participant refs remain original actors, never Server members", async () => {
  const { runtime, calls } = runtimeFixture((request) =>
    request.action === "pdi.participants"
      ? {
          participants: [
            { participant: human, display_name: null, accepting: null },
            {
              participant: ai,
              display_name: ai.display_name,
              accepting: false,
            },
          ],
          directory_revision: "1",
          next_cursor: null,
        }
      : request.action === "pdi.group_members"
        ? {
            conversation_id: group.conversation_id,
            creator: human,
            participants: [
              {
                participant: ai,
                display_name: ai.display_name,
                accepting: false,
              },
            ],
            next_cursor: null,
          }
        : { groups: [group], directory_revision: "1", next_cursor: null },
  );
  assert.equal(
    (await runtime.participants(workspace)).participants[0]?.display_name,
    null,
  );
  assert.equal(
    (await runtime.groupMembers(workspace, group.conversation_id))
      .participants[0]?.accepting,
    false,
  );
  assert.equal(
    (await readPersonalGroups(runtime, workspace))[0]?.conversation_id,
    group.conversation_id,
  );
  assert.equal(
    personalParticipantKey(group.creator),
    personalParticipantKey(human),
  );
  assert.ok(
    calls.every((entry) => !JSON.stringify(entry).includes("member_id")),
  );
});

test("group create sends exact refs and original mutation without browser author or authority", async () => {
  const { runtime, calls } = runtimeFixture(() => ({
    status: "created",
    mutation_id: mutation,
    group,
  }));
  assert.equal(
    (
      await runtime.createGroup(
        workspace,
        groupIntent.operation.kind === "group_create"
          ? groupIntent.operation.request
          : assert.fail(),
      )
    ).status,
    "created",
  );
  const sent = calls[1];
  assert.equal(sent?.action, "pdi.group_create");
  assert.equal(sent?.idempotency_key, mutation);
  assert.deepEqual(sent?.arguments, {
    expected_binding: fence,
    mutation_id: mutation,
    display_name: group.display_name,
    participants: [
      {
        actor_id: ai.actor_id,
        actor_kind: "ai",
        source_device_id: ai.source_device_id,
        source_workspace_id: ai.source_workspace_id,
      },
    ],
  });
  assert.equal(Object.hasOwn(sent?.arguments ?? {}, "author"), false);
  assert.equal(Object.hasOwn(sent?.arguments ?? {}, "authority"), false);
});

test("unknown named-group recovery only checks original receipt and never replays mutation", async () => {
  const { runtime, calls } = runtimeFixture((request) =>
    request.action === "personal.pending"
      ? {
          intents: [],
          group_intents: [groupIntent],
        }
      : { status: "not_found", mutation_id: mutation },
  );
  assert.deepEqual(await reconcilePersonalGroupPending(runtime, workspace), [
    groupIntent,
  ]);
  assert.deepEqual(
    calls.map((entry) => entry.action),
    ["personal.context", "personal.pending", "pdi.group_receipt"],
  );
  assert.ok(calls.every((entry) => entry.effect === "read_only"));
});

test("group receipt conflict preserves pending and exact source-bound confirmation clears view", async () => {
  for (const changed of [true, false]) {
    const { runtime } = runtimeFixture((request) =>
      request.action === "personal.pending"
        ? { intents: [], group_intents: [groupIntent] }
        : {
            status: "created",
            mutation_id: mutation,
            group: {
              ...group,
              creator: changed
                ? { ...human, source_device_id: "0".repeat(32) }
                : human,
            },
          },
    );
    assert.equal(
      (await reconcilePersonalGroupPending(runtime, workspace)).length,
      changed ? 1 : 0,
    );
  }
});

test("trusted source keeps related legacy history without defaulting to a local private renderer", () => {
  const runtime = runtimeFixture(() => {
    throw new Error("SSR does not invoke native");
  }).runtime;
  const html = renderToStaticMarkup(
    <PersonalConversationWorkspace
      active
      workspaceId={"8".repeat(32)}
      workspaceName="Synthetic remote"
      runtimeScope="fixture"
      runtime={runtime}
      privateConversation={() => <div>legacy-private-source</div>}
    />,
  );
  assert.match(html, /其他已有会话/u);
  assert.doesNotMatch(html, /legacy-private-source|本机私密|role="tablist"/u);
  const source = readFileSync(
    "apps/yichen-desktop-ui/src/modules/conversation/conversation-surface.tsx",
    "utf8",
  );
  assert.match(
    source,
    /workspacePage\.kind === "trusted_device"[\s\S]*?<PersonalConversationWorkspace/u,
  );
  const native = readFileSync(
    "apps/yichen-desktop/src-tauri/src/personal_conversation_commands.rs",
    "utf8",
  );
  assert.match(
    native,
    /request\.action\.starts_with\("personal\.manage_"\) && !target\.is_local\(\)/u,
  );
  assert.match(native, /Some\(&fingerprint\)/u);
  assert.match(native, /map_err\(\|\(code, _\)\| \(code, true\)\)/u);
});
