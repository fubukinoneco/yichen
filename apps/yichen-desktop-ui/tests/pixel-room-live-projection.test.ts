import assert from "node:assert/strict";
import test from "node:test";
import type {
  BeichenActivitySnapshot,
  BeichenConversationLiveBodyEvent,
  BeichenConversationLiveReady,
  ConversationLiveBody,
  ConversationLivePollResult,
  WorkspaceRemoteCapabilityInvokeResult,
} from "../../../.tmp/yichen-contracts/index.js";
import { conversationThreadAuthority } from "../src/modules/conversation/conversation-authority.js";
import { WorldRoomSession } from "../src/modules/pixel-room/world-session.js";
import {
  projectRoomLiveSpeech,
  ROOM_LIVE_SPEECH_DURATION_MS,
  RoomLiveSpeech,
  type RoomSpeechContext,
} from "../src/modules/pixel-room/world-speech.js";
import {
  BeichenActivityStore,
  coarseBeichenActivity,
  RemoteBeichenActivityStore,
  validActivitySnapshot,
} from "../src/platform/beichen-activity-store.js";
import {
  type ConversationLivePorts,
  parseConversationLivePoll,
  parsePersonalConversationLivePoll,
  subscribeConversationLive,
  validConversationLiveBody,
} from "../src/platform/conversation-live-runtime.js";
import { invokeConversationRead } from "../src/platform/conversation-read-authority.js";
import type { PersonalConversationRuntimePort } from "../src/platform/personal-conversation-runtime.js";
import { RemoteWorkspaceConnectionState } from "../src/platform/remote-capability-runtime.js";
import { CONVERSATION_THREADS_LIST_ACTION } from "../src/platform/server-conversation-runtime.js";
import {
  createServerWorldRuntime,
  PIXEL_ROOM_WORLD_PRESENCE_LIST_ACTION,
  PIXEL_ROOM_WORLD_READ_ACTION,
} from "../src/platform/server-pixel-room-world-runtime.js";

class Clock {
  now = 0;
  readonly tasks = new Map<number, { at: number; callback: () => void }>();
  #next = 0;
  setTimeout = (callback: () => void, delayMs: number): unknown => {
    const id = ++this.#next;
    this.tasks.set(id, { at: this.now + delayMs, callback });
    return id;
  };
  clearTimeout = (id: unknown): void => {
    this.tasks.delete(id as number);
  };
  advance(ms: number): void {
    this.now += ms;
    for (const [id, task] of [...this.tasks])
      if (task.at <= this.now) {
        this.tasks.delete(id);
        task.callback();
      }
  }
  delay(): number {
    return Math.min(
      ...[...this.tasks.values()].map((task) => task.at - this.now),
    );
  }
}
function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}
const flush = async () => {
  for (let index = 0; index < 12; index += 1) await Promise.resolve();
};
const body = (
  overrides: Partial<ConversationLiveBody> = {},
): ConversationLiveBody => ({
  sequence: 11,
  channel: "native",
  workspace_id: "personal",
  conversation_id: "desktop-conversation",
  message_id: "message",
  author_id: "beichen",
  role: "assistant",
  text: "正式正文",
  ...overrides,
});
const context: RoomSpeechContext = {
  ownerId: "owner",
  workspaceId: "personal",
  mode: "personal",
  selfActorId: "owner-actor",
  assistantActorId: "beichen-actor",
  publicConversationIds: ["actual-public-thread"],
  actors: [
    { actorId: "owner-actor", authorId: "owner" },
    { actorId: "beichen-actor", authorId: "beichen" },
  ],
};
const publicBody = (overrides: Partial<ConversationLiveBody> = {}): ConversationLiveBody =>
  body({ channel: "server_framework", conversation_id: "actual-public-thread", ...overrides });
const snapshot = (
  revision = 1,
  channels: BeichenActivitySnapshot["channels"] = [],
): BeichenActivitySnapshot => ({
  owner_id: "owner",
  workspace_id: "personal",
  stream_id: "worker",
  revision,
  updated_at_unix_ms: 1,
  channels,
});

test("owner-native and guest views use validated scene authors for live public speech only", async () => {
  const ownerId = "a".repeat(64);
  const workspaceId = "b".repeat(32);
  const ownerMemberId = "c".repeat(32);
  const hostAiId = "d".repeat(32);
  const guestMemberId = "e".repeat(32);
  const guestAiId = "f".repeat(32);
  const personalWorkspaceId = "1".repeat(32);
  const publicThreadId = "2".repeat(32);
  const privateThreadId = "3".repeat(32);
  const guestId = `member:${guestMemberId}`;
  const companionId = `beichen:${guestMemberId}`;
  const sceneActor = (actorId: string, memberId: string | null) => ({
    actor_id: actorId,
    member_id: memberId,
    display_name: "Actor",
    owner_label: "Actor",
    map_id: "home",
    position: { column: 1, row: 1 },
    pose: "standing",
    status_text: "",
    furniture_instance_id: null,
    use_point_id: null,
    updated_at_unix_ms: 1,
    expires_at_unix_ms: null,
  });
  const hostActors = [sceneActor("owner", ownerMemberId), sceneActor("beichen", null)];
  const publicThread = {
    thread_id: publicThreadId,
    kind: "public_room",
    display_name: "Public room",
    peer_member_id: null,
    peer_role_id: null,
    peer_role_label: null,
    latest_thread_sequence: 1,
    latest_workspace_event_sequence: 2,
    last_read_thread_sequence: 0,
    unread_count: 1,
    last_message_preview: "Earlier public message",
    updated_at_unix_ms: 1,
  };
  const sharedBody = (overrides: Partial<ConversationLiveBody> = {}) => ({
    body: body({ channel: "server_framework", workspace_id: workspaceId, author_id: guestMemberId,
      role: "user", conversation_id: publicThreadId, ...overrides }),
    principal: null,
  });
  for (const viewer of [ownerMemberId, guestMemberId]) {
    const calls: string[] = [];
    let rows = hostActors;
    const runtime = createServerWorldRuntime(workspaceId, {
      runtimeKey: `room-speech:${viewer}`,
      capability: {
        async invoke(request) {
          assert.equal(request.workspace_id, workspaceId);
          assert.equal(request.effect, "read_only");
          calls.push(request.action);
          let data: unknown;
          switch (request.action) {
            case PIXEL_ROOM_WORLD_READ_ACTION:
              data = { range: {
                revision: 0, source_revision: 0, source_channel: "published",
                fragment: "{", next_byte_offset: 1, total_byte_length: 2,
                current_member_id: viewer, current_member_display_name: "Viewer",
                role_kind: viewer === ownerMemberId ? "core_administrator" : "member",
                published_source: { owner_person_id: ownerId, personal_workspace_id: personalWorkspaceId,
                  owner_member_id: ownerMemberId, framework_actor_id: hostAiId },
              } };
              break;
            case PIXEL_ROOM_WORLD_PRESENCE_LIST_ACTION:
              data = { snapshot: {
                actors: rows, current_member_id: viewer, world_revision: 0,
                server_beichen_activity: null, server_beichen_status_text: null, server_beichen_updated_at_unix_ms: null,
              } };
              break;
            case "conversation.guest_ai_directory":
              data = { actors: [{ actor_id: guestAiId, owner_member_id: guestMemberId,
                source_workspace_id: "4".repeat(32), display_name: "Actor", avatar_data_url: null, enabled: true }],
                next_after_actor_id: null };
              break;
            case CONVERSATION_THREADS_LIST_ACTION:
              data = { thread_page: {
                threads: [publicThread, { ...publicThread, thread_id: privateThreadId, kind: "group",
                  latest_workspace_event_sequence: 1, last_message_preview: "Private group message" }],
                snapshot_workspace_event_sequence: 2, next_before_workspace_event_sequence: null, next_before_thread_id: null,
              } };
              break;
            default:
              assert.fail(`Unexpected read: ${request.action}`);
          }
          return { content_id: request.content_id, action: request.action, data };
        },
      },
      resource: { invoke: async () => assert.fail("Unexpected resource request") },
    });
    const signal = new AbortController().signal;
    const selfActorId = viewer === ownerMemberId ? "owner" : guestId;
    const readContext = async (): Promise<RoomSpeechContext> => {
      const presence = await runtime.readPresence(signal);
      const authors = runtime.publicAuthors();
      const sceneIds = new Set([selfActorId, "beichen", ...presence.actors.map((actor) => actor.id)]);
      return {
        ownerId, workspaceId: runtime.workspaceId, mode: "server", selfActorId, assistantActorId: "beichen",
        publicConversationIds: runtime.publicConversationIds(),
        actors: [...sceneIds].flatMap((actorId) => {
          const authorId = authors[actorId];
          return authorId === undefined ? [] : [{ actorId, authorId }];
        }),
      };
    };
    try {
      assert.deepEqual(runtime.publicAuthors(), {});
      await runtime.loadPublishedSource(signal);
      let displayed: ReadonlyMap<string, string> = new Map();
      const speech = new RoomLiveSpeech((value) => { displayed = value; }, new Clock());
      speech.receive(sharedBody({ message_id: "missed" }), await readContext());
      assert.equal(displayed.size, 0);

      rows = [...hostActors, sceneActor(guestId, guestMemberId), sceneActor(companionId, guestMemberId)];
      const shared = await readContext();
      assert.deepEqual(shared.publicConversationIds, [publicThreadId]);
      assert.equal(displayed.size, 0, "presence refresh never replays a missed body or thread preview");
      assert.deepEqual(runtime.publicAuthors(), {
        owner: ownerMemberId, beichen: hostAiId, [guestId]: guestMemberId, [companionId]: guestAiId,
      });
      for (const [authorId, actorId] of [[ownerMemberId, "owner"], [hostAiId, "beichen"],
        [guestMemberId, guestId], [guestAiId, companionId]] as const) {
        assert.equal(projectRoomLiveSpeech(sharedBody({ author_id: authorId }), shared)?.actorId, actorId);
      }
      for (const privateBody of [
        sharedBody({ conversation_id: privateThreadId }),
        sharedBody({ channel: "personal_framework", workspace_id: personalWorkspaceId }),
        sharedBody({ channel: "qq" }),
        sharedBody({ author_id: ownerId }),
        sharedBody({ author_id: "5".repeat(32) }),
      ]) assert.equal(projectRoomLiveSpeech(privateBody, shared), null);
      speech.receive(sharedBody({ message_id: "fresh" }), shared);
      assert.deepEqual([...displayed], [[guestId, sharedBody().body.text]]);
      speech.clear();

      rows = [...hostActors, sceneActor(guestId, "5".repeat(32))];
      await assert.rejects(runtime.readPresence(signal), /pixel_room\.invalid_payload/u);
      runtime.suspendDisplayMedia();
      assert.equal(runtime.publicAuthors()[guestId], undefined);
      assert.deepEqual(calls, [PIXEL_ROOM_WORLD_READ_ACTION, PIXEL_ROOM_WORLD_PRESENCE_LIST_ACTION,
        CONVERSATION_THREADS_LIST_ACTION, PIXEL_ROOM_WORLD_PRESENCE_LIST_ACTION, "conversation.guest_ai_directory",
        PIXEL_ROOM_WORLD_PRESENCE_LIST_ACTION]);
    } finally {
      runtime.dispose();
    }
  }
});

test("same scoped conversation views share draft, send flight and retry lease, never selection", () => {
  const runtime = {};
  const first = conversationThreadAuthority(runtime, "workspace", "member:a");
  const second = conversationThreadAuthority(runtime, "workspace", "member:a");
  assert.equal(first, second);
  first.setDraft("hello");
  assert.equal(second.snapshot().draft, "hello");
  const lease = first.beginSend();
  assert.ok(lease);
  const key = lease.keyFor("hello");
  assert.equal(second.beginSend(), null);
  first.finishSend(false, "hello", null);
  const retry = second.beginSend();
  assert.equal(retry?.keyFor("hello"), key);
  second.finishSend(true, "hello", null);
  assert.equal(first.snapshot().draft, "");
  assert.equal(first.snapshot().commitRevision, 1);
  assert.notEqual(
    first,
    conversationThreadAuthority(runtime, "other", "member:a"),
  );
  assert.notEqual(
    first,
    conversationThreadAuthority({}, "workspace", "member:a"),
  );
  assert.notEqual(
    first,
    conversationThreadAuthority(runtime, "workspace", "member:b"),
  );
});

test("in-flight read coalescing is scoped and excludes live polls and mutations", async () => {
  const pending = deferred<WorkspaceRemoteCapabilityInvokeResult>();
  let calls = 0;
  const runtime = {
    invoke: () => {
      calls += 1;
      return pending.promise;
    },
  };
  const request = {
    workspace_id: "w",
    content_id: "framework.beichen",
    action: "framework.messages",
    effect: "read_only" as const,
    arguments: {},
  };
  const one = invokeConversationRead(runtime, request);
  assert.equal(one, invokeConversationRead(runtime, request));
  void invokeConversationRead(runtime, {
    ...request,
    action: "framework.live_poll",
  });
  void invokeConversationRead(runtime, {
    ...request,
    action: "framework.live_poll",
  });
  assert.equal(calls, 3);
  pending.resolve({
    content_id: request.content_id,
    action: request.action,
    data: {},
  });
  await one;
  await invokeConversationRead(runtime, request);
  assert.equal(calls, 4);
});

test("live speech requires exact proven public thread and never infers private personal callers", () => {
  assert.deepEqual(
    projectRoomLiveSpeech({ body: publicBody(), principal: null }, context),
    { actorId: "beichen-actor", text: "正式正文" },
  );
  assert.equal(projectRoomLiveSpeech({ body: body(), principal: null }, context), null);
  assert.equal(projectRoomLiveSpeech({ body: publicBody({ conversation_id: "private-thread" }), principal: null }, context), null);
  assert.equal(projectRoomLiveSpeech({ body: publicBody(), principal: null }, { ...context, publicConversationIds: [] }), null);
  assert.equal(projectRoomLiveSpeech({ body: publicBody(), principal: null }, { ...context,
    actors: [...context.actors, { actorId: "different-source-ai", authorId: "beichen" }] }), null, "ambiguous actual author never chooses another source");
  assert.equal(
    projectRoomLiveSpeech(
      { body: body({ workspace_id: "server" }), principal: null },
      context,
    ),
    null,
  );
  assert.equal(
    projectRoomLiveSpeech(
      { body: body({ channel: "qq" }), principal: null },
      context,
    ),
    null,
  );
  const peer = { ...context, mode: "trusted_device" as const };
  const user = body({
    channel: "personal_framework",
    role: "user",
    author_id: "account",
  });
  assert.equal(
    projectRoomLiveSpeech(
      {
        body: user,
        principal: { accountId: "account", personId: "other-person" },
      },
      peer,
    ),
    null,
  );
  assert.equal(
    projectRoomLiveSpeech({ body: user, principal: null }, peer),
    null,
  );
  assert.equal(
    projectRoomLiveSpeech(
      { body: user, principal: { accountId: "account", personId: "owner" } },
      peer,
    ),
    null,
  );
  assert.equal(
    projectRoomLiveSpeech(
      { body: body({ channel: "server_framework" }), principal: null },
      peer,
    ),
    null,
  );
});

test("speech is exactly ten minutes and a fresh sentence replaces its actor timer", () => {
  const clock = new Clock();
  let displayed: ReadonlyMap<string, string> = new Map();
  const speech = new RoomLiveSpeech((value) => {
    displayed = value;
  }, clock);
  assert.equal(ROOM_LIVE_SPEECH_DURATION_MS, 600_000);
  speech.receive({ body: publicBody(), principal: null }, context);
  clock.advance(599_999);
  assert.equal(displayed.get("beichen-actor"), "正式正文");
  speech.receive(
    { body: publicBody({ message_id: "next", text: "下一句" }), principal: null },
    context,
  );
  clock.advance(1);
  assert.equal(displayed.get("beichen-actor"), "下一句");
  clock.advance(599_999);
  assert.equal(displayed.size, 0);
  speech.receive({ body: publicBody(), principal: null }, context);
  speech.clear();
  assert.equal(displayed.size, 0);
  assert.equal(clock.tasks.size, 0);
});

test("native live ACK barrier rejects old/replayed events without assuming sequence delivery order", async () => {
  const acknowledgement = deferred<BeichenConversationLiveReady>();
  let emit!: (event: BeichenConversationLiveBodyEvent) => void;
  let epoch = "";
  let received = 0;
  let stopped = false;
  const ports: ConversationLivePorts = {
    ...new Clock(),
    setTimeout: () => 0,
    clearTimeout: () => undefined,
    epoch: () => "epoch",
    listen: async (listener) => {
      emit = listener;
      return () => {
        stopped = true;
      };
    },
    ready: async (_session, subscription) => {
      epoch = subscription;
      return acknowledgement.promise;
    },
  };
  const stop = subscribeConversationLive(
    {
      kind: "native",
      workspaceId: "personal",
      conversationId: "desktop-conversation",
    },
    "owner",
    () => {
      received += 1;
    },
    () => undefined,
    ports,
  );
  await flush();
  emit({ owner_id: "owner", stream_id: "worker", body: body() });
  assert.equal(received, 0);
  acknowledgement.resolve({
    owner_id: "owner",
    workspace_id: "personal",
    session_id: "desktop-conversation",
    subscription_id: epoch,
    stream_id: "worker",
    sequence: 10,
  });
  await flush();
  emit({
    owner_id: "owner",
    stream_id: "worker",
    body: body({ sequence: 10 }),
  });
  emit({ owner_id: "foreign", stream_id: "worker", body: body() });
  emit({
    owner_id: "owner",
    stream_id: "worker",
    body: body({ channel: "qq" }),
  });
  emit({
    owner_id: "owner",
    stream_id: "worker",
    body: body({ sequence: 15, message_id: "newer" }),
  });
  emit({
    owner_id: "owner",
    stream_id: "worker",
    body: body({ sequence: 11, message_id: "late-ack" }),
  });
  emit({
    owner_id: "owner",
    stream_id: "worker",
    body: body({ sequence: 11, message_id: "late-ack" }),
  });
  assert.equal(received, 2);
  stop();
  emit({
    owner_id: "owner",
    stream_id: "worker",
    body: body({ message_id: "closed" }),
  });
  assert.equal(received, 2);
  assert.equal(stopped, true);
});

test("native busy readiness retries are bounded and activity events cannot bypass backoff", async () => {
  const clock = new Clock();
  let emit!: (event: BeichenConversationLiveBodyEvent) => void;
  let emitActivity!: (value: BeichenActivitySnapshot) => void;
  let attempts = 0;
  let stream = "worker";
  let received = 0;
  let resets = 0;
  let epoch = 0;
  const stop = subscribeConversationLive(
    {
      kind: "native",
      workspaceId: "personal",
      conversationId: "desktop-conversation",
    },
    "owner",
    () => {
      received += 1;
    },
    () => {
      resets += 1;
    },
    {
      ...clock,
      epoch: () => `epoch-${++epoch}`,
      listen: async (listener) => {
        emit = listener;
        return () => undefined;
      },
      listenActivity: async (listener) => {
        emitActivity = listener;
        return () => undefined;
      },
      ready: async (_session, subscription) => {
        attempts += 1;
        if (attempts <= 2) throw new Error("beichen.live_busy");
        return {
          owner_id: "owner",
          workspace_id: "personal",
          session_id: "desktop-conversation",
          subscription_id: subscription,
          stream_id: stream,
          sequence: 12,
        };
      },
    },
  );
  await flush();
  assert.equal(attempts, 1);
  assert.equal(clock.delay(), 1000);
  emitActivity(snapshot(2, [{ channel: "native", phase: "tool" }]));
  emit({ owner_id: "owner", stream_id: "worker", body: body() });
  await flush();
  assert.equal(attempts, 1);
  assert.equal(received, 0);
  clock.advance(1000);
  await flush();
  assert.equal(attempts, 2);
  assert.equal(clock.delay(), 2000);
  emitActivity(snapshot(3, [{ channel: "native", phase: "responding" }]));
  await flush();
  assert.equal(attempts, 2);
  clock.advance(2000);
  await flush();
  assert.equal(attempts, 3);
  emit({ owner_id: "owner", stream_id: "worker", body: body() });
  assert.equal(received, 0);
  emit({
    owner_id: "owner",
    stream_id: "worker",
    body: body({ sequence: 13 }),
  });
  assert.equal(received, 1);
  stream = "restarted";
  emitActivity({ ...snapshot(1), stream_id: stream });
  await flush();
  const resetsAfterRestart = resets;
  emitActivity(snapshot(4));
  emit({
    owner_id: "owner",
    stream_id: "worker",
    body: body({ sequence: 20 }),
  });
  assert.equal(resets, resetsAfterRestart);
  assert.equal(attempts, 4);
  assert.equal(received, 1);
  stop();
  assert.equal(clock.tasks.size, 0);
});

test("remote live polls are epoch scoped, caller checked and independent of history", async () => {
  const connectionState = new RemoteWorkspaceConnectionState();
  const pending = deferred<WorkspaceRemoteCapabilityInvokeResult>();
  let requestedEpoch = "";
  const runtime = {
    connectionState,
    invoke: async (request: { arguments: unknown }) => {
      requestedEpoch = (request.arguments as { epoch: string }).epoch;
      return pending.promise;
    },
  };
  const target = {
    kind: "personal" as const,
    workspaceId: "personal",
    runtime,
  };
  const reply = (
    epoch: string,
    overrides = {},
  ): WorkspaceRemoteCapabilityInvokeResult => ({
    content_id: "framework.beichen",
    action: "framework.live_poll",
    data: {
      epoch,
      event: body({
        channel: "personal_framework",
        conversation_id: "account",
      }),
      caller_account_id: "account",
      caller_person_id: "owner",
      ...overrides,
    },
  });
  assert.equal(
    parseConversationLivePoll(reply("e"), target, "e").principal?.personId,
    "owner",
  );
  const explicit = { ...target, conversationId: "1".repeat(32) };
  const authenticatedAccount = "a".repeat(64);
  const selectedUser = body({ channel: "personal_framework", conversation_id: explicit.conversationId, role: "user", author_id: authenticatedAccount });
  assert.equal(parseConversationLivePoll(reply("e", { event: selectedUser, caller_account_id: authenticatedAccount }), explicit, "e").event?.conversation_id, explicit.conversationId);
  assert.throws(() => parseConversationLivePoll(reply("e", { event: { ...selectedUser, author_id: explicit.conversationId }, caller_account_id: authenticatedAccount }), explicit, "e"), /principal/u);
  assert.throws(() => parseConversationLivePoll(reply("e"), explicit, "e"), /scope/u);
  assert.equal(
    parseConversationLivePoll(
      reply("e", {
        activity: {
          stream_id: "peer-worker",
          revision: 2,
          channels: [{ channel: "qq", phase: "thinking" }],
        },
      }),
      target,
      "e",
    ).activity?.stream_id,
    "peer-worker",
  );
  assert.throws(
    () =>
      parseConversationLivePoll(
        reply("e", {
          activity: {
            stream_id: "peer-worker",
            revision: 2,
            channels: [],
            body: "private",
          },
        }),
        target,
        "e",
      ),
    /activity_invalid/u,
  );
  assert.throws(
    () => parseConversationLivePoll(reply("old"), target, "new"),
    /invalid/u,
  );
  assert.throws(
    () =>
      parseConversationLivePoll(
        reply("e", { caller_account_id: "wrong" }),
        target,
        "e",
      ),
    /principal/u,
  );
  let received = 0;
  const clock = new Clock();
  const stop = subscribeConversationLive(
    target,
    "owner",
    () => {
      received += 1;
    },
    () => undefined,
    {
      ...clock,
      epoch: () => "view-epoch",
      listen: async () => () => undefined,
      ready: async () => {
        throw new Error("native not used");
      },
    },
  );
  stop();
  pending.resolve(reply(requestedEpoch));
  await flush();
  assert.equal(received, 0);
  assert.equal(clock.tasks.size, 0);
});

test("Personal live payload binds exact host, thread and epoch without private or extra fields", () => {
  const event = body({ channel: "personal_framework", conversation_id: "public-thread" });
  const parse = (value: unknown) => parsePersonalConversationLivePoll(value, "personal", "public-thread", "view");
  assert.deepEqual(parse({ epoch: "view", event }), { epoch: "view", event });
  assert.deepEqual(parse({ epoch: "view", event: null }), { epoch: "view", event: null });
  for (const value of [
    { epoch: "old", event },
    { epoch: "view", event, history: [] },
    { epoch: "view", event: { ...event, reasoning: "private" } },
    { epoch: "view", event: { ...event, channel: "server_framework" } },
    { epoch: "view", event: { ...event, workspace_id: "other-host" } },
    { epoch: "view", event: { ...event, conversation_id: "private-thread" } },
    { epoch: "view" },
  ]) assert.throws(() => parse(value), /conversation\.live_poll_/u);
});

test("Personal live keeps one request in flight, deduplicates, and drops the closed view reply", async () => {
  const clock = new Clock();
  const pending: ReturnType<typeof deferred<ConversationLivePollResult>>[] = [];
  const requests: string[][] = [];
  let nativeCalls = 0;
  let resets = 0;
  let received = 0;
  const runtime = {
    livePoll: (workspaceId: string, conversationId: string, epoch: string) => {
      requests.push([workspaceId, conversationId, epoch]);
      const request = deferred<ConversationLivePollResult>();
      pending.push(request);
      return request.promise;
    },
  } as PersonalConversationRuntimePort;
  const stop = subscribeConversationLive({
    kind: "personal-thread", workspaceId: "personal", conversationId: "public-thread", runtime,
  }, "owner", () => { received += 1; }, () => { resets += 1; }, {
    ...clock,
    epoch: () => "view",
    listen: async () => { nativeCalls += 1; return () => undefined; },
    ready: async () => { nativeCalls += 1; throw new Error("native not used"); },
  });
  assert.equal(requests.length, 1);
  clock.advance(60_000);
  assert.equal(requests.length, 1, "no timer starts a second pending poll");
  const event = body({ channel: "personal_framework", conversation_id: "public-thread" });
  pending[0]!.resolve({ epoch: "view", event });
  await flush();
  assert.equal(received, 1);
  assert.equal(clock.tasks.size, 1);
  clock.advance(0);
  pending[1]!.resolve({ epoch: "view", event });
  await flush();
  assert.equal(received, 1, "same committed message does not repeat");
  clock.advance(0);
  stop();
  pending[2]!.resolve({ epoch: "view", event: { ...event, message_id: "late" } });
  await flush();
  clock.advance(60_000);
  assert.equal(received, 1);
  assert.equal(clock.tasks.size, 0);
  assert.equal(nativeCalls, 0);
  assert.equal(resets, 2, "start and stop only");
  assert.deepEqual(requests, Array.from({ length: 3 }, () => ["personal", "public-thread", "view"]));
});

test("unsupported Personal live stops without polling history, native readiness or hidden retries", async () => {
  const clock = new Clock();
  let calls = 0;
  let resets = 0;
  const stop = subscribeConversationLive({
    kind: "personal-thread", workspaceId: "personal", conversationId: "public-thread",
    runtime: { livePoll: async () => { calls += 1; throw new Error("unsupported"); } } as unknown as PersonalConversationRuntimePort,
  }, "owner", () => assert.fail("unsupported endpoint cannot deliver"), () => { resets += 1; }, {
    ...clock,
    epoch: () => "view",
    listen: async () => { assert.fail("no native fallback"); },
    ready: async () => { assert.fail("no native fallback"); },
  });
  await flush();
  clock.advance(60_000);
  assert.equal(calls, 1);
  assert.equal(clock.tasks.size, 0);
  assert.equal(resets, 2);
  stop();
});

test("explicit authenticated reconnect coalesces Personal live recovery behind the old flight", async () => {
  const clock = new Clock();
  const connectionState = new RemoteWorkspaceConnectionState();
  const pending: ReturnType<typeof deferred<ConversationLivePollResult>>[] = [];
  const epochs: string[] = [];
  let viewEpoch = 0;
  let received = 0;
  const runtime = {
    connectionState,
    livePoll: (_workspace: string, _conversation: string, epoch: string) => {
      epochs.push(epoch);
      const request = deferred<ConversationLivePollResult>();
      pending.push(request);
      return request.promise;
    },
  } as PersonalConversationRuntimePort;
  const stop = subscribeConversationLive({
    kind: "personal-thread", workspaceId: "personal", conversationId: "public-thread", runtime,
  }, "owner", () => { received += 1; }, () => undefined, {
    ...clock,
    epoch: () => `view-${++viewEpoch}`,
    listen: async () => { assert.fail("no native fallback"); },
    ready: async () => { assert.fail("no native fallback"); },
  });
  assert.equal(pending.length, 1);
  await connectionState.connect("other-host", async () => undefined);
  assert.equal(pending.length, 1, "another workspace cannot resume this view");
  await connectionState.connect("personal", async () => undefined);
  await connectionState.connect("personal", async () => undefined);
  assert.equal(pending.length, 1, "reconnect notifications cannot overlap the old poll");
  const event = body({ channel: "personal_framework", conversation_id: "public-thread" });
  pending[0]!.resolve({ epoch: epochs[0]!, event });
  await flush();
  assert.equal(received, 0, "the pre-reconnect event is retired");
  assert.equal(pending.length, 2, "two notifications coalesce into one current poll");
  assert.notEqual(epochs[0], epochs[1]);
  assert.equal(clock.tasks.size, 0);
  pending[1]!.resolve({ epoch: epochs[1]!, event: { ...event, message_id: "new" } });
  await flush();
  assert.equal(received, 1);
  stop();
  await connectionState.connect("personal", async () => undefined);
  clock.advance(60_000);
  assert.equal(pending.length, 2);
  assert.equal(clock.tasks.size, 0);
});

test("activity subscribers share one read and live events defeat delayed snapshot results", async () => {
  const pending = deferred<BeichenActivitySnapshot | null>();
  const clock = new Clock();
  let reads = 0;
  let emit!: (value: BeichenActivitySnapshot) => void;
  const store = new BeichenActivityStore("owner", "personal", {
    ...clock,
    read: () => {
      reads += 1;
      return pending.promise;
    },
    listen: async (listener) => {
      emit = listener;
      return () => undefined;
    },
  });
  const one = store.subscribe(() => undefined);
  const two = store.subscribe(() => undefined);
  emit(snapshot(2, [{ channel: "qq", phase: "thinking" }]));
  pending.resolve(snapshot());
  await flush();
  assert.equal(reads, 1);
  assert.equal(store.snapshot()?.revision, 2);
  assert.equal(coarseBeichenActivity(store.snapshot())?.text, "正在聊 QQ");
  emit(snapshot(1));
  assert.equal(store.snapshot()?.revision, 2);
  emit({ ...snapshot(3), owner_id: "other" });
  assert.equal(store.snapshot()?.revision, 2);
  one();
  two();
  assert.equal(clock.tasks.size, 0);
});

test("activity idle sampling grows every three quiet reads and resets after an event", async () => {
  const clock = new Clock();
  let emit!: (value: BeichenActivitySnapshot) => void;
  let revision = 0;
  const store = new BeichenActivityStore("owner", "personal", {
    ...clock,
    read: async () => snapshot(++revision),
    listen: async (listener) => {
      emit = listener;
      return () => undefined;
    },
  });
  const stop = store.subscribe(() => undefined);
  await flush();
  assert.equal(clock.delay(), 60_000);
  for (let count = 2; count <= 9; count += 1) {
    clock.advance(clock.delay());
    await flush();
  }
  assert.equal(clock.delay(), 300_000);
  emit(snapshot(++revision, [{ channel: "native", phase: "tool" }]));
  assert.equal(clock.delay(), 60_000);
  stop();
});

test("room fallback sampling and source-scoped remote activity never request a model", async () => {
  const clock = new Clock();
  const room = new WorldRoomSession({
    clock,
    activityReader: async () => ({
      updatedAtUnixMs: 1,
      user: null,
      beichen: { state: "idle", statusText: null },
    }),
  });
  const stop = room.startActivityPolling(() => undefined);
  await flush();
  clock.advance(60_000);
  await flush();
  clock.advance(60_000);
  await flush();
  assert.equal(clock.delay(), 120_000);
  room.wakeActivityPolling();
  assert.equal(clock.delay(), 60_000);
  assert.equal(room.snapshot().modelRequests, 0);
  stop();
  room.dispose();
  const remote = new RemoteBeichenActivityStore("host-owner", "peer-workspace");
  remote.receive({
    stream_id: "host",
    revision: 1,
    channels: [{ channel: "qq", phase: "thinking" }],
  });
  assert.equal(remote.snapshot()?.workspace_id, "peer-workspace");
  assert.equal(remote.snapshot()?.owner_id, "host-owner");
  assert.equal(
    validActivitySnapshot({
      ...snapshot(),
      channels: [{ channel: "qq", phase: "tool" }],
    }),
    false,
  );
  assert.equal(
    validActivitySnapshot({
      ...snapshot(),
      secret: "text",
    } as BeichenActivitySnapshot),
    false,
  );
  assert.equal(
    validConversationLiveBody({ ...body(), reasoning: "hidden" }),
    false,
  );
});
