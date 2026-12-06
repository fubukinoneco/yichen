import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { webcrypto } from "node:crypto";
import { fileURLToPath } from "node:url";
import test from "node:test";
import { build } from "esbuild";

globalThis.crypto ??= webcrypto;
const read = (path) => readFile(new URL(path, import.meta.url), "utf8");

test("member authentication requests only the existing remote projection capabilities", async () => {
  const source = await read("../src-tauri/src/authentication.rs");
  const hello = source.match(/let hello = member_hello\([^]*?unix_time_ms\(\)\?\)\?;/u)?.[0];
  assert.ok(hello);
  assert.deepEqual([...hello.matchAll(/"([a-z_.]+)"\.into\(\)/gu)].map((match) => match[1]), [
    "conversation.read", "conversation.write", "forum.read", "forum.write",
    "pixel_room.presence", "pixel_room.read", "workspace.read",
  ]);
  assert.match(hello, /LOCAL_FILES_METADATA_CAPABILITY\.into\(\)/u);
  assert.doesNotMatch(hello, /beichen|relay|hosting/iu);
});

test("the remote scene suppresses local Beichen without removing server actors", async () => {
  const source = await read("../frontend/src/pixel-room-view.tsx");
  assert.match(source, /mode: "server"/u);
  assert.match(source, /beichenProjectionSuppressed: true/u);
  assert.match(source, /actorPresences: actors/u);
  assert.doesNotMatch(source, /ownBeichenActorId:|commandBeichen:|commandManagedBeichen:/u);
  const request = await read("../src-tauri/src/pixel_room/request.rs");
  assert.match(request, /actor_kind: ServerPixelRoomWorldActorKind::Member/u);
  assert.match(request, /beichen_placement_intent: None/u);
});

test("the native shell does not start a local host or Beichen runtime", async () => {
  const manifest = await read("../src-tauri/Cargo.toml");
  assert.doesNotMatch(manifest, /^\s*(?:yichen-desktop|beichen[^ =]*)\s*=/mu);
  const source = await read("../src-tauri/src/shell/mod.rs");
  assert.match(source, /RemoteClient::open/u);
  assert.doesNotMatch(source, /Beichen|beichen|framework_respond|Command::new/u);
});

test("the actual pixel bridge refuses local AI actor and placement before native dispatch", async () => {
  const built = await build({
    entryPoints: [fileURLToPath(new URL("../frontend/src/pixel-room-port.ts", import.meta.url))],
    bundle: true, write: false, format: "esm", platform: "node", target: "es2022",
  });
  const { createPixelRoomRuntime } = await import(`data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`);
  let calls = 0;
  const runtime = createPixelRoomRuntime({ scope_epoch: "test", workspace_id: "a".repeat(32), source_revision: "b".repeat(32) }, {
    async pixelRoomRead() { calls += 1; assert.fail("unexpected read"); },
    async pixelRoomMutate() { calls += 1; assert.fail("local AI must not reach native dispatch"); },
  });
  const input = { mapId: "test-room", position: { column: 0, row: 0 }, pose: "standing",
    statusText: "", furnitureInstanceId: null, usePointId: null };
  try {
    for (const actor of [{ actorKind: "beichen" }, { actorKind: "member", beichenPlacementIntent: "command" }]) {
      await assert.rejects(runtime.updatePresence({ ...input, ...actor }, new AbortController().signal),
        (error) => String(error).includes("remote.capability_forbidden"));
    }
    assert.equal(calls, 0);
  } finally { runtime.dispose(); }
});
