import assert from "node:assert/strict";
import test from "node:test";

import type {
  ServerConversationMessage,
  ServerConversationThreadSummary,
  WorkspaceRemoteCapabilityInvokeRequest,
  WorkspaceRemoteCapabilityInvokeResult,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  RemoteMutationKeyLease,
  type WorkspaceCapabilityRuntimePort,
} from "../src/platform/remote-capability-runtime.js";
import {
  CONVERSATION_DIRECTORY_ACTION,
  CONVERSATION_MESSAGE_SEND_ACTION,
  CONVERSATION_MESSAGES_LIST_ACTION,
  CONVERSATION_READ_UPDATE_ACTION,
  CONVERSATION_THREADS_LIST_ACTION,
  createServerConversationRuntime,
  listAllConversationDirectory,
  listAllConversationMembers,
  SERVER_CONVERSATION_CONTENT_ID,
} from "../src/platform/server-conversation-runtime.js";
import { frameworkRun } from "./fixtures/framework-run.js";
import { conversationFileLegacyBody, type ConversationFileAttachmentV1 } from "../src/platform/conversation-media-runtime.js";
import { composeHumanConversationContent } from "../src/platform/conversation-content.js";
import { mergeMessages, mergeServerMessageWindow } from "../src/modules/conversation/conversation-surface.js";

const workspaceId = "a".repeat(32);
const selfMemberId = "1".repeat(32);
const peerMemberId = "2".repeat(32);
const publicThreadId = "c".repeat(32);
const directThreadId = "d".repeat(32);
const testCapabilityRuntime: WorkspaceCapabilityRuntimePort = {
  invoke: async () => {
    throw new Error("test capability invoke is not installed");
  },
};
const testServerConversationRuntime = createServerConversationRuntime(
  testCapabilityRuntime,
);

function response(
  action: string,
  data: unknown,
): WorkspaceRemoteCapabilityInvokeResult {
  return { content_id: SERVER_CONVERSATION_CONTENT_ID, action, data };
}

test("directory reads the current account only from the outer source projection without extra requests", async () => {
  for (const accountId of ["a".repeat(64), "b".repeat(32), undefined, null, 42, "", "bad\nvalue"]) {
    const calls: WorkspaceRemoteCapabilityInvokeRequest[] = [];
    const runtime = createServerConversationRuntime({
      invoke: async (request) => {
        calls.push(request);
        return response(request.action, {
          ...(accountId === undefined ? {} : { current_business_account_id: accountId }),
          directory: {
            public_history_visibility: "all_active_members",
            members: [{ member_id: selfMemberId, display_name: "本人", role_id: "member", role_label: "成员", is_self: true, presence: null }],
            next_after_member_id: null,
            // Nested fields and internal self IDs are not a public identity source.
            current_business_account_id: "c".repeat(64),
          },
        });
      },
    });
    const directory = await listAllConversationDirectory(workspaceId, runtime);
    assert.equal(directory.current_business_account_id,
      typeof accountId === "string" && [32, 64].includes(accountId.length) ? accountId : undefined);
    assert.equal(directory.members[0]?.member_id, selfMemberId);
    assert.equal(calls.length, 1);
    assert.equal(calls[0]?.action, CONVERSATION_DIRECTORY_ACTION);
    assert.deepEqual(calls[0]?.arguments, { after_member_id: null, limit: 100 });
  }
});

test("directory pagination retains only a consistent current account and keeps the old member helper compatible", async () => {
  const accountId = "a".repeat(64);
  for (const projectedIds of [
    [accountId, accountId],
    [accountId, undefined],
    [undefined, accountId],
    [accountId, "b".repeat(32)],
    [undefined, undefined],
  ]) {
    const calls: WorkspaceRemoteCapabilityInvokeRequest[] = [];
    const runtime = createServerConversationRuntime({
      invoke: async (request) => {
        calls.push(request);
        const secondPage = request.arguments.after_member_id === selfMemberId;
        const currentId = projectedIds[secondPage ? 1 : 0];
        return response(request.action, {
          ...(currentId === undefined ? {} : { current_business_account_id: currentId }),
          directory: {
            public_history_visibility: "all_active_members",
            members: [{ member_id: secondPage ? peerMemberId : selfMemberId, display_name: "成员", role_id: "member", role_label: "成员", is_self: !secondPage, presence: null }],
            next_after_member_id: secondPage ? null : selfMemberId,
          },
        });
      },
    });
    const directory = await listAllConversationDirectory(workspaceId, runtime);
    assert.equal(directory.current_business_account_id,
      projectedIds.every((id) => id === accountId) ? accountId : undefined);
    assert.deepEqual(directory.members.map((member) => member.member_id), [selfMemberId, peerMemberId]);
    assert.equal(calls.length, 2);
    assert.deepEqual(calls.map((call) => call.arguments), [
      { after_member_id: null, limit: 100 },
      { after_member_id: selfMemberId, limit: 100 },
    ]);
    assert.deepEqual(await listAllConversationMembers(workspaceId, runtime), directory.members);
    assert.equal(calls.length, 4);
  }
});

function thread(
  overrides: Partial<ServerConversationThreadSummary> = {},
): ServerConversationThreadSummary {
  return {
    thread_id: directThreadId,
    kind: "direct",
    display_name: "小满",
    peer_member_id: peerMemberId,
    peer_role_id: "editor",
    peer_role_label: "编辑成员",
    latest_thread_sequence: 4,
    latest_workspace_event_sequence: 8,
    last_read_thread_sequence: 2,
    unread_count: 2,
    last_message_preview: "进度同步完成",
    updated_at_unix_ms: 1_800_000_000_000,
    ...overrides,
  };
}

function message(
  overrides: Partial<ServerConversationMessage> = {},
): ServerConversationMessage {
  return {
    message_id: "3".repeat(32),
    thread_id: directThreadId,
    author_member_id: peerMemberId,
    author_display_name: "小满",
    author_role_id: "editor",
    author_role_label: "编辑成员",
    author_role_kind: "custom",
    reply_to_message_id: null,
    body_text: "进度同步完成",
    thread_sequence: 3,
    workspace_event_sequence: 7,
    created_at_unix_ms: 1_800_000_000_000,
    ...overrides,
  };
}

test("files.v1 sends text and file references without changing strict content_v1", async () => {
  const files: ConversationFileAttachmentV1[] = [{ display_name: "report.txt", file_ref: {
    version: 1, file_id: "4".repeat(32), sha256: "5".repeat(64), byte_length: 0, mime_type: "text/plain",
  } }];
  const calls: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const runtime = createServerConversationRuntime({ invoke: async (request) => {
    calls.push(request);
    assert.equal(request.action, "conversation.file_message_send_v1");
    return response(request.action, { result: { version: 1, thread: thread(), files,
      message: message({ body_text: conversationFileLegacyBody("report", files), thread_sequence: 4, workspace_event_sequence: 8 }) } });
  } });
  assert.ok(runtime.sendFileMessage);
  const result = await runtime.sendFileMessage(workspaceId,
    { target: { kind: "direct_member", member_id: peerMemberId }, text: "report", files }, new RemoteMutationKeyLease());
  assert.deepEqual(result.message.files, files);
  assert.equal(calls.length, 1);
  assert.deepEqual(calls[0]?.arguments, { mutation_id: calls[0]?.idempotency_key,
    target: { kind: "direct_member", member_id: peerMemberId }, reply_to_message_id: null, text: "report", files });
  assert.equal(Object.hasOwn(calls[0]?.arguments ?? {}, "content"), false);
});

test("server history keeps older pages visible in a 400-row window and caches only the latest 160", () => {
  const rows = Array.from({ length: 460 }, (_, index) => message({
    message_id: (index + 1).toString(16).padStart(32, "0"), thread_sequence: index + 1,
  }));
  const earlier = mergeMessages(rows.slice(60), rows.slice(0, 60), "earlier").messages;
  assert.equal(earlier.length, 400);
  assert.equal(earlier[0]?.thread_sequence, 1);
  assert.equal(earlier.at(-1)?.thread_sequence, 400);
  const latest = mergeMessages(rows.slice(60), rows.slice(0, 60)).messages;
  assert.equal(latest.length, 400);
  assert.equal(latest[0]?.thread_sequence, 61);
  const cache = mergeMessages(rows.slice(-160), rows.slice(0, 60)).messages.slice(-160);
  assert.equal(cache.length, 160);
  assert.equal(cache.at(-1)?.thread_sequence, 460);
});

test("server overflow restores the real head cursor while older browsing stays isolated", () => {
  const rows = Array.from({ length: 450 }, (_, index) => message({
    message_id: (450 - index).toString(16).padStart(32, "0"), thread_sequence: index + 1,
  }));
  const current = { messages: rows.slice(0, 400), olderCursor: null };
  const latest = mergeServerMessageWindow(current, rows.slice(400));
  assert.equal(latest.messages.length, 400);
  assert.equal(latest.messages[0]?.thread_sequence, 51);
  assert.equal(latest.olderCursor, 51);
  const earlier = mergeServerMessageWindow(latest, rows.slice(0, 50), { direction: "earlier", cursor: null });
  assert.equal(earlier.messages[0]?.thread_sequence, 1);
  assert.equal(earlier.messages.at(-1)?.thread_sequence, 400);
  assert.equal(earlier.olderCursor, null);
  assert.equal(mergeServerMessageWindow(earlier, rows.slice(400), { browsingEarlier: true }), earlier);
  const ordinary = mergeServerMessageWindow({ messages: rows.slice(0, 40), olderCursor: null }, rows.slice(40, 50));
  assert.deepEqual(ordinary.messages, rows.slice(0, 50));
  assert.equal(ordinary.olderCursor, null);
  const returnedToLatest = mergeServerMessageWindow({ messages: [], olderCursor: null }, rows.slice(-1));
  assert.equal(returnedToLatest.olderCursor, 450);
});

test("directory and threads retain member identity, role labels and exact unread state", {
  concurrency: false,
}, async () => {
  const calls: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const originalInvoke = testCapabilityRuntime.invoke;
  testCapabilityRuntime.invoke = async (request) => {
    calls.push(request);
    if (request.action === CONVERSATION_DIRECTORY_ACTION) {
      return response(request.action, {
        directory: {
          public_history_visibility: "all_active_members",
          members: [
            {
              member_id: selfMemberId,
              display_name: "易辰",
              role_id: "administrator",
              role_label: "核心管理员",
              is_self: true,
              presence: null,
            },
            {
              member_id: peerMemberId,
              display_name: "小满",
              role_id: "editor",
              role_label: "编辑成员",
              is_self: false,
              presence: {
                state: "focusing",
                status_text: "整理资料",
                updated_at_unix_ms: 1_800_000_000_000,
                expires_at_unix_ms: 1_800_000_060_000,
                pixel_room: {
                  x_per_mille: 450,
                  y_per_mille: 680,
                  activity: "furniture",
                  furniture_id: "desk",
                },
              },
            },
          ],
          next_after_member_id: null,
        },
      });
    }
    if (request.action === CONVERSATION_THREADS_LIST_ACTION) {
      return response(request.action, {
        thread_page: {
          threads: [
            {
              thread_id: publicThreadId,
              kind: "public_room",
              display_name: "公共聊天室",
              peer_member_id: null,
              peer_role_id: null,
              peer_role_label: null,
              latest_thread_sequence: 6,
              latest_workspace_event_sequence: 10,
              last_read_thread_sequence: 5,
              unread_count: 1,
              last_message_preview: "大家早上好",
              updated_at_unix_ms: 1_800_000_000_100,
            },
            thread(),
          ],
          snapshot_workspace_event_sequence: 10,
          next_before_workspace_event_sequence: null,
          next_before_thread_id: null,
        },
      });
    }
    throw new Error(`unexpected action: ${request.action}`);
  };

  try {
    const directory =
      await testServerConversationRuntime.directory(workspaceId);
    assert.deepEqual(
      directory.members.map((member) => ({
        name: member.display_name,
        role: member.role_label,
        self: member.is_self,
        status: member.presence?.status_text ?? null,
        room: member.presence?.pixel_room ?? null,
      })),
      [
        {
          name: "易辰",
          role: "核心管理员",
          self: true,
          status: null,
          room: null,
        },
        {
          name: "小满",
          role: "编辑成员",
          self: false,
          status: "整理资料",
          room: {
            x_per_mille: 450,
            y_per_mille: 680,
            activity: "furniture",
            furniture_id: "desk",
          },
        },
      ],
    );

    const page = await testServerConversationRuntime.threads(workspaceId);
    assert.deepEqual(
      page.threads.map((item) => ({
        id: item.thread_id,
        peer: item.peer_member_id,
        role: item.peer_role_label,
        unread: item.unread_count,
      })),
      [
        { id: publicThreadId, peer: null, role: null, unread: 1 },
        {
          id: directThreadId,
          peer: peerMemberId,
          role: "编辑成员",
          unread: 2,
        },
      ],
    );
    assert.deepEqual(
      calls.map(({ action, effect, arguments: args }) => ({
        action,
        effect,
        args,
      })),
      [
        {
          action: CONVERSATION_DIRECTORY_ACTION,
          effect: "read_only",
          args: { after_member_id: null, limit: 100 },
        },
        {
          action: CONVERSATION_THREADS_LIST_ACTION,
          effect: "read_only",
          args: {
            snapshot_workspace_event_sequence: null,
            before_workspace_event_sequence: null,
            before_thread_id: null,
            limit: 50,
          },
        },
      ],
    );
  } finally {
    testCapabilityRuntime.invoke = originalInvoke;
  }
});

test("directory normalizes legacy presence and rejects malformed room coordinates", {
  concurrency: false,
}, async () => {
  const originalInvoke = testCapabilityRuntime.invoke;
  let pixelRoom: unknown;
  testCapabilityRuntime.invoke = async (request) =>
    response(request.action, {
      directory: {
        public_history_visibility: "all_active_members",
        members: [
          {
            member_id: peerMemberId,
            display_name: "小满",
            role_id: "editor",
            role_label: "编辑成员",
            is_self: false,
            presence: {
              state: "available",
              status_text: "在线",
              updated_at_unix_ms: 1_800_000_000_000,
              expires_at_unix_ms: 1_800_000_060_000,
              ...(pixelRoom === undefined ? {} : { pixel_room: pixelRoom }),
            },
          },
        ],
        next_after_member_id: null,
      },
    });

  try {
    const legacy = await testServerConversationRuntime.directory(workspaceId);
    assert.equal(legacy.members[0]?.presence?.pixel_room, null);

    pixelRoom = {
      x_per_mille: 931,
      y_per_mille: 680,
      activity: "moving",
      furniture_id: null,
    };
    await assert.rejects(
      testServerConversationRuntime.directory(workspaceId),
      /invalid member directory/,
    );

    pixelRoom = {
      x_per_mille: 450,
      y_per_mille: 680,
      activity: "furniture",
      furniture_id: null,
    };
    await assert.rejects(
      testServerConversationRuntime.directory(workspaceId),
      /invalid member directory/,
    );
  } finally {
    testCapabilityRuntime.invoke = originalInvoke;
  }
});

test("selected thread history and read cursor remain scoped to the selected thread", {
  concurrency: false,
}, async () => {
  const calls: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const originalInvoke = testCapabilityRuntime.invoke;
  testCapabilityRuntime.invoke = async (request) => {
    calls.push(request);
    if (request.action === CONVERSATION_MESSAGES_LIST_ACTION) {
      return response(request.action, {
        message_page: {
          thread_id: directThreadId,
          messages: [
            message(),
            message({
              message_id: "4".repeat(32),
              author_member_id: selfMemberId,
              author_display_name: "易辰",
              author_role_id: "administrator",
              author_role_label: "核心管理员",
              author_role_kind: "administrator",
              body_text: "收到",
              thread_sequence: 4,
              workspace_event_sequence: 8,
              created_at_unix_ms: 1_800_000_001_000,
            }),
          ],
          next_before_thread_sequence: 3,
        },
      });
    }
    if (request.action === CONVERSATION_READ_UPDATE_ACTION) {
      return response(request.action, {
        result: {
          thread_id: directThreadId,
          last_read_thread_sequence: 4,
        },
      });
    }
    throw new Error(`unexpected action: ${request.action}`);
  };

  try {
    const page = await testServerConversationRuntime.messages(
      workspaceId,
      directThreadId,
      { beforeThreadSequence: 5, limit: 60 },
    );
    assert.equal(page.thread_id, directThreadId);
    assert.deepEqual(
      page.messages.map((item) => [
        item.thread_sequence,
        item.author_display_name,
        item.author_role_label,
        item.author_role_kind,
      ]),
      [
        [3, "小满", "编辑成员", "custom"],
        [4, "易辰", "核心管理员", "administrator"],
      ],
    );

    const read = await testServerConversationRuntime.markRead(
      workspaceId,
      directThreadId,
      4,
      new RemoteMutationKeyLease(() => "5".repeat(32)),
    );
    assert.deepEqual(read, {
      thread_id: directThreadId,
      last_read_thread_sequence: 4,
    });
    assert.deepEqual(calls[0], {
      workspace_id: workspaceId,
      content_id: SERVER_CONVERSATION_CONTENT_ID,
      action: CONVERSATION_MESSAGES_LIST_ACTION,
      effect: "read_only",
      arguments: {
        thread_id: directThreadId,
        before_thread_sequence: 5,
        limit: 60,
      },
    });
    assert.deepEqual(calls[1], {
      workspace_id: workspaceId,
      content_id: SERVER_CONVERSATION_CONTENT_ID,
      action: CONVERSATION_READ_UPDATE_ACTION,
      effect: "mutation",
      idempotency_key: "5".repeat(32),
      arguments: {
        mutation_id: "5".repeat(32),
        thread_id: directThreadId,
        last_read_thread_sequence: 4,
      },
    });
  } finally {
    testCapabilityRuntime.invoke = originalInvoke;
  }
});

test("message retries reuse an idempotency key and rotate it only after success", {
  concurrency: false,
}, async () => {
  const calls: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const keys = ["6".repeat(32), "7".repeat(32)];
  const lease = new RemoteMutationKeyLease(() => {
    const key = keys.shift();
    assert.ok(key);
    return key;
  });
  const originalInvoke = testCapabilityRuntime.invoke;
  let failOnce = true;
  testCapabilityRuntime.invoke = async (request) => {
    calls.push(request);
    if (failOnce) {
      failOnce = false;
      throw new Error("connection interrupted after submission");
    }
    const sentMessage = message({
      message_id: "8".repeat(32),
      author_member_id: selfMemberId,
      author_display_name: "易辰",
      author_role_id: "administrator",
      author_role_label: "核心管理员",
      author_role_kind: "administrator",
      body_text: "稍后同步文档",
      thread_sequence: 5,
      workspace_event_sequence: 11,
    });
    return response(request.action, {
      result: {
        thread: thread({
          latest_thread_sequence: 5,
          latest_workspace_event_sequence: 11,
          last_read_thread_sequence: 5,
          unread_count: 0,
          last_message_preview: sentMessage.body_text,
        }),
        message: sentMessage,
      },
    });
  };

  const input = {
    target: { kind: "direct_member" as const, member_id: peerMemberId },
    bodyText: "稍后同步文档",
  };
  try {
    await assert.rejects(
      testServerConversationRuntime.sendMessage(workspaceId, input, lease),
      /connection interrupted/,
    );
    const retried = await testServerConversationRuntime.sendMessage(
      workspaceId,
      input,
      lease,
    );
    assert.equal(retried.message.author_display_name, "易辰");
    assert.equal(retried.message.author_role_label, "核心管理员");
    assert.equal(retried.message.author_role_kind, "administrator");
    await testServerConversationRuntime.sendMessage(workspaceId, input, lease);

    assert.equal(calls.length, 3);
    assert.equal(calls[0]?.action, CONVERSATION_MESSAGE_SEND_ACTION);
    assert.equal(calls[0]?.idempotency_key, "6".repeat(32));
    assert.equal(calls[1]?.idempotency_key, "6".repeat(32));
    assert.equal(calls[2]?.idempotency_key, "7".repeat(32));
    assert.deepEqual(calls[1]?.arguments, {
      mutation_id: "6".repeat(32),
      target: { kind: "direct_member", member_id: peerMemberId },
      reply_to_message_id: null,
      body_text: "稍后同步文档",
    });
  } finally {
    testCapabilityRuntime.invoke = originalInvoke;
  }
});

test("conversation responses are bound to the requested thread and target", {
  concurrency: false,
}, async () => {
  const originalInvoke = testCapabilityRuntime.invoke;
  testCapabilityRuntime.invoke = async (request) => {
    if (request.action === CONVERSATION_MESSAGES_LIST_ACTION) {
      return response(request.action, {
        message_page: {
          thread_id: publicThreadId,
          messages: [],
          next_before_thread_sequence: null,
        },
      });
    }
    if (request.action === CONVERSATION_READ_UPDATE_ACTION) {
      return response(request.action, {
        result: {
          thread_id: publicThreadId,
          last_read_thread_sequence: 4,
        },
      });
    }
    const publicMessage = message({
      thread_id: publicThreadId,
      thread_sequence: 1,
      workspace_event_sequence: 1,
    });
    return response(request.action, {
      result: {
        thread: thread({
          thread_id: publicThreadId,
          kind: "public_room",
          peer_member_id: null,
          peer_role_id: null,
          peer_role_label: null,
          latest_thread_sequence: 1,
          latest_workspace_event_sequence: 1,
          last_read_thread_sequence: 0,
          unread_count: 1,
        }),
        message: publicMessage,
      },
    });
  };

  try {
    await assert.rejects(
      testServerConversationRuntime.messages(workspaceId, directThreadId),
      /invalid message page/,
    );
    await assert.rejects(
      testServerConversationRuntime.markRead(
        workspaceId,
        directThreadId,
        4,
        new RemoteMutationKeyLease(() => "8".repeat(32)),
      ),
      /invalid read cursor/,
    );
    await assert.rejects(
      testServerConversationRuntime.sendMessage(
        workspaceId,
        {
          target: { kind: "direct_member", member_id: peerMemberId },
          bodyText: "不能挂到公共线程",
        },
        new RemoteMutationKeyLease(() => "9".repeat(32)),
      ),
      /invalid send result/,
    );
  } finally {
    testCapabilityRuntime.invoke = originalInvoke;
  }
});

test("directory and thread continuation pages must advance their request cursor", {
  concurrency: false,
}, async () => {
  const originalInvoke = testCapabilityRuntime.invoke;
  testCapabilityRuntime.invoke = async (request) => {
    if (request.action === CONVERSATION_DIRECTORY_ACTION) {
      return response(request.action, {
        directory: {
          public_history_visibility: "all_active_members",
          members: [
            {
              member_id: selfMemberId,
              display_name: "易辰",
              role_id: "administrator",
              role_label: "核心管理员",
              is_self: true,
              presence: null,
            },
          ],
          next_after_member_id: null,
        },
      });
    }
    return response(request.action, {
      thread_page: {
        threads: [thread()],
        snapshot_workspace_event_sequence: 10,
        next_before_workspace_event_sequence: null,
        next_before_thread_id: null,
      },
    });
  };

  try {
    await assert.rejects(
      testServerConversationRuntime.directory(workspaceId, {
        afterMemberId: peerMemberId,
      }),
      /invalid member directory/,
    );
    await assert.rejects(
      testServerConversationRuntime.threads(workspaceId, {
        snapshotWorkspaceEventSequence: 10,
        beforeWorkspaceEventSequence: 8,
        beforeThreadId: directThreadId,
      }),
      /invalid thread page/,
    );
  } finally {
    testCapabilityRuntime.invoke = originalInvoke;
  }
});

test("message pages stay strictly below and bind their continuation cursor", {
  concurrency: false,
}, async () => {
  const originalInvoke = testCapabilityRuntime.invoke;
  let wrongContinuation = false;
  testCapabilityRuntime.invoke = async (request) =>
    response(request.action, {
      message_page: {
        thread_id: directThreadId,
        messages: [
          message({
            thread_sequence: wrongContinuation ? 3 : 5,
            workspace_event_sequence: wrongContinuation ? 7 : 9,
          }),
        ],
        next_before_thread_sequence: wrongContinuation ? 2 : null,
      },
    });

  try {
    await assert.rejects(
      testServerConversationRuntime.messages(workspaceId, directThreadId, {
        beforeThreadSequence: 5,
      }),
      /invalid message page/,
    );
    wrongContinuation = true;
    await assert.rejects(
      testServerConversationRuntime.messages(workspaceId, directThreadId, {
        beforeThreadSequence: 5,
      }),
      /invalid message page/,
    );
  } finally {
    testCapabilityRuntime.invoke = originalInvoke;
  }
});

test("thread parsing rejects unread counts that disagree with the read cursor", {
  concurrency: false,
}, async () => {
  const originalInvoke = testCapabilityRuntime.invoke;
  testCapabilityRuntime.invoke = async (request) =>
    response(request.action, {
      thread_page: {
        threads: [thread({ unread_count: 1 })],
        snapshot_workspace_event_sequence: 8,
        next_before_workspace_event_sequence: null,
        next_before_thread_id: null,
      },
    });
  try {
    await assert.rejects(
      testServerConversationRuntime.threads(workspaceId),
      /invalid thread page/,
    );
  } finally {
    testCapabilityRuntime.invoke = originalInvoke;
  }
});

test("server history carries scoped framework states and segment metadata without relaxing normal-message validation", async () => {
  const requests: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const runtime = createServerConversationRuntime({
    invoke: async (request) => {
      requests.push(request);
      return response(request.action, {
        message_page: {
          thread_id: directThreadId,
          messages: [
            message({
              author_role_id: "framework",
              body_text: "x".repeat(4000),
            }),
          ],
          next_before_thread_sequence: null,
        },
        framework_runs: [frameworkRun()],
        runs_next_cursor: null,
        run_request_ids: ["request-1"],
      });
    },
  });
  const page = await runtime.messages(workspaceId, directThreadId, {
    runCursor: 10,
    runRequestIds: ["request-1"],
  });
  assert.equal(page.framework_runs?.[0]?.run_handle, "opaque-scope-handle");
  assert.deepEqual(requests[0]?.arguments, {
    thread_id: directThreadId,
    before_thread_sequence: null,
    limit: 50,
    run_cursor: 10,
    run_request_ids: ["request-1"],
  });
  const deferredRuntime = createServerConversationRuntime({
    invoke: async (request) =>
      response(request.action, {
        message_page: {
          thread_id: directThreadId,
          messages: [message()],
          next_before_thread_sequence: null,
        },
        framework_state_error: "beichen.conversation_history_busy",
      }),
  });
  const deferredPage = await deferredRuntime.messages(
    workspaceId,
    directThreadId,
  );
  assert.equal(deferredPage.messages.length, 1);
  assert.equal(deferredPage.framework_runs, undefined);
  assert.equal(
    deferredPage.framework_state_error,
    "beichen.conversation_history_busy",
  );
});

test("strict Server content history overlays only proven framework and guest parts on authoritative rows", async () => {
  const rows = ["framework", "guest_framework", "guest_framework", "member", "guest_framework"].map((role, index) => message({
    message_id: `${index + 4}`.repeat(32), author_role_id: role,
    thread_sequence: index + 1, workspace_event_sequence: index + 2,
  }));
  const delivery = { response_id: "f".repeat(32), response_ordinal: 0, response_segment_count: 2, response_delivery_status: "delivered" };
  const framework = { ...delivery, response_id: "resp_existing-format", response_delivery_status: "publication_uncertain" };
  const runtime = createServerConversationRuntime({ invoke: async (request) => {
    assert.equal(request.action, "conversation.content_messages_list_v1");
    return response(request.action, { content_message_page: {
      version: 1, thread_id: directThreadId, next_before_thread_sequence: null,
      messages: rows.map((row, index) => ({
        message: index === 4 ? { ...row, ...delivery } : row,
        content: composeHumanConversationContent(row.body_text, []),
      })),
    }, message_parts: {
      [rows[0]!.message_id]: framework,
      [rows[1]!.message_id]: { ...delivery, body_text: "override", author_member_id: "f".repeat(32) },
      [rows[2]!.message_id]: { ...delivery, response_ordinal: 2 },
      [rows[3]!.message_id]: delivery,
      ["9".repeat(32)]: delivery,
    } });
  } });
  const page = await runtime.contentMessages!(workspaceId, directThreadId);
  assert.deepEqual(page.messages.map((row) => row.response_id), [framework.response_id, delivery.response_id,
    undefined, undefined, undefined]);
  assert.equal(page.messages[0]?.response_delivery_status, "publication_uncertain");
  assert.equal(page.messages[1]?.response_delivery_status, "delivered");
  assert.equal(page.messages[1]?.body_text, rows[1]?.body_text);
  assert.equal(page.messages[1]?.author_member_id, peerMemberId);
  await assert.rejects(runtime.contentMessages!(workspaceId, publicThreadId), /invalid message page/);
});
