import assert from "node:assert/strict";
import test from "node:test";
import { build } from "esbuild";
import { fileURLToPath } from "node:url";
import { createHash, webcrypto } from "node:crypto";

globalThis.crypto ??= webcrypto;

const root = fileURLToPath(new URL("../frontend/src/", import.meta.url));
const built = await build({ stdin: { contents: 'export * from "./pixel-room-port.ts"; export * from "../../../yichen-desktop-ui/src/modules/pixel-room/world-model.ts";', resolveDir: root, loader: "ts" },
  bundle: true, write: false, format: "esm", platform: "node", target: "es2022" });
const { createPixelRoomRuntime, createDefaultWorld } = await import(`data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`);

test("the original TS reader preserves the full world across bounded native 24KiB pages", async () => {
  const selection = { scope_epoch: "synthetic-paged-epoch", workspace_id: "a".repeat(32), source_revision: "b".repeat(32) };
  const owner = "d".repeat(64), member = "c".repeat(32);
  const world = structuredClone(createDefaultWorld(owner));
  world.maps[0].name = "\u8de8\u9875\u623f\u95f4";
  const bytes = new TextEncoder().encode(JSON.stringify(world));
  assert.ok(bytes.length > 32 * 1024);
  const calls = [];
  const runtime = createPixelRoomRuntime(selection, {
    async pixelRoomRead(selected, read) {
      assert.deepEqual(selected, selection);
      assert.equal(read.kind, "world");
      assert.equal(read.max_bytes, 32 * 1024, "the original core's request is unchanged");
      assert.equal(read.byte_offset, calls.at(-1)?.end ?? 0);
      assert.equal(read.expected_revision, calls.length === 0 ? null : world.revision);
      assert.equal(read.expected_source_revision, read.expected_revision);
      const wireLimit = Math.min(read.max_bytes, 24 * 1024);
      let end = Math.min(read.byte_offset + wireLimit, bytes.length);
      while (end < bytes.length && (bytes[end] & 0xc0) === 0x80) end -= 1;
      const fragment = new TextDecoder("utf-8", { fatal: true }).decode(bytes.subarray(read.byte_offset, end));
      assert.ok(end > read.byte_offset);
      assert.ok(new TextEncoder().encode(fragment).length <= wireLimit);
      calls.push({ end, fragment });
      return { content_id: "server.pixel_room", action: "pixel_room.world_read", data: { range: {
        revision: world.revision, source_revision: world.revision, source_channel: "published", fragment,
        next_byte_offset: end < bytes.length ? end : null, total_byte_length: bytes.length, current_member_id: member,
        current_member_display_name: "Synthetic", role_kind: "member", published_source: {
          owner_person_id: owner, personal_workspace_id: "e".repeat(32), owner_member_id: "f".repeat(32), framework_actor_id: null,
        },
      } } };
    },
    async pixelRoomMutate() { assert.fail("a paged world read never submits a mutation"); },
  });
  try {
    const snapshot = await runtime.loadSnapshot(new AbortController().signal);
    assert.ok(calls.length > 1);
    assert.deepEqual(snapshot.world, world);
    assert.deepEqual(new TextEncoder().encode(calls.map((call) => call.fragment).join("")), bytes);
  } finally { runtime.dispose(); }
});

test("the injected pixel presenting port uses fixed native commands and preserves its source selection", async () => {
  const A = { scope_epoch: "synthetic-epoch", workspace_id: "a".repeat(32), source_revision: "b".repeat(32) };
  const selected = { ...A }, member = "c".repeat(32), owner = "d".repeat(64);
  let world = structuredClone(createDefaultWorld(owner));
  world.maps[0].ownership = { kind: "personal", ownerId: `member:${A.workspace_id}:${member}` };
  const calls = [], fragments = [];
  const runtime = createPixelRoomRuntime(selected, {
    async pixelRoomRead(selection, read) {
      assert.deepEqual(selection, A); calls.push({ kind: "read", read });
      assert.equal(read.kind, "world");
      const bytes = new TextEncoder().encode(JSON.stringify(world));
      let end = Math.min(read.byte_offset + Math.min(read.max_bytes, 24 * 1024), bytes.length);
      while (end < bytes.length && (bytes[end] & 0xc0) === 0x80) end -= 1;
      return { content_id:"server.pixel_room",action:"pixel_room.world_read",data:{range:{revision:world.revision,
        source_revision:world.revision,source_channel:"published",fragment:new TextDecoder().decode(bytes.subarray(read.byte_offset,end)),
        next_byte_offset:end < bytes.length ? end : null,total_byte_length:bytes.length,current_member_id:member,
        current_member_display_name:"Synthetic",role_kind:"core_administrator",published_source:{owner_person_id:owner,
          personal_workspace_id:"e".repeat(32),owner_member_id:"f".repeat(32),framework_actor_id:null}}} };
    },
    async pixelRoomMutate(selection, mutation) {
      assert.deepEqual(selection, A); calls.push({ kind: "mutation", mutation: structuredClone(mutation) });
      assert.equal(mutation.kind, "map_part");
      fragments.push(mutation.part.fragment);
      const committed = fragments.length === mutation.part.part_count;
      if (committed) {
        const patch = JSON.parse(fragments.join(""));
        assert.equal(patch.map.id, world.maps[0].id);
        world = { ...world,revision:world.revision + 1,maps:world.maps.map((map) => map.id === patch.map.id ? patch.map : map) };
      }
      return { content_id:"server.pixel_room",action:"pixel_room.map_write_part",data:{progress:{upload_id:mutation.part.upload_id,
        received_parts:fragments.length,committed,changed:committed,revision:world.revision}} };
    },
  });
  selected.workspace_id = "9".repeat(32);
  const signal = new AbortController().signal;
  const snapshot = await runtime.loadSnapshot(signal);
  assert.equal(snapshot.member.nativeCore, undefined);
  const next = structuredClone(snapshot.world); next.maps[0].name = "Synthetic edited room";
  const saved = await runtime.persistence.save(next, snapshot.world.revision, signal);
  assert.equal(saved.maps[0].name, next.maps[0].name);
  assert.equal(saved.revision, 1);
  assert.equal(runtime.persistence.saveIsPublished, true);
  const before = calls.length;
  await assert.rejects(runtime.assetBackend.load("8".repeat(32), signal), /canonical_world_image_unavailable/u);
  assert.equal(calls.length, before);
  assert.ok(calls.filter((call) => call.kind === "mutation").every((call) => !Object.hasOwn(call.mutation.part, "member_id")));
  runtime.dispose();
  await assert.rejects(runtime.persistence.save(next, 1, signal), /disposed/);
  assert.equal(calls.length, before);
});

test("the official pixel runtime routes presence appearance and bytes through the separate finite native media port", async () => {
  const selection = { scope_epoch: "finite-media-epoch", workspace_id: "a".repeat(32), source_revision: "b".repeat(32) };
  const owner = "d".repeat(64), member = "c".repeat(32), target = "f".repeat(32);
  const version = "1".repeat(64), viewId = "2".repeat(32), leaseId = "3".repeat(32);
  const image = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAusB9Wl2nksAAAAASUVORK5CYII=", "base64");
  const digest = createHash("sha256").update(image).digest("hex"), assetId = digest.slice(0, 32);
  const frame = () => ({ kind: "asset", assetRef: assetId, width: 1, height: 1 });
  const character = { id: "published-beichen", ownerId: owner, name: "Native appearance", image: frame(),
    characterAnimations: Object.fromEntries(["idle", "walk", "sit", "lie", "work", "work-seated", "exercise"].map(action => [action, {
      frames: Array.from({ length: 10 }, frame), frameDurationMs: 1_000, loop: true,
      directions: Object.fromEntries(["down", "up", "left", "right"].map(direction => [direction, Array.from({ length: 10 }, frame)])),
    }])) };
  const manifest = Buffer.from(JSON.stringify({ character, assets: [{ asset_id: assetId, owner_member_id: target,
    purpose: "material", asset_kind: "image", mime_type: "image/png", state: "ready", sha256: digest,
    byte_length: image.length, display_name: "appearance.png", created_at_unix_ms: 1, updated_at_unix_ms: 1 }] }));
  const calls = [];
  const media = {
    async pixelAppearanceOpenView(selected) { assert.deepEqual(selected, selection); calls.push("view"); return { view_id: viewId }; },
    async pixelAppearanceDescribe(selected, view, memberId) {
      assert.deepEqual(selected, selection); assert.equal(view, viewId); assert.equal(memberId, target); calls.push("describe");
      return { member_id: target, person_id: owner, content_version: version, total_byte_length: manifest.length };
    },
    async pixelAppearanceManifestPart(selected, view, memberId, published, offset) {
      assert.deepEqual(selected, selection); assert.equal(view, viewId); assert.equal(memberId, target); assert.equal(published, version);
      let end = Math.min(offset + 16 * 1024, manifest.length);
      while (end < manifest.length && (manifest[end] & 0xc0) === 0x80) end--;
      return { member_id: target, person_id: owner, content_version: version, total_byte_length: manifest.length,
        byte_offset: offset, next_byte_offset: end, eof: end === manifest.length, cached: false,
        fragment: manifest.subarray(offset, end).toString("utf8") };
    },
    async pixelAppearanceOpen(selected, view, request) {
      assert.deepEqual(selected, selection); assert.equal(view, viewId);
      assert.deepEqual(request, { member_id: target, content_version: version, asset_id: assetId }); calls.push("open");
      return { view_id: viewId, lease_id: leaseId, member_id: target, content_version: version, asset_id: assetId,
        url: `http://yichen-media.localhost/pixel/${viewId}/${leaseId}`, mime_type: "image/png", size_bytes: image.length,
        sha256: digest, receive_resources_draining: null };
    },
    async pixelAppearanceRelease(selected, view, lease) {
      assert.deepEqual(selected, selection); assert.equal(view, viewId); assert.equal(lease, leaseId); calls.push("release");
    },
    async pixelAppearanceClose(selected, view) { assert.deepEqual(selected, selection); assert.equal(view, viewId); calls.push("close"); },
  };
  const world = createDefaultWorld(owner), bytes = Buffer.from(JSON.stringify(world));
  const runtime = createPixelRoomRuntime(selection, {
    async pixelRoomRead(selected, read) {
      assert.deepEqual(selected, selection);
      if (read.kind === "presences") return { content_id: "server.pixel_room", action: "pixel_room.world_presence_list", data: {
        snapshot: { current_member_id: member, world_revision: 0,
          server_beichen_activity: null, server_beichen_status_text: null, server_beichen_updated_at_unix_ms: null,
          actors: [{ actor_id: "beichen", member_id: null, display_name: "Beichen", owner_label: "Host",
            map_id: world.maps[0].id, position: { column: 0, row: 0 }, pose: "standing", status_text: "",
            furniture_instance_id: null, use_point_id: null, updated_at_unix_ms: 1, expires_at_unix_ms: null,
            appearance_version: version }] } } };
      const end = Math.min(read.byte_offset + read.max_bytes, bytes.length);
      return { content_id: "server.pixel_room", action: "pixel_room.world_read", data: { range: {
        revision: 0, source_revision: 0, source_channel: "published", fragment: bytes.subarray(read.byte_offset, end).toString("utf8"),
        next_byte_offset: end < bytes.length ? end : null, total_byte_length: bytes.length,
        current_member_id: member, current_member_display_name: "Member", role_kind: "member",
        published_source: { owner_person_id: owner, personal_workspace_id: "e".repeat(32), owner_member_id: target, framework_actor_id: null },
      } } };
    },
    async pixelRoomMutate() { assert.fail("appearance reads never use map/presence mutations"); },
  }, media);
  const originalFetch = globalThis.fetch;
  try {
    globalThis.fetch = async (url, options) => {
      assert.equal(url, `http://yichen-media.localhost/pixel/${viewId}/${leaseId}`);
      assert.equal(options.credentials, "omit"); calls.push("fetch");
      return new Response(image, { headers: { "Content-Type": "image/png", "Content-Length": String(image.length) } });
    };
    const signal = new AbortController().signal;
    await runtime.loadPublishedSource(signal);
    const presence = await runtime.readPresence(signal);
    assert.equal(presence.actors[0].characterDefinition?.ownerId, owner);
    const ref = presence.actors[0].characterDefinition?.image.assetRef;
    assert.ok(runtime.hasAppearanceAsset(ref));
    const lease = await runtime.assetBackend.load(ref, signal);
    assert.deepEqual(lease.asset.bytes, new Uint8Array(image));
    assert.deepEqual(calls, ["view", "describe", "open", "fetch"]);
    runtime.dispose();
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(calls.filter(call => call === "release").length, 1);
    assert.equal(calls.filter(call => call === "close").length, 1);
    assert.ok(lease.asset.bytes.every(byte => byte === 0));
  } finally { runtime.dispose(); globalThis.fetch = originalFetch; }
});
