import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import type {
  ServerConversationMember,
  ServerConversationThreadSummary,
  WorkspaceRemoteCapabilityInvokeRequest,
  WorkspaceRemoteCapabilityInvokeResult,
} from "../../../.tmp/yichen-contracts/index.js";
import { conversationThreadAuthority } from "../src/modules/conversation/conversation-authority.js";
import {
  ConversationGroupToolbar,
  ConversationMembersMenu,
  canManageConversationGroups,
} from "../src/modules/conversation/conversation-group-controls.js";
import {
  filterConversationThreadsForMembers,
  reconcileConversationContact,
} from "../src/modules/conversation/conversation-surface.js";
import { createAuthenticatedServerRuntimeBundle } from "../src/platform/authenticated-server-runtime-bundle.js";
import {
  RemoteMutationKeyLease,
  type WorkspaceCapabilityRuntimePort,
} from "../src/platform/remote-capability-runtime.js";
import {
  createServerConversationRuntime,
  listAllConversationThreads,
  listAllManagedGroups,
  listAllThreadMembers,
  SERVER_CONVERSATION_CONTENT_ID,
} from "../src/platform/server-conversation-runtime.js";

const workspace = "a".repeat(32);
const groupId = "b".repeat(32);
const creator = "1".repeat(32);
const peer = "2".repeat(32);
const members: ServerConversationMember[] = [
  {
    member_id: creator,
    display_name: "Alice",
    role_id: "member",
    role_label: "Member",
    is_self: true,
    presence: null,
  },
  {
    member_id: peer,
    display_name: "Bob",
    role_id: "member",
    role_label: "Member",
    is_self: false,
    presence: null,
  },
];
const group = {
  thread_id: groupId,
  display_name: "Test group",
  creator_member_id: creator,
  member_count: 2,
  created_at_unix_ms: 100,
};
const summary: ServerConversationThreadSummary = {
  thread_id: groupId,
  kind: "group",
  display_name: group.display_name,
  peer_member_id: null,
  peer_role_id: null,
  peer_role_label: null,
  latest_thread_sequence: 0,
  latest_workspace_event_sequence: 0,
  last_read_thread_sequence: 0,
  unread_count: 0,
  last_message_preview: "",
  updated_at_unix_ms: 100,
};

function response(
  action: string,
  data: unknown,
): WorkspaceRemoteCapabilityInvokeResult {
  return { content_id: SERVER_CONVERSATION_CONTENT_ID, action, data };
}

test("group create and creator dissolve use authenticated mutations without sender or owner claims", async () => {
  const calls: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const runtime = createServerConversationRuntime({
    invoke: async (request) => {
      calls.push(request);
      return response(request.action, {
        result:
          request.action === "conversation.group_create"
            ? group
            : { thread_id: groupId, dissolved_at_unix_ms: 101 },
      });
    },
  });
  assert.ok(runtime.createGroup);
  assert.ok(runtime.dissolveGroup);
  assert.deepEqual(
    await runtime.createGroup(
      workspace,
      { displayName: " Test group ", memberIds: [peer] },
      new RemoteMutationKeyLease(),
    ),
    group,
  );
  await runtime.dissolveGroup(workspace, groupId, new RemoteMutationKeyLease());
  for (const call of calls) {
    assert.equal(call.workspace_id, workspace);
    assert.equal(call.effect, "mutation");
    const args = call.arguments as Record<string, unknown>;
    assert.equal(args.mutation_id, call.idempotency_key);
    for (const forbidden of [
      "session",
      "creator_member_id",
      "owner",
      "origin",
      "author_member_id",
    ])
      assert.equal(forbidden in args, false);
  }
  assert.deepEqual(
    (calls[0]?.arguments as Record<string, unknown>).member_ids,
    [peer],
  );
  assert.equal(
    (calls[0]?.arguments as Record<string, unknown>).display_name,
    group.display_name,
  );
  assert.equal(calls[1]?.action, "conversation.group_dissolve");
});

test("management uses the actual authenticated local IPC and remote runtimes never send it", async () => {
  const calls: { tauri: string; protocol: string; payload: unknown }[] = [];
  const bundle = createAuthenticatedServerRuntimeBundle(
    "group-test",
    async <TRequest, TResponse>(
      tauri: string,
      protocol: string,
      payload: TRequest,
    ): Promise<TResponse> => {
      calls.push({ tauri, protocol, payload });
      const request = payload as WorkspaceRemoteCapabilityInvokeRequest;
      return response(
        request.action,
        request.action === "conversation.group_manage_list"
          ? { group_page: { groups: [group], next_after_thread_id: null } }
          : { result: { thread_id: groupId, dissolved_at_unix_ms: 101 } },
      ) as TResponse;
    },
  );
  const local = bundle.localServerConversation;
  const remote = bundle.remoteConversation;
  assert.ok(local.manageGroups);
  assert.ok(local.manageDissolveGroup);
  assert.ok(remote.manageGroups);
  assert.ok(remote.manageDissolveGroup);
  assert.equal(canManageConversationGroups(local, local, "split"), true);
  assert.equal(canManageConversationGroups(remote, local, "split"), false);
  assert.equal(canManageConversationGroups(local, local, "contacts"), false);
  assert.deepEqual(await listAllManagedGroups(workspace, local), [group]);
  await local.manageDissolveGroup(
    workspace,
    groupId,
    new RemoteMutationKeyLease(),
  );
  const sent = calls.length;
  await assert.rejects(remote.manageGroups(workspace), /local-host/);
  await assert.rejects(
    remote.manageDissolveGroup(
      workspace,
      groupId,
      new RemoteMutationKeyLease(),
    ),
    /local-host/,
  );
  assert.equal(calls.length, sent);
  assert.equal(calls.length, 2);
  assert.ok(
    calls.every(
      (call) =>
        call.tauri === "server_local_capability_invoke" &&
        call.protocol === "server.local_capability.invoke",
    ),
  );
});

test("actual participant pagination includes offline members and rejects foreign thread pages", async () => {
  const calls: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const runtime = createServerConversationRuntime({
    invoke: async (request) => {
      calls.push(request);
      const after = (request.arguments as Record<string, unknown>)
        .after_member_id;
      return response(request.action, {
        member_page: {
          thread_id: groupId,
          kind: "group",
          creator_member_id: creator,
          members: after === null ? [members[0]] : [members[1]],
          next_after_member_id: after === null ? creator : null,
        },
      });
    },
  });
  const page = await listAllThreadMembers(workspace, groupId, runtime);
  assert.deepEqual(page.members, members);
  assert.ok(page.members.every((member) => member.presence === null));
  assert.equal(calls[0]?.action, "conversation.thread_members");
  assert.equal(
    (calls[1]?.arguments as Record<string, unknown>).after_member_id,
    creator,
  );
  const wrong = createServerConversationRuntime({
    invoke: async (request) =>
      response(request.action, {
        member_page: { ...page, thread_id: "c".repeat(32) },
      }),
  });
  await assert.rejects(
    listAllThreadMembers(workspace, groupId, wrong),
    /participant/,
  );
});

test("participant pagination cannot silently change creator or repeat a cursor", async () => {
  let reads = 0;
  const runtime = createServerConversationRuntime({
    invoke: async (request) => {
      reads += 1;
      return response(request.action, {
        member_page: {
          thread_id: groupId,
          kind: "group",
          creator_member_id: reads === 1 ? creator : peer,
          members: [reads === 1 ? members[0] : members[1]],
          next_after_member_id: reads === 1 ? creator : null,
        },
      });
    },
  });
  await assert.rejects(
    listAllThreadMembers(workspace, groupId, runtime),
    /scope changed/,
  );
});

test("new empty groups page with event zero and retain the stable thread tie breaker", async () => {
  const calls: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const second = { ...summary, thread_id: "c".repeat(32) };
  const runtime = createServerConversationRuntime({
    invoke: async (request) => {
      calls.push(request);
      const next =
        (request.arguments as Record<string, unknown>).before_thread_id !==
        null;
      return response(request.action, {
        thread_page: {
          threads: next ? [second] : [summary],
          snapshot_workspace_event_sequence: 1,
          next_before_workspace_event_sequence: next ? null : 0,
          next_before_thread_id: next ? null : groupId,
        },
      });
    },
  });
  assert.deepEqual(await listAllConversationThreads(workspace, runtime), [
    summary,
    second,
  ]);
  assert.equal(
    (calls[1]?.arguments as Record<string, unknown>)
      .before_workspace_event_sequence,
    0,
  );
  assert.equal(
    (calls[1]?.arguments as Record<string, unknown>).before_thread_id,
    groupId,
  );
});

test("group send responses bind to the exact group, never a direct peer or public thread", async () => {
  const make = (threadId: string) =>
    createServerConversationRuntime({
      invoke: async (request) =>
        response(request.action, {
          result: {
            thread: {
              ...summary,
              thread_id: threadId,
              latest_thread_sequence: 1,
              latest_workspace_event_sequence: 2,
              unread_count: 1,
            },
            message: {
              message_id: "d".repeat(32),
              thread_id: threadId,
              author_member_id: creator,
              author_display_name: "Alice",
              author_role_id: "member",
              author_role_label: "Member",
              author_role_kind: "member",
              reply_to_message_id: null,
              body_text: "Hello",
              thread_sequence: 1,
              workspace_event_sequence: 2,
              created_at_unix_ms: 101,
            },
          },
        }),
    });
  const input = {
    target: { kind: "group", thread_id: groupId } as const,
    bodyText: "Hello",
  };
  const valid = await make(groupId).sendMessage(
    workspace,
    input,
    new RemoteMutationKeyLease(),
  );
  assert.equal(valid.thread.kind, "group");
  await assert.rejects(
    make("c".repeat(32)).sendMessage(
      workspace,
      input,
      new RemoteMutationKeyLease(),
    ),
    /send result/,
  );
});

test("group selection comes from shared thread membership, not the public member directory", () => {
  assert.deepEqual(filterConversationThreadsForMembers([summary], []), [
    summary,
  ]);
  assert.equal(
    reconcileConversationContact(`server:group:${groupId}`, [], [summary]),
    `server:group:${groupId}`,
  );
  assert.equal(
    reconcileConversationContact(`server:group:${groupId}`, members, []),
    "server:public",
  );
  const runtime = {};
  const primary = conversationThreadAuthority(
    runtime,
    workspace,
    `server:group:${groupId}`,
  );
  const projection = conversationThreadAuthority(
    runtime,
    workspace,
    `server:group:${groupId}`,
  );
  assert.equal(primary, projection);
  primary.setDraft("Shared draft");
  assert.equal(projection.snapshot().draft, "Shared draft");
  assert.notEqual(
    primary,
    conversationThreadAuthority(
      runtime,
      "c".repeat(32),
      `server:group:${groupId}`,
    ),
  );
  const directory = conversationThreadAuthority(
    runtime,
    workspace,
    "server:directory",
  );
  const lease = directory.beginSend();
  assert.ok(lease);
  directory.notifyAcceptedMutation();
  assert.equal(
    directory.snapshot().sending,
    true,
    "another mutation cannot finish an in-flight creation",
  );
  assert.equal(directory.snapshot().commitRevision, 1);
  directory.finishMutation(true);
  assert.equal(directory.snapshot().commitRevision, 2);
});

test("main toolbar exposes creation and only local management; room projection retains read-only member entry", () => {
  const capability: WorkspaceCapabilityRuntimePort = {
    invoke: async () => {
      throw new Error("No rendering-time request");
    },
  };
  const runtime = createServerConversationRuntime(capability);
  const normal = renderToStaticMarkup(
    <ConversationGroupToolbar
      runtime={runtime}
      workspaceId={workspace}
      members={members}
      allowManagement={false}
      onCreated={async () => {}}
    />,
  );
  assert.ok(normal.includes('aria-label="创建群聊"'));
  assert.equal(normal.includes('aria-label="管理群聊"'), false);
  const local = renderToStaticMarkup(
    <ConversationGroupToolbar
      runtime={runtime}
      workspaceId={workspace}
      members={members}
      allowManagement
      onCreated={async () => {}}
    />,
  );
  assert.ok(local.includes('aria-label="管理群聊"'));
  const projected = renderToStaticMarkup(
    <ConversationMembersMenu
      runtime={runtime}
      workspaceId={workspace}
      threadId={groupId}
      name="Test group"
      allowDissolve={false}
    />,
  );
  assert.ok(projected.includes('aria-label="群成员"'));
  assert.equal(projected.includes("创建群聊"), false);
  assert.equal(projected.includes("管理群聊"), false);
  assert.equal(projected.includes("解散"), false);
  const source = readFileSync(
    "apps/yichen-desktop-ui/src/modules/conversation/conversation-surface.tsx",
    "utf8",
  );
  assert.ok(
    source.includes('presentation === "split" ? <ConversationGroupToolbar') ||
      /presentation === "split"[\s\S]{0,80}<ConversationGroupToolbar/.test(
        source,
      ),
  );
  assert.ok(source.includes('allowDissolve={presentation === "split"}'));
});
