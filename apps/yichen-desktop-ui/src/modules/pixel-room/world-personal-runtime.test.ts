import assert from "node:assert/strict";
import test from "node:test";
import type {
  WorkspaceRemoteCapabilityInvokeRequest,
  WorkspaceRemoteCapabilityInvokeResult,
} from "../../../../../.tmp/yichen-contracts/index.js";
import {
  createPersonalWorldRuntime,
  PERSONAL_IMAGE_PART_BYTES,
  type PersonalWorldRuntimeOptions,
} from "../../platform/personal-pixel-room-world-runtime.js";
import { splitWorldBytes } from "../../platform/server-pixel-room-world-runtime.js";
import { createDefaultWorld } from "./world-model.js";

const ownerA = "a".repeat(64);
const viewerB = "b".repeat(64);
const workspaceId = "c".repeat(32);
const signal = () => new AbortController().signal;

test("a trusted entry reads the native source owner, never the viewer identity", async () => {
  const requests: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const runtime = createPersonalWorldRuntime(workspaceId, {
    mode: "trusted_device",
    capability: fakeSource(requests),
  });
  const snapshot = await runtime.loadSnapshot(signal());
  assert.equal(snapshot.source.ownerId, ownerA);
  assert.deepEqual(snapshot.member, { memberId: ownerA, role: "owner" });
  assert.equal(snapshot.world.ownerId, ownerA);
  assert.doesNotMatch(JSON.stringify(requests), new RegExp(viewerB));
  assert.ok(
    requests.every(
      (request) =>
        request.workspace_id === workspaceId &&
        request.content_id === "system.pixel_room",
    ),
  );
  const reads = requests.length;
  assert.equal(await runtime.persistence.load(signal()), snapshot.world);
  assert.equal(requests.length, reads);
  runtime.dispose();
});

test("the local owner uses the dedicated native command and no remote transport", async () => {
  const commands: string[] = [];
  const runtime = createPersonalWorldRuntime(workspaceId, {
    mode: "personal",
    invokeCommand: async <TRequest, TResponse>(
      tauri: string,
      protocol: string,
      payload: TRequest,
    ): Promise<TResponse> => {
      commands.push(`${tauri}:${protocol}`);
      return (await fakeSource([]).invoke(
        payload as WorkspaceRemoteCapabilityInvokeRequest,
      )) as TResponse;
    },
  });
  await runtime.loadSnapshot(signal());
  assert.ok(commands.length > 1);
  assert.ok(
    commands.every(
      (command) =>
        command === "personal_pixel_room_invoke:personal.pixel_room.invoke",
    ),
  );
  runtime.dispose();
});

test("a missing trusted source cannot fall back to a local command or default world", async () => {
  let localCalls = 0;
  const runtime = createPersonalWorldRuntime(workspaceId, {
    mode: "trusted_device",
    invokeCommand: async () => {
      localCalls += 1;
      throw new Error("B local command must never run");
    },
  });
  await assert.rejects(runtime.loadSnapshot(signal()), /source_unavailable/);
  assert.equal(runtime.source, null);
  assert.equal(localCalls, 0);
  runtime.dispose();
});

test("source/workspace mismatch fails before a world or member is constructed", async () => {
  const options: PersonalWorldRuntimeOptions = {
    mode: "trusted_device",
    capability: {
      invoke: async (request) =>
        response(request, {
          source_owner_id: ownerA,
          workspace_id: "d".repeat(32),
        }),
    },
  };
  const runtime = createPersonalWorldRuntime(workspaceId, options);
  await assert.rejects(
    runtime.loadSnapshot(signal()),
    /invalid_source_payload/,
  );
  assert.equal(runtime.source, null);
  runtime.dispose();
});

test("late native source responses are ignored after the temporary view closes", async () => {
  let resolve!: (value: WorkspaceRemoteCapabilityInvokeResult) => void;
  let request!: WorkspaceRemoteCapabilityInvokeRequest;
  const runtime = createPersonalWorldRuntime(workspaceId, {
    mode: "trusted_device",
    capability: {
      invoke: (value) => {
        request = value;
        return new Promise((done) => {
          resolve = done;
        });
      },
    },
  });
  const loading = runtime.loadSource(signal());
  runtime.dispose();
  resolve(
    response(request, { source_owner_id: ownerA, workspace_id: workspaceId }),
  );
  await assert.rejects(loading, /disposed/);
  assert.equal(runtime.source, null);
});

test("aborting an unresponsive source immediately releases its own signal listener", async () => {
  const controller = new AbortController();
  const listeners = new Set<EventListenerOrEventListenerObject>();
  const add = controller.signal.addEventListener.bind(controller.signal);
  const remove = controller.signal.removeEventListener.bind(controller.signal);
  controller.signal.addEventListener = (
    type: string,
    listener: EventListenerOrEventListenerObject | null,
    options?: boolean | AddEventListenerOptions,
  ) => {
    if (type === "abort" && listener !== null) listeners.add(listener);
    if (listener !== null) add(type, listener, options);
  };
  controller.signal.removeEventListener = (
    type: string,
    listener: EventListenerOrEventListenerObject | null,
    options?: boolean | EventListenerOptions,
  ) => {
    if (type === "abort" && listener !== null) listeners.delete(listener);
    if (listener !== null) remove(type, listener, options);
  };
  const runtime = createPersonalWorldRuntime(workspaceId, {
    mode: "trusted_device",
    capability: { invoke: () => new Promise(() => undefined) },
  });
  const loading = runtime.loadSource(controller.signal);
  assert.equal(listeners.size, 1);
  controller.abort(new Error("view closed"));
  await assert.rejects(loading, /view closed/);
  assert.equal(listeners.size, 0);
  assert.equal(runtime.source, null);
  runtime.dispose();
});

test("an unchanged personal document does not generate a native mutation", async () => {
  const requests: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const runtime = createPersonalWorldRuntime(workspaceId, {
    mode: "trusted_device",
    capability: fakeSource(requests),
  });
  const snapshot = await runtime.loadSnapshot(signal());
  const saveShared = runtime.persistence.saveShared;
  assert.ok(saveShared);
  const saved = await saveShared(
    snapshot.world,
    snapshot.world.revision,
    signal(),
  );
  assert.equal(saved, snapshot.world);
  assert.ok(requests.every((request) => request.effect === "read_only"));
  runtime.dispose();
});

test("idle personal refresh asks for four bytes of revision metadata only", async () => {
  const requests: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const runtime = createPersonalWorldRuntime(workspaceId, {
    mode: "trusted_device",
    capability: fakeSource(requests),
  });
  const snapshot = await runtime.loadSnapshot(signal());
  const before = requests.length;
  const refresh = runtime.persistence.refresh;
  assert.ok(refresh);
  assert.equal(await refresh(snapshot.world, signal()), snapshot.world);
  assert.equal(requests.length, before + 1);
  assert.equal(requests.at(-1)?.arguments.max_bytes, 4);
  runtime.dispose();
});

test("a missing draft preserves the published source revision and exposes logical draft zero", async () => {
  const formal = { ...createDefaultWorld(ownerA), revision: 7 };
  const bytes = new TextEncoder().encode(JSON.stringify(formal));
  const fragments = splitWorldBytes(bytes);
  const offsets = fragments.map((_, index) =>
    fragments
      .slice(0, index)
      .reduce(
        (length, fragment) =>
          length + new TextEncoder().encode(fragment).byteLength,
        0,
      ),
  );
  const runtime = createPersonalWorldRuntime(workspaceId, {
    mode: "trusted_device",
    capability: {
      async invoke(request) {
        if (request.action === "pixel_room.source")
          return response(
            request,
            sourceData({ has_world: true }),
          );
        assert.equal(request.action, "pixel_room.world_read");
        assert.equal(request.arguments.channel, "draft");
        const index = offsets.indexOf(Number(request.arguments.byte_offset));
        const fragment = fragments[index];
        assert.ok(fragment);
        if (index > 0) {
          assert.equal(request.arguments.expected_revision, 0);
          assert.equal(request.arguments.expected_source_revision, 7);
        }
        return response(request, {
          range: {
            source_owner_id: ownerA,
            revision: 0,
            source_revision: 7,
            source_channel: "published",
            fragment,
            total_byte_length: bytes.byteLength,
            next_byte_offset:
              index + 1 === fragments.length ? null : offsets[index + 1],
          },
        });
      },
    },
  });
  const loadDraft = runtime.persistence.loadDraft;
  assert.ok(loadDraft);
  const draft = await loadDraft(signal());
  assert.equal(draft.revision, 0);
  assert.equal(draft.ownerId, ownerA);
  assert.equal(draft.name, formal.name);
  runtime.dispose();
});

test("personal world writes keep bounded UTF-8 parts and reuse a failed part key", async () => {
  const requests: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const source = fakeSource(requests);
  let failed = false;
  const runtime = createPersonalWorldRuntime(workspaceId, {
    mode: "trusted_device",
    capability: {
      async invoke(request) {
        if (
          request.action === "pixel_room.world_write_part" &&
          request.arguments.part_index === 1 &&
          !failed
        ) {
          failed = true;
          requests.push(request);
          throw new Error("temporary link failure");
        }
        return source.invoke(request);
      },
    },
  });
  const snapshot = await runtime.loadSnapshot(signal());
  const changed = { ...snapshot.world, name: "共享的小屋" };
  await assert.rejects(
    runtime.persistence.save(changed, 0, signal()),
    /temporary link failure/,
  );
  const saved = await runtime.persistence.save(changed, 0, signal());
  const writes = requests.filter(
    (request) => request.action === "pixel_room.world_write_part",
  );
  const retried = writes.filter(
    (request) => request.arguments.part_index === 1,
  );
  assert.equal(retried.length, 2);
  assert.equal(retried[0]?.idempotency_key, retried[1]?.idempotency_key);
  assert.ok(
    writes.every(
      (request) =>
        new TextEncoder().encode(String(request.arguments.fragment))
          .byteLength <= 32768,
    ),
  );
  assert.equal(saved.ownerId, ownerA);
  assert.equal(saved.revision, 1);
  runtime.dispose();
});

test("owner images use bounded capability chunks and release decoded bytes", async () => {
  const requests: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const input = new Uint8Array(PERSONAL_IMAGE_PART_BYTES * 2 + 19).fill(37);
  const source = fakeImageSource(requests, input);
  const runtime = createPersonalWorldRuntime(workspaceId, {
    mode: "trusted_device",
    capability: source,
  });
  const saved = await runtime.assetBackend.save(
    { bytes: input, displayName: "room.png", mimeType: "image/png" },
    signal(),
  );
  assert.equal(saved.asset.assetRef, "e".repeat(32));
  const writes = requests.filter(
    (request) => request.action === "pixel_room.image_upload_part",
  );
  assert.equal(writes.length, 3);
  assert.ok(
    writes.every(
      (request) =>
        Buffer.from(String(request.arguments.bytes_base64), "base64url")
          .byteLength <= PERSONAL_IMAGE_PART_BYTES,
    ),
  );
  assert.ok(
    requests.every(
      (request) => Buffer.byteLength(JSON.stringify(request)) < 65536,
    ),
  );
  const image = await runtime.assetBackend.load(saved.asset.assetRef, signal());
  assert.deepEqual(image?.asset.bytes, input);
  image?.release();
  assert.ok(image?.asset.bytes.every((byte) => byte === 0));
  assert.ok(input.every((byte) => byte === 37));
  assert.doesNotMatch(JSON.stringify(requests), new RegExp(viewerB));
  runtime.dispose();
});

test("only missing owner assets degrade to null, not connection faults", async () => {
  let code = "pixel_room.asset_not_found";
  const runtime = createPersonalWorldRuntime(workspaceId, {
    mode: "trusted_device",
    capability: {
      async invoke(request) {
        if (request.action === "pixel_room.source")
          return response(request, sourceData());
        throw Object.assign(new Error(code), { code });
      },
    },
  });
  assert.equal(await runtime.assetBackend.load("e".repeat(32), signal()), null);
  code = "remote.connection_lost";
  await assert.rejects(
    runtime.assetBackend.load("e".repeat(32), signal()),
    /connection_lost/,
  );
  runtime.dispose();
});

test("the source activity projection is read-only and exposes no prompt or output fields", async () => {
  const requests: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  const runtime = createPersonalWorldRuntime(workspaceId, {
    mode: "trusted_device",
    capability: {
      async invoke(request) {
        requests.push(request);
        if (request.action === "pixel_room.source")
          return response(request, sourceData());
        assert.equal(request.action, "pixel_room.activity");
        return response(request, {
          projection: {
            updatedAtUnixMs: 42,
            user: null,
            beichen: {
              state: "working",
              statusText: "正在处理事情",
              prompt: "not part of the projection",
            },
          },
        });
      },
    },
  });
  assert.deepEqual(await runtime.readActivity(signal()), {
    updatedAtUnixMs: 42,
    user: null,
    beichen: { state: "working", statusText: "正在处理事情" },
  });
  assert.ok(
    requests.every(
      (request) =>
        request.effect === "read_only" && request.idempotency_key === undefined,
    ),
  );
  runtime.dispose();
});

function fakeSource(requests: WorkspaceRemoteCapabilityInvokeRequest[]) {
  const world = createDefaultWorld(ownerA);
  const encoded = JSON.stringify(world);
  const fragments = splitWorldBytes(new TextEncoder().encode(encoded));
  const offsets = fragments.map((_, index) =>
    fragments
      .slice(0, index)
      .reduce(
        (length, fragment) =>
          length + new TextEncoder().encode(fragment).byteLength,
        0,
      ),
  );
  return {
    async invoke(
      request: WorkspaceRemoteCapabilityInvokeRequest,
    ): Promise<WorkspaceRemoteCapabilityInvokeResult> {
      requests.push(request);
      if (request.action === "pixel_room.source")
        return response(request, sourceData());
      if (request.action === "pixel_room.world_read") {
        const index = offsets.indexOf(Number(request.arguments.byte_offset));
        assert.notEqual(index, -1);
        const prefix = request.arguments.max_bytes === 4;
        const fragment = prefix ? encoded.slice(0, 4) : fragments[index];
        assert.ok(fragment);
        return response(request, {
          range: {
            source_owner_id: ownerA,
            revision: 0,
            source_revision: 0,
            source_channel: request.arguments.channel,
            fragment,
            total_byte_length: new TextEncoder().encode(encoded).byteLength,
            next_byte_offset: prefix
              ? 4
              : index + 1 === fragments.length
                ? null
                : offsets[index + 1],
          },
        });
      }
      assert.equal(request.action, "pixel_room.world_write_part");
      const committed =
        Number(request.arguments.part_index) + 1 ===
        Number(request.arguments.part_count);
      return response(request, {
        progress: {
          upload_id: request.arguments.upload_id,
          received_parts: Number(request.arguments.part_index) + 1,
          committed,
          changed: committed,
          revision: committed ? 1 : null,
        },
      });
    },
  };
}

function response(
  request: WorkspaceRemoteCapabilityInvokeRequest,
  data: Record<string, unknown>,
): WorkspaceRemoteCapabilityInvokeResult {
  return { content_id: request.content_id, action: request.action, data };
}

function sourceData(
  overrides: Record<string, unknown> = {},
): Record<string, unknown> {
  return {
    source_owner_id: ownerA,
    workspace_id: workspaceId,
    source_owner_display_name: "源设备主人",
    has_world: false,
    ...overrides,
  };
}

function fakeImageSource(
  requests: WorkspaceRemoteCapabilityInvokeRequest[],
  bytes: Uint8Array,
) {
  const asset = {
    assetRef: "e".repeat(32),
    kind: "image",
    mimeType: "image/png",
    displayName: "room.png",
    sizeBytes: bytes.byteLength,
    createdAtUnixMs: 1,
  };
  return {
    async invoke(
      request: WorkspaceRemoteCapabilityInvokeRequest,
    ): Promise<WorkspaceRemoteCapabilityInvokeResult> {
      requests.push(request);
      if (request.action === "pixel_room.source")
        return response(request, sourceData());
      if (request.action === "pixel_room.image_upload_begin")
        return response(request, {
          upload_id: "f".repeat(32),
          asset_id: asset.assetRef,
        });
      if (request.action === "pixel_room.image_upload_part")
        return response(request, {
          received_parts: Number(request.arguments.part_index) + 1,
        });
      if (request.action === "pixel_room.image_upload_finish")
        return response(request, { asset });
      assert.equal(request.action, "pixel_room.image_read");
      const offset = Number(request.arguments.byte_offset);
      const next = Math.min(
        offset + Number(request.arguments.max_bytes),
        bytes.byteLength,
      );
      return response(request, {
        asset,
        bytes_base64: Buffer.from(bytes.subarray(offset, next)).toString(
          "base64url",
        ),
        next_byte_offset: next === bytes.byteLength ? null : next,
      });
    },
  };
}
