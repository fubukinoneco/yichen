import assert from "node:assert/strict";
import test from "node:test";
import type {
  ServerConversationMessage,
  ServerConversationThreadSummary,
  WorkspacePageDeclaration,
  WorkspaceRemoteCapabilityInvokeRequest,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  type ConversationSessionMutation,
  type ConversationSessionSummary,
  remoteConversationDirectory,
} from "../src/platform/conversation-session-runtime.js";
import {
  createPersonalDeviceProjectionPorts,
  personalDeviceProjectionPresence,
  readPersonalDeviceProjectionSource,
} from "../src/platform/personal-device-projection-runtime.js";
import {
  RemoteMutationKeyLease,
  type WorkspaceCapabilityRuntimePort,
} from "../src/platform/remote-capability-runtime.js";

const personal = "1".repeat(32);
const server = "2".repeat(32);
const receiver = "3".repeat(32);
const owner = "4".repeat(64);
const ownerActor = "5".repeat(32);
const peerActor = "6".repeat(32);
const group = "7".repeat(32);
const mutation = "8".repeat(32);
const page: WorkspacePageDeclaration = {
  schema_version: 1,
  workspace_id: server,
  kind: "server",
  display_name: "Source projection",
  fixed_modules: [
    {
      module_id: "server.conversation",
      display_name: "Conversation",
      kind: "conversation",
      availability: "available",
      service_mode: "workspace_service",
    },
    {
      module_id: "server.pixel_room",
      display_name: "Room",
      kind: "pixel_room",
      availability: "available",
      service_mode: "workspace_service",
    },
  ],
  components: [],
  missing_components: [],
};

function remote(
  handler: (request: WorkspaceRemoteCapabilityInvokeRequest) => unknown,
) {
  const calls: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const runtime: WorkspaceCapabilityRuntimePort = {
    invoke: async (request) => {
      calls.push(request);
      return {
        content_id: request.content_id,
        action: request.action,
        data: handler(request),
      };
    },
  };
  return { runtime, calls };
}

test("trusted source page is bound to its personal owner/workspace, not the receiver", async () => {
  const fixture = remote(() => ({
    source_owner_id: owner,
    personal_workspace_id: personal,
    server_workspace_id: server,
    page,
  }));
  const source = await readPersonalDeviceProjectionSource(
    fixture.runtime,
    personal,
    owner,
  );
  assert.equal(source.page?.workspace_id, server);
  assert.equal(fixture.calls[0]?.workspace_id, personal);
  assert.equal(fixture.calls[0]?.content_id, "system.personal_projection");
  await assert.rejects(
    readPersonalDeviceProjectionSource(fixture.runtime, receiver, owner),
    /source_mismatch/,
  );
  await assert.rejects(
    readPersonalDeviceProjectionSource(
      fixture.runtime,
      personal,
      "9".repeat(64),
    ),
    /source_mismatch/,
  );
  const substituted = remote(() => ({
    source_owner_id: owner,
    personal_workspace_id: personal,
    server_workspace_id: server,
    page: { ...page, workspace_id: receiver },
  }));
  await assert.rejects(
    readPersonalDeviceProjectionSource(substituted.runtime, personal),
    /response_invalid/,
  );
});

test("missing/unavailable source never falls back to a receiver local server", async () => {
  const fixture = remote(() => ({
    source_owner_id: owner,
    personal_workspace_id: personal,
    server_workspace_id: null,
    page: null,
  }));
  const source = await readPersonalDeviceProjectionSource(
    fixture.runtime,
    personal,
  );
  assert.equal(source.page, null);
  const ports = createPersonalDeviceProjectionPorts(
    fixture.runtime,
    personal,
    source.serverWorkspaceId,
  );
  await assert.rejects(
    ports.conversation.directory(receiver),
    /source_unavailable/,
  );
  await assert.rejects(
    ports.conversation.sendMessage(
      receiver,
      { target: { kind: "public_room" }, bodyText: "hello" },
      new RemoteMutationKeyLease(() => mutation),
    ),
    /source_unavailable/,
  );
  assert.equal(fixture.calls.length, 1);
  const failed = remote(() => {
    throw new Error("remote.connection_refused");
  });
  await assert.rejects(
    readPersonalDeviceProjectionSource(failed.runtime, personal),
    /connection_refused/,
  );
  assert.equal(failed.calls.length, 1);
});

test("source directory, existing group send and read preserve the source actor and mutation binding", async () => {
  const thread: ServerConversationThreadSummary = {
    thread_id: group,
    kind: "group",
    display_name: "Existing group",
    peer_member_id: null,
    peer_role_id: null,
    peer_role_label: null,
    latest_thread_sequence: 1,
    latest_workspace_event_sequence: 1,
    last_read_thread_sequence: 0,
    unread_count: 1,
    last_message_preview: "hello",
    updated_at_unix_ms: 100,
  };
  const message: ServerConversationMessage = {
    message_id: "a".repeat(32),
    thread_id: group,
    author_member_id: ownerActor,
    author_display_name: "Source owner",
    author_role_id: "owner",
    author_role_label: "Owner",
    author_role_kind: "core_administrator",
    reply_to_message_id: null,
    body_text: "hello",
    thread_sequence: 1,
    workspace_event_sequence: 1,
    created_at_unix_ms: 100,
  };
  const fixture = remote((request) => {
    assert.equal(request.workspace_id, personal);
    assert.equal(request.arguments.expected_server_workspace_id, server);
    const action = String(request.arguments.action);
    let data: unknown;
    if (action === "conversation.directory")
      data = {
        directory: {
          public_history_visibility: "all_active_members",
          members: [
            {
              member_id: ownerActor,
              display_name: "Source owner",
              role_id: "owner",
              role_label: "Owner",
              is_self: true,
              presence: null,
            },
            {
              member_id: peerActor,
              display_name: "Source member",
              role_id: "member",
              role_label: "Member",
              is_self: false,
              presence: null,
            },
          ],
          next_after_member_id: null,
        },
      };
    else if (action === "conversation.threads_list")
      data = {
        thread_page: {
          threads: [thread],
          snapshot_workspace_event_sequence: 1,
          next_before_workspace_event_sequence: null,
          next_before_thread_id: null,
        },
      };
    else if (action === "conversation.message_send")
      data = { result: { thread, message } };
    else if (action === "conversation.read_update")
      data = { result: { thread_id: group, last_read_thread_sequence: 1 } };
    else throw new Error(`Unexpected action ${action}`);
    return { result: { content_id: "server.conversation", action, data } };
  });
  const ports = createPersonalDeviceProjectionPorts(
    fixture.runtime,
    personal,
    server,
  );
  assert.equal(
    (await ports.conversation.directory(server)).members.find(
      (member) => member.is_self,
    )?.member_id,
    ownerActor,
  );
  assert.equal(
    (await ports.conversation.threads(server)).threads[0]?.thread_id,
    group,
  );
  const sent = await ports.conversation.sendMessage(
    server,
    { target: { kind: "group", thread_id: group }, bodyText: "hello" },
    new RemoteMutationKeyLease(() => mutation),
  );
  assert.equal(sent.message.author_member_id, ownerActor);
  await ports.conversation.markRead(
    server,
    group,
    1,
    new RemoteMutationKeyLease(() => mutation),
  );
  for (const request of fixture.calls.filter(
    (request) => request.effect === "mutation",
  )) {
    assert.equal(request.idempotency_key, mutation);
    const arguments_ = request.arguments.arguments as Record<string, unknown>;
    assert.equal(arguments_.mutation_id, mutation);
    assert.equal(arguments_.author_member_id, undefined);
    assert.equal(arguments_.actor_id, undefined);
    assert.equal(arguments_.person_id, undefined);
    assert.equal(arguments_.role_id, undefined);
  }
  await assert.rejects(
    ports.conversation.directory(receiver),
    /source_mismatch/,
  );
  assert.equal(fixture.calls.length, 4);
});

test("projection exposes no group management, guest relay controls or source presence writes", async () => {
  const fixture = remote(() => {
    throw new Error("Forbidden request reached source");
  });
  const ports = createPersonalDeviceProjectionPorts(
    fixture.runtime,
    personal,
    server,
  );
  assert.equal(ports.conversation.createGroup, undefined);
  assert.equal(ports.conversation.dissolveGroup, undefined);
  assert.equal(ports.conversation.manageGroups, undefined);
  assert.equal(ports.conversation.manageDissolveGroup, undefined);
  assert.equal(ports.conversation.supportsHostGroupManagement, false);
  for (const action of [
    "conversation.group_create",
    "conversation.group_manage_dissolve",
    "conversation.guest_ai_pull",
    "conversation.guest_ai_register",
    "conversation.framework_cancel",
    "conversation.presence_update",
  ]) {
    await assert.rejects(
      ports.capability.invoke({
        workspace_id: server,
        content_id: "server.conversation",
        action,
        effect: "mutation",
        idempotency_key: mutation,
        arguments: {},
      }),
      /operation_forbidden/,
    );
  }
  await assert.rejects(
    ports.conversation.updatePresence(
      server,
      null,
      new RemoteMutationKeyLease(() => mutation),
    ),
    /operation_forbidden/,
  );
  personalDeviceProjectionPresence.acquireOnline(server)();
  const visual = personalDeviceProjectionPresence.acquireActivity(server);
  visual.clear();
  visual.release();
  personalDeviceProjectionPresence.clearActivity(server);
  assert.equal(fixture.calls.length, 0);
});

test("server session pages and receipts use the inner result; framework pages stay direct", async () => {
  const list = { state: "open", cursor: null } as const;
  const empty = { sessions: [], next_cursor: null };
  const direct = remote(() => empty);
  assert.deepEqual(await remoteConversationDirectory(direct.runtime, personal, "framework").list(list), empty);
  await assert.rejects(remoteConversationDirectory(direct.runtime, server, "server").list(list),
    (error: unknown) => error instanceof Error && "code" in error && error.code === "conversation.session_invalid_response");
  const wrapped = remote(() => ({ result: empty }));
  assert.deepEqual(await remoteConversationDirectory(wrapped.runtime, server, "server").list(list), empty);
});

test("trusted related-server sessions route only to their authenticated source with exact effects", async () => {
  const summary: ConversationSessionSummary = {
    session: { authority: "server", source_workspace_id: server, conversation_id: "b".repeat(32) },
    target: { kind: "member", member_id: peerActor }, title: "Managed AI conversation", state: "open",
    revision: 1, created_at_unix_ms: 100, updated_at_unix_ms: 100,
    capabilities: { send: true, rename: true, close: true },
  };
  const fixture = remote((request) => {
    const action = request.arguments.action;
    return { result: { content_id: "server.conversation", action,
      data: { result: action === "conversation.session_list" ? { sessions: [summary], next_cursor: null }
        : { session: summary, mutation_id: request.idempotency_key } },
    } };
  });
  const { capability } = createPersonalDeviceProjectionPorts(fixture.runtime, personal, server);
  const directory = remoteConversationDirectory(capability, server, "server");
  const list = { state: "open", cursor: null } as const;
  assert.deepEqual((await directory.list(list)).sessions, [summary]);
  const operations: readonly ConversationSessionMutation[] = [
    { kind: "create", request: { mutation_id: mutation, target: summary.target, title: summary.title } },
    { kind: "rename", request: { mutation_id: "c".repeat(32), session: summary.session, expected_revision: 1, title: "Renamed" } },
    { kind: "close", request: { mutation_id: "d".repeat(32), session: summary.session, expected_revision: 2 } },
  ];
  for (const operation of operations) {
    assert.deepEqual(await directory.mutate(operation), { session: summary, mutation_id: operation.request.mutation_id });
  }
  assert.deepEqual(fixture.calls, [
    { workspace_id: personal, content_id: "system.personal_projection", action: "personal_projection.capability",
      effect: "read_only", arguments: { expected_server_workspace_id: server, content_id: "server.conversation", action: "conversation.session_list", arguments: list } },
    ...operations.map((operation) => ({
      workspace_id: personal, content_id: "system.personal_projection", action: "personal_projection.capability",
      effect: "mutation", idempotency_key: operation.request.mutation_id,
      arguments: { expected_server_workspace_id: server, content_id: "server.conversation", action: `conversation.session_${operation.kind}`, arguments: operation.request },
    })),
  ]);
  await assert.rejects(remoteConversationDirectory(capability, receiver, "server").list(list), /source_mismatch/);
  await assert.rejects(capability.invoke({ workspace_id: server, content_id: "server.conversation", action: "conversation.session_close",
    effect: "read_only", arguments: {} }), /operation_forbidden/);
  assert.equal(fixture.calls.length, 4);
});

test("published asset and dynamic reads keep the source route while mutations remain closed", async () => {
  const fixture = remote((request) => {
    assert.equal(request.workspace_id, personal);
    assert.equal(request.arguments.expected_server_workspace_id, server);
    return {
      result: {
        content_id: "server.pixel_room",
        ...(request.action === "personal_projection.resource"
          ? { operation: request.arguments.operation }
          : { action: request.arguments.action }),
        data: { source: "existing-owner-room" },
      },
    };
  });
  const ports = createPersonalDeviceProjectionPorts(
    fixture.runtime,
    personal,
    server,
  );
  await ports.pixelRoom.capability.invoke({
    workspace_id: server,
    content_id: "server.pixel_room",
    action: "pixel_room.world_presence_list",
    effect: "read_only",
    arguments: {},
  });
  await ports.resource.invoke({
    workspace_id: server,
    content_id: "server.pixel_room",
    operation: "pixel_room.appearance.asset.read",
    effect: "read_only",
    arguments: { offset: 0, max_bytes: 16384 },
  });
  await assert.rejects(
    ports.resource.invoke({
      workspace_id: server,
      content_id: "server.pixel_room",
      operation: "pixel_room.appearance.publish.commit",
      effect: "mutation",
      idempotency_key: mutation,
      arguments: {},
    }),
    /operation_forbidden/,
  );
  assert.equal(fixture.calls.length, 2);
});
