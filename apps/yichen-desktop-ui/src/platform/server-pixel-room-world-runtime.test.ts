import assert from "node:assert/strict";
import test from "node:test";
import {
  createDefaultWorld,
  type World,
} from "../modules/pixel-room/world-model.js";
import { CONVERSATION_THREADS_LIST_ACTION } from "./server-conversation-runtime.js";
import type { ServerPixelRoomRuntimePorts } from "./server-pixel-room-ports.js";
import {
  createServerWorldRuntime,
  PIXEL_ROOM_WORLD_PRESENCE_LIST_ACTION,
  PIXEL_ROOM_WORLD_PRESENCE_UPDATE_ACTION,
  PIXEL_ROOM_WORLD_READ_ACTION,
  ServerWorldRuntimeError,
  splitWorldBytes,
} from "./server-pixel-room-world-runtime.js";

type Request = Parameters<
  ServerPixelRoomRuntimePorts["capability"]["invoke"]
>[0];
const workspaceId = "a".repeat(32);
const memberId = "b".repeat(32);
const ownerPersonId = "c".repeat(64);
const publishedSource = {
  owner_person_id: ownerPersonId,
  personal_workspace_id: "d".repeat(32),
  owner_member_id: "e".repeat(32),
  framework_actor_id: "f".repeat(32),
};
const initialWorld = (): World => createDefaultWorld(ownerPersonId);
const seatClaim = {
  actorKind: "member" as const,
  mapId: "home",
  position: { column: 10, row: 11 },
  pose: "sitting" as const,
  statusText: "Using chair",
  furnitureInstanceId: "chair",
  usePointId: "seat",
};
function deferred<T>() {
  let resolve: (value: T) => void = () => {
    throw new Error("deferred test fixture was not initialized");
  };
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}
function harness(
  invoke: (request: Request) => Promise<Record<string, unknown>>,
) {
  const calls: Request[] = [];
  const ports: ServerPixelRoomRuntimePorts = {
    runtimeKey: "world-test",
    capability: {
      invoke: async (request) => {
        calls.push(request);
        return {
          content_id: request.content_id,
          action: request.action,
          data: await invoke(request),
        };
      },
    },
    resource: {
      invoke: async () => {
        throw new Error("unexpected resource request");
      },
    },
  };
  return { runtime: createServerWorldRuntime(workspaceId, ports), calls };
}
function readRange(
  world: World,
  request: Request,
  source = publishedSource,
): Record<string, unknown> {
  const bytes = new TextEncoder().encode(JSON.stringify(world));
  const offset = request.arguments.byte_offset as number;
  let end = Math.min(
    offset + (request.arguments.max_bytes as number),
    bytes.length,
  );
  while (end < bytes.length && (bytes[end]! & 0xc0) === 0x80) end -= 1;
  return {
    range: {
      revision: world.revision,
      source_revision: world.revision,
      source_channel: "published",
      fragment: new TextDecoder().decode(bytes.subarray(offset, end)),
      next_byte_offset: end < bytes.length ? end : null,
      total_byte_length: bytes.length,
      current_member_id: memberId,
      current_member_display_name: "Member",
      role_kind: "member",
      published_source: source,
    },
  };
}

test("UTF8 fragmentation preserves Chinese and astral characters within byte limits", () => {
  const input = "像素房间🙂".repeat(10_000);
  const fragments = splitWorldBytes(new TextEncoder().encode(input));
  assert.equal(fragments.join(""), input);
  assert.ok(
    fragments.every(
      (fragment) => new TextEncoder().encode(fragment).byteLength <= 32 * 1024,
    ),
  );
});

test("maximum escaped document fragments fit the existing 64 KiB read envelope", () => {
  const bytes = new TextEncoder().encode('"\\'.repeat(1024 * 1024));
  const fragments = splitWorldBytes(bytes);
  assert.ok(fragments.length <= 128);
  assert.ok(
    fragments.every(
      (fragment, index) =>
        new TextEncoder().encode(
          JSON.stringify({
            revision: 0,
            source_revision: 0,
            source_channel: "published",
            published_source: publishedSource,
            current_member_id: memberId,
            next_byte_offset:
              index + 1 < fragments.length ? (index + 1) * 24 * 1024 : null,
            total_byte_length: bytes.length,
            fragment,
          }),
        ).byteLength <=
        64 * 1024,
    ),
  );
});

test("snapshot bootstrap is reused once and unchanged refresh transfers one byte only", async () => {
  const world = initialWorld();
  const { runtime, calls } = harness(async (request) =>
    readRange(world, request),
  );
  const snapshot = await runtime.loadSnapshot(new AbortController().signal);
  const readCount = calls.length;
  assert.ok(readCount > 1);
  assert.equal(snapshot.member.memberId, memberId);
  assert.equal(snapshot.world.ownerId, ownerPersonId);
  assert.equal(
    snapshot.source.personalWorkspaceId,
    publishedSource.personal_workspace_id,
  );
  assert.equal(
    await runtime.persistence.load(new AbortController().signal),
    snapshot.world,
  );
  assert.equal(calls.length, readCount);
  assert.equal(
    await runtime.refreshWorld(snapshot.world, new AbortController().signal),
    snapshot.world,
  );
  assert.equal(calls.length, readCount + 1);
  assert.equal(calls.at(-1)!.arguments.max_bytes, 1);
  runtime.dispose();
});

test("server projection is published-only and cannot save worlds, drafts or local assets", async () => {
  const { runtime, calls } = harness(async () => {
    throw new Error("unexpected transport");
  });
  assert.equal(runtime.persistence.loadDraft, undefined);
  assert.equal(runtime.persistence.publish, undefined);
  assert.equal(runtime.persistence.saveShared, undefined);
  await assert.rejects(
    runtime.persistence.save(initialWorld(), 0, new AbortController().signal),
    (error: unknown) =>
      error instanceof ServerWorldRuntimeError &&
      error.code === "pixel_room.published_projection_read_only",
  );
  await assert.rejects(
    runtime.assetBackend.save(
      {
        bytes: new Uint8Array([1]),
        displayName: "private",
        mimeType: "image/png",
      },
      new AbortController().signal,
    ),
    (error: unknown) =>
      error instanceof ServerWorldRuntimeError &&
      error.code === "pixel_room.published_projection_read_only",
  );
  assert.equal(calls.length, 0);
  runtime.dispose();
});

test("mixed-revision reads fail instead of joining fragments from different worlds", async () => {
  let count = 0;
  const { runtime } = harness(async (request) =>
    readRange({ ...initialWorld(), revision: count++ === 0 ? 1 : 2 }, request),
  );
  await assert.rejects(
    runtime.loadSnapshot(new AbortController().signal),
    (error: unknown) =>
      error instanceof ServerWorldRuntimeError &&
      error.code === "pixel_room.revision_conflict",
  );
  runtime.dispose();
});

test("owner overlay identity probe transfers one byte without loading or rewriting the native world", async () => {
  const { runtime, calls } = harness(async (request) =>
    readRange(initialWorld(), request),
  );
  const identity = await runtime.loadPublishedSource(
    new AbortController().signal,
  );
  assert.equal(calls.length, 1);
  assert.equal(calls[0]!.arguments.max_bytes, 1);
  assert.equal(identity.source.ownerPersonId, ownerPersonId);
  assert.equal(identity.source.ownerMemberId, publishedSource.owner_member_id);
  assert.equal(runtime.ownerId, ownerPersonId);
  assert.notEqual(runtime.ownerId, memberId);
  assert.notEqual(identity.source.personalWorkspaceId, workspaceId);
  runtime.dispose();
});

test("same-revision source substitution and mixed source fragments fail closed", async () => {
  for (const duringFragments of [false, true]) {
    let swapped = false;
    const { runtime } = harness(async (request) => {
      const source = swapped
        ? { ...publishedSource, personal_workspace_id: "1".repeat(32) }
        : publishedSource;
      swapped = true;
      return readRange(initialWorld(), request, source);
    });
    if (duringFragments)
      await assert.rejects(
        runtime.loadSnapshot(new AbortController().signal),
        (error: unknown) =>
          error instanceof ServerWorldRuntimeError &&
          error.code === "pixel_room.revision_conflict",
      );
    else {
      await runtime.loadPublishedSource(new AbortController().signal);
      await assert.rejects(
        runtime.refreshWorld(initialWorld(), new AbortController().signal),
        (error: unknown) =>
          error instanceof ServerWorldRuntimeError &&
          error.code === "pixel_room.source_conflict",
      );
    }
    runtime.dispose();
  }
});

test("legacy neutral worlds and malformed owner source metadata are rejected instead of local fallback", async () => {
  for (const source of [
    null,
    { ...publishedSource, owner_person_id: workspaceId },
  ]) {
    const { runtime } = harness(async (request) => ({
      range: {
        ...(readRange(initialWorld(), request).range as Record<
          string,
          unknown
        >),
        published_source: source,
      },
    }));
    await assert.rejects(
      runtime.loadSnapshot(new AbortController().signal),
      (error: unknown) =>
        error instanceof ServerWorldRuntimeError &&
        error.code === "pixel_room.invalid_payload",
    );
    runtime.dispose();
  }
  const { runtime } = harness(async (request) =>
    readRange(createDefaultWorld(`server:${workspaceId}`), request),
  );
  await assert.rejects(
    runtime.loadSnapshot(new AbortController().signal),
    (error: unknown) =>
      error instanceof ServerWorldRuntimeError &&
      error.code === "pixel_room.invalid_payload",
  );
  runtime.dispose();
});

test("presence preserves the original host Beichen entity and carries no private speech", async () => {
  const { runtime, calls } = harness(async (request) => {
    if (request.action === PIXEL_ROOM_WORLD_READ_ACTION)
      return readRange(initialWorld(), request);
    if (request.action === PIXEL_ROOM_WORLD_PRESENCE_LIST_ACTION)
      return {
        snapshot: {
          actors: [
            {
              actor_id: "beichen",
              member_id: null,
              display_name: "Beichen server",
              owner_label: "Server",
              map_id: "home",
              position: { column: 10, row: 11 },
              pose: "standing",
              direction: "left",
              action: "work-seated",
              status_text: "Thinking",
              furniture_instance_id: null,
              use_point_id: null,
              updated_at_unix_ms: 10,
              expires_at_unix_ms: null,
            },
          ],
          current_member_id: memberId,
          world_revision: 0,
          server_beichen_activity: "status",
          server_beichen_status_text: "Thinking",
          server_beichen_updated_at_unix_ms: 10,
        },
      };
    return { result: { accepted: true } };
  });
  await runtime.loadSnapshot(new AbortController().signal);
  const snapshot = await runtime.readPresence(new AbortController().signal);
  assert.equal(snapshot.actors[0]!.id, "beichen");
  assert.equal(snapshot.actors[0]!.direction, "left");
  assert.equal(snapshot.actors[0]!.action, "work-seated");
  assert.equal(snapshot.activity!.beichen!.statusText, "Thinking");
  await runtime.updatePresence(
    {
      actorKind: "beichen",
      mapId: "home",
      position: { column: 10, row: 11 },
      pose: "standing",
      direction: "right",
      action: "walk",
      statusText: "Reading",
      furnitureInstanceId: null,
      usePointId: null,
    },
    new AbortController().signal,
  );
  const update = calls.find(
    (request) => request.action === PIXEL_ROOM_WORLD_PRESENCE_UPDATE_ACTION,
  )!;
  assert.equal(update.arguments.actor_kind, "beichen");
  assert.equal(
    (update.arguments.presence as Record<string, unknown>).ttl_ms,
    600_000,
  );
  assert.equal(
    (update.arguments.presence as Record<string, unknown>).direction,
    "right",
  );
  assert.equal(
    (update.arguments.presence as Record<string, unknown>).action,
    "walk",
  );
  assert.ok(!JSON.stringify(update.arguments).includes("speech"));
  runtime.dispose();
});

test("presence accepts legacy omissions but rejects unrecognized directional or action state", async () => {
  const actor = {
    actor_id: `member:${memberId}`,
    member_id: memberId,
    display_name: "Member",
    owner_label: "Member",
    map_id: "home",
    position: { column: 2, row: 2 },
    pose: "standing",
    status_text: "",
    furniture_instance_id: null,
    use_point_id: null,
    updated_at_unix_ms: 10,
    expires_at_unix_ms: 1000,
  };
  for (const extra of [
    {},
    { direction: "diagonal" },
    { action: "execute-tool" },
  ]) {
    const { runtime } = harness(async (request) =>
      request.action === PIXEL_ROOM_WORLD_READ_ACTION
        ? readRange(initialWorld(), request)
        : {
            snapshot: {
              actors: [{ ...actor, ...extra }],
              current_member_id: memberId,
              world_revision: 0,
              server_beichen_activity: null,
              server_beichen_status_text: null,
              server_beichen_updated_at_unix_ms: null,
            },
          },
    );
    await runtime.loadPublishedSource(new AbortController().signal);
    if (Object.keys(extra).length === 0)
      assert.equal(
        (await runtime.readPresence(new AbortController().signal)).actors[0]!
          .direction,
        undefined,
      );
    else
      await assert.rejects(
        runtime.readPresence(new AbortController().signal),
        (error: unknown) =>
          error instanceof ServerWorldRuntimeError &&
          error.code === "pixel_room.invalid_payload",
      );
    runtime.dispose();
  }
});

test("presence samples carry the executing server clock and offset without an extra request", async () => {
  const now = 1_796_000_000_000;
  for (const extra of [
    {},
    { server_now_unix_ms: now, server_utc_offset_minutes: -300 },
    { server_now_unix_ms: 0 },
    { server_now_unix_ms: "local" },
    { server_utc_offset_minutes: 841 },
  ]) {
    const { runtime, calls } = harness(async (request) => {
      if (request.action === PIXEL_ROOM_WORLD_READ_ACTION)
        return readRange(initialWorld(), request);
      if (request.action === CONVERSATION_THREADS_LIST_ACTION)
        return {
          thread_page: {
            threads: [],
            snapshot_workspace_event_sequence: 0,
            next_before_workspace_event_sequence: null,
            next_before_thread_id: null,
          },
        };
      assert.equal(request.action, PIXEL_ROOM_WORLD_PRESENCE_LIST_ACTION);
      return {
        snapshot: {
          actors: [],
          current_member_id: memberId,
          world_revision: 0,
          server_beichen_activity: null,
          server_beichen_status_text: null,
          server_beichen_updated_at_unix_ms: null,
          ...extra,
        },
      };
    });
    const signal = new AbortController().signal;
    await runtime.loadPublishedSource(signal);
    const expectedActions = [
      PIXEL_ROOM_WORLD_READ_ACTION,
      PIXEL_ROOM_WORLD_PRESENCE_LIST_ACTION,
    ];
    const legacy = Object.keys(extra).length === 0;
    if (legacy || extra.server_now_unix_ms === now) {
      const snapshot = await runtime.readPresence(signal);
      assert.equal(snapshot.serverNowUnixMs, legacy ? undefined : now);
      assert.equal(snapshot.serverUtcOffsetMinutes, legacy ? undefined : -300);
      // The one-time public conversation directory lookup is not a clock read.
      expectedActions.push(CONVERSATION_THREADS_LIST_ACTION);
      await runtime.readPresence(signal);
      expectedActions.push(PIXEL_ROOM_WORLD_PRESENCE_LIST_ACTION);
    } else {
      await assert.rejects(
        runtime.readPresence(signal),
        (error: unknown) =>
          error instanceof ServerWorldRuntimeError &&
          error.code === "pixel_room.invalid_payload",
      );
    }
    assert.deepEqual(calls.map((request) => request.action), expectedActions);
    runtime.dispose();
  }
});

test("close starts both actor lease releases before disposal without waiting on network", async () => {
  const { runtime, calls } = harness(async (request) =>
    request.arguments.presence === null
      ? new Promise(() => {})
      : { result: { accepted: true } },
  );
  const input = {
    mapId: "home",
    position: { column: 10, row: 11 },
    pose: "standing" as const,
    statusText: "",
    furnitureInstanceId: null,
    usePointId: null,
  };
  await runtime.updatePresence(
    { ...input, actorKind: "member" },
    new AbortController().signal,
  );
  await runtime.updatePresence(
    { ...input, actorKind: "beichen" },
    new AbortController().signal,
  );
  const controller = new AbortController();
  const close = runtime.closePresence(controller.signal);
  assert.equal(
    calls.filter((request) => request.arguments.presence === null).length,
    2,
  );
  runtime.dispose();
  controller.abort();
  await close;
});

test("close compensates the first in-flight claim after abort or disposal even when native commit arrives late", async () => {
  for (const abort of [true, false]) {
    let commitClaim: (() => void) | undefined;
    let reserved = false;
    const { runtime, calls } = harness(async (request) => {
      assert.equal(request.action, PIXEL_ROOM_WORLD_PRESENCE_UPDATE_ACTION);
      if (request.arguments.presence === null) {
        reserved = false;
        return { result: { accepted: true } };
      }
      return new Promise((resolve) => {
        commitClaim = () => {
          reserved = true;
          resolve({ result: { accepted: true } });
        };
      });
    });
    const controller = new AbortController();
    const claim = runtime.updatePresence(
      {
        actorKind: "member",
        mapId: "home",
        position: { column: 10, row: 11 },
        pose: "sitting",
        statusText: "Using chair",
        furnitureInstanceId: "chair",
        usePointId: "seat",
      },
      controller.signal,
    );
    const rejected = assert.rejects(
      claim,
      (error: unknown) =>
        error instanceof ServerWorldRuntimeError &&
        error.code === (abort ? "pixel_room.aborted" : "pixel_room.disposed"),
    );
    if (abort) controller.abort();
    const close = runtime.closePresence(new AbortController().signal);
    assert.equal(
      calls.filter((request) => request.arguments.presence === null).length,
      1,
    );
    runtime.dispose();
    assert.ok(commitClaim);
    commitClaim();
    await Promise.all([rejected, close]);
    assert.equal(reserved, false);
    const releases = calls.filter(
      (request) => request.arguments.presence === null,
    );
    assert.equal(releases.length, 2);
    assert.ok(
      releases.every(
        (request) =>
          request.workspace_id === workspaceId &&
          request.arguments.actor_kind === "member" &&
          request.arguments.view_id === calls[0]?.arguments.view_id,
      ),
    );
    assert.notEqual(releases[0]?.idempotency_key, releases[1]?.idempotency_key);
  }
});

test("late-claim compensation does not wait for the first release acknowledgement", async () => {
  let commitClaim: (() => void) | undefined;
  let confirmCompensation: (() => void) | undefined;
  const compensated = new Promise<void>((resolve) => {
    confirmCompensation = resolve;
  });
  let releaseCount = 0;
  const { runtime } = harness(async (request) => {
    if (request.arguments.presence !== null)
      return new Promise((resolve) => {
        commitClaim = () => resolve({ result: { accepted: true } });
      });
    releaseCount += 1;
    if (releaseCount === 1) return new Promise(() => {});
    confirmCompensation?.();
    return { result: { accepted: true } };
  });
  const claim = runtime.updatePresence(
    {
      actorKind: "member",
      mapId: "home",
      position: { column: 10, row: 11 },
      pose: "sitting",
      statusText: "Using chair",
      furnitureInstanceId: "chair",
      usePointId: "seat",
    },
    new AbortController().signal,
  );
  const rejected = assert.rejects(
    claim,
    (error: unknown) =>
      error instanceof ServerWorldRuntimeError &&
      error.code === "pixel_room.disposed",
  );
  const controller = new AbortController();
  const close = runtime.closePresence(controller.signal);
  runtime.dispose();
  assert.ok(commitClaim);
  commitClaim();
  await compensated;
  controller.abort();
  await Promise.all([rejected, close]);
  assert.equal(releaseCount, 2);
});

test("hidden Abort releases a late accepted claim without permanently closing the view", async () => {
  const native = deferred<Record<string, unknown>>();
  const released = deferred<void>();
  let reserved = false;
  let first = true;
  const { runtime, calls } = harness(async (request) => {
    if (request.arguments.presence === null) {
      reserved = false;
      released.resolve();
      return { result: { accepted: true } };
    }
    if (first) {
      first = false;
      return native.promise;
    }
    return { result: { accepted: true } };
  });
  const controller = new AbortController();
  const claim = runtime.updatePresence(seatClaim, controller.signal);
  const rejected = assert.rejects(
    claim,
    (error: unknown) =>
      error instanceof ServerWorldRuntimeError &&
      error.code === "pixel_room.aborted",
  );
  controller.abort();
  reserved = true;
  native.resolve({ result: { accepted: true } });
  await Promise.all([rejected, released.promise]);
  assert.equal(reserved, false);
  await runtime.updatePresence(
    {
      ...seatClaim,
      furnitureInstanceId: null,
      usePointId: null,
      pose: "standing",
    },
    new AbortController().signal,
  );
  const releases = calls.filter(
    (request) => request.arguments.presence === null,
  );
  assert.equal(releases.length, 1);
  assert.equal(releases[0]?.arguments.view_id, calls[0]?.arguments.view_id);
  assert.equal(releases[0]?.arguments.actor_kind, "member");
  runtime.dispose();
});

test("hidden Abort from an older claim does not release a newer valid actor intent", async () => {
  const native = deferred<Record<string, unknown>>();
  let first = true;
  let reserved = "seat";
  const { runtime, calls } = harness(async (request) => {
    if (request.arguments.presence === null) {
      reserved = "";
      return { result: { accepted: true } };
    }
    if (first) {
      first = false;
      return native.promise;
    }
    reserved = "new-seat";
    return { result: { accepted: true } };
  });
  const controller = new AbortController();
  const rejected = assert.rejects(
    runtime.updatePresence(seatClaim, controller.signal),
  );
  controller.abort();
  await runtime.updatePresence(
    { ...seatClaim, usePointId: "new-seat" },
    new AbortController().signal,
  );
  native.resolve({ result: { accepted: true } });
  await rejected;
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.equal(reserved, "new-seat");
  assert.equal(
    calls.filter((request) => request.arguments.presence === null).length,
    0,
  );
  runtime.dispose();
});

test("resuming presence waits for hidden-claim compensation before publishing its new intent", async () => {
  const native = deferred<Record<string, unknown>>();
  const release = deferred<Record<string, unknown>>();
  const releaseStarted = deferred<void>();
  let reserved = "seat";
  let first = true;
  const { runtime, calls } = harness(async (request) => {
    if (request.arguments.presence === null) {
      releaseStarted.resolve();
      const result = await release.promise;
      reserved = "";
      return result;
    }
    if (first) {
      first = false;
      return native.promise;
    }
    reserved = "new-seat";
    return { result: { accepted: true } };
  });
  const controller = new AbortController();
  const rejected = assert.rejects(
    runtime.updatePresence(seatClaim, controller.signal),
  );
  controller.abort();
  native.resolve({ result: { accepted: true } });
  await releaseStarted.promise;
  const resumed = runtime.updatePresence(
    { ...seatClaim, usePointId: "new-seat" },
    new AbortController().signal,
  );
  assert.equal(
    calls.filter((request) => request.arguments.presence !== null).length,
    1,
  );
  release.resolve({ result: { accepted: true } });
  await Promise.all([rejected, resumed]);
  assert.equal(reserved, "new-seat");
  assert.equal(
    calls.filter((request) => request.arguments.presence === null).length,
    1,
  );
  assert.equal(
    calls.filter((request) => request.arguments.presence !== null).length,
    2,
  );
  runtime.dispose();
});

test("hidden Abort compensation ignores non-claims and rejected reservations", async () => {
  for (const [claiming, accepted] of [
    [false, true],
    [true, false],
  ] as const) {
    const native = deferred<Record<string, unknown>>();
    const { runtime, calls } = harness(async () => native.promise);
    const controller = new AbortController();
    const rejected = assert.rejects(
      runtime.updatePresence(
        {
          ...seatClaim,
          usePointId: claiming ? seatClaim.usePointId : null,
          furnitureInstanceId: claiming ? seatClaim.furnitureInstanceId : null,
        },
        controller.signal,
      ),
    );
    controller.abort();
    native.resolve({ result: { accepted } });
    await rejected;
    await new Promise<void>((resolve) => setImmediate(resolve));
    assert.equal(
      calls.filter((request) => request.arguments.presence === null).length,
      0,
    );
    runtime.dispose();
  }
});
