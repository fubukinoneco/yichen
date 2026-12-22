import assert from "node:assert/strict";
import test from "node:test";
import { build } from "esbuild";
import { fileURLToPath } from "node:url";

const platform = fileURLToPath(new URL("../../yichen-desktop-ui/src/platform/", import.meta.url));
const built = await build({
  stdin: { contents: 'export * from "./server-pixel-room-core.ts"; export * from "../modules/pixel-room/world-model.ts";', resolveDir: platform, loader: "ts" },
  bundle: true, write: false, format: "esm", platform: "browser", target: "es2022", metafile: true,
});
const { ServerWorldRuntimeCore, createDefaultWorld } = await import(`data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`);

test("injected pixel core has no default Desktop IPC, picker, credential or media composition", () => {
  const inputs = Object.keys(built.metafile.inputs).join("\n");
  for (const excluded of ["server-pixel-room-world-runtime.ts", "server-pixel-room-ports.ts", "server-pixel-room-assets.ts", "server-pixel-ai-appearance.ts", "ipc-client.ts", "system-file-picker", "remote-capability-runtime.ts", "workspace-resource-runtime.ts"])
    assert.equal(inputs.includes(excluded), false, excluded);
  for (const command of ["workspace_remote_capability_invoke", "framework_respond", "identity_login", "standard.file_picker"])
    assert.equal(built.outputFiles[0].text.includes(command), false, command);
});

test("core binds member map scope to its selected published workspace and refuses unavailable media without a raw fallback", async () => {
  const workspace = "a".repeat(32), member = "b".repeat(32), owner = "c".repeat(64);
  const world = createDefaultWorld(owner);
  let resourceCalls = 0, imageCalls = 0;
  const unavailable = () => Promise.reject("pixel_room.canonical_media_unavailable");
  const runtime = new ServerWorldRuntimeCore(workspace, {
    runtimeKey: "synthetic-presenting-port",
    capability: { async invoke(request) {
      assert.equal(request.action, "pixel_room.world_read");
      const bytes = new TextEncoder().encode(JSON.stringify(world)), offset = request.arguments.byte_offset;
      let end = Math.min(offset + request.arguments.max_bytes, bytes.length);
      while (end < bytes.length && (bytes[end] & 0xc0) === 0x80) end -= 1;
      return { content_id: request.content_id, action: request.action, data: { range: {
        revision: world.revision, source_revision: world.revision, source_channel: "published",
        fragment: new TextDecoder().decode(bytes.subarray(offset, end)), next_byte_offset: end < bytes.length ? end : null,
        total_byte_length: bytes.length, current_member_id: member, current_member_display_name: "Synthetic member",
        role_kind: "core_administrator", published_source: { owner_person_id: owner, personal_workspace_id: "d".repeat(32), owner_member_id: "e".repeat(32), framework_actor_id: null },
      } } };
    } },
    resource: { async invoke() { resourceCalls += 1; throw "unexpected resource request"; } },
  }, () => ({
    appearances: { hasAsset: () => false, assetIds: () => [], clear() {}, retain() {}, character: unavailable, open: unavailable },
    openImage: () => { imageCalls += 1; return unavailable(); },
  }));
  const snapshot = await runtime.loadSnapshot(new AbortController().signal);
  assert.deepEqual(snapshot.member.roomScope, { publishedWorkspaceId: workspace, memberId: member });
  assert.equal(snapshot.member.nativeCore, undefined);
  assert.equal(snapshot.world.ownerId, owner);
  await assert.rejects(runtime.assetBackend.load("f".repeat(32), new AbortController().signal), (error) => error === "pixel_room.canonical_media_unavailable");
  assert.equal(imageCalls, 1); assert.equal(resourceCalls, 0);
  runtime.dispose();
});

test("display suspension releases old media and a late presence or image cannot populate the resumed factory", async () => {
  const workspace = "a".repeat(32), member = "b".repeat(32), owner = "c".repeat(64);
  const displays = [], effects = [], reads = [];
  let finishPresence, finishImage, holdPresence = true;
  const presence = { actors: [], world_revision: 0, current_member_id: member,
    server_beichen_activity: null, server_beichen_status_text: null, server_beichen_updated_at_unix_ms: null };
  const runtime = new ServerWorldRuntimeCore(workspace, {
    runtimeKey: "synthetic-display-generation",
    capability: { async invoke(request) {
      if (request.effect !== "read_only") effects.push(request);
      else reads.push(request.action);
      const data = request.action === "pixel_room.world_read" ? { range: {
        revision: 0, source_revision: 0, source_channel: "published", fragment: "x", next_byte_offset: null,
        total_byte_length: 1, current_member_id: member, current_member_display_name: "Synthetic member", role_kind: "member",
        published_source: { owner_person_id: owner, personal_workspace_id: "d".repeat(32), owner_member_id: "e".repeat(32), framework_actor_id: null },
      } } : { snapshot: holdPresence ? await new Promise((resolve) => { finishPresence = resolve; }) : presence };
      return { content_id: request.content_id, action: request.action, data };
    } },
    resource: { async invoke(request) { effects.push(request); throw "unexpected resource request"; } },
  }, () => {
    const display = { cleared: 0, retained: 0, opened: 0 };
    displays.push(display);
    return {
      appearances: { hasAsset: () => true, assetIds: () => [], clear() { display.cleared += 1; },
        retain() { display.retained += 1; }, character: async () => { throw "unused"; },
        open: async () => { display.opened += 1; return new Promise((resolve) => { finishImage = resolve; }); } },
      openImage: async () => { throw "unexpected raw image"; },
    };
  });
  const signal = new AbortController().signal;
  await runtime.loadPublishedSource(signal);
  const pendingPresence = assert.rejects(runtime.readPresence(signal), /pixel_room.stale_response/);
  const pendingImage = assert.rejects(runtime.assetBackend.load("old-asset", signal), /pixel_room.stale_response/);
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(displays[0].opened, 1);
  runtime.suspendDisplayMedia(); runtime.suspendDisplayMedia();
  assert.equal(displays[0].cleared, 1);
  await runtime.resumePresence(signal);
  assert.equal(displays.length, 2, "resume recreates only the original media factory");
  let released = 0;
  finishPresence(presence); finishImage({ release() { released += 1; } });
  await Promise.all([pendingPresence, pendingImage]);
  assert.equal(released, 1, "late image lease is released, not adopted by the new display");
  assert.equal(displays[1].retained, 0); assert.equal(displays[1].opened, 0);
  holdPresence = false;
  await runtime.readPresence(signal);
  assert.equal(displays[1].retained, 1);
  assert.deepEqual(reads, ["pixel_room.world_read", "pixel_room.world_presence_list", "pixel_room.world_presence_list"]);
  assert.deepEqual(runtime.publicConversationIds(), [], "no public thread can appear without an injected directory reader");
  assert.deepEqual(effects, [], "display lifecycle must not replay map, presence or resource effects");
  runtime.dispose();
});
