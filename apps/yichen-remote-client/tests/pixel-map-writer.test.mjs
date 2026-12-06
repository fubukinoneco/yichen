import assert from "node:assert/strict";
import test from "node:test";
import { build } from "esbuild";
import { fileURLToPath } from "node:url";

const platform = fileURLToPath(new URL("../../yichen-desktop-ui/src/platform/", import.meta.url));
const built = await build({
  stdin: { contents: 'export * from "./server-pixel-room-map-writer.ts"; export * from "./server-pixel-room-core.ts"; export * from "../modules/pixel-room/world-model.ts"; export * from "../modules/pixel-room/save-room-world.ts";', resolveDir: platform, loader: "ts" },
  bundle: true, write: false, format: "esm", platform: "browser", target: "es2022",
});
const { ServerPixelRoomMapWriter, createDefaultWorld, splitWorldBytes, saveRoomWorld } = await import(`data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`);

const workspace = "a".repeat(32), memberId = "b".repeat(32), owner = "c".repeat(64);
const member = { memberId, role: "admin", roomScope: { publishedWorkspaceId: workspace, memberId } };
const signal = () => new AbortController().signal;
function initial() {
  const world = structuredClone(createDefaultWorld(owner));
  world.maps[0].ownership = { kind: "personal", ownerId: `member:${workspace}:${memberId}` };
  world.maps[1].ownership = { kind: "public" };
  return world;
}
function edit(world, indices = [0]) {
  const next = structuredClone(world);
  for (const index of indices) next.maps[index].name = `Synthetic edited ${index}`;
  return next;
}

// This port proves adapter intent/reply bookkeeping, not native authority or SQLite effects.
function fixture(options = {}) {
  let actual = initial(), readFailures = options.readFailures ?? 0, drop = options.dropReply ?? false;
  const calls = [], uploads = new Map(), receipts = new Map();
  const port = { async writePart(part) {
    calls.push(structuredClone(part));
    const old = receipts.get(part.mutation_id);
    if (old) { assert.deepEqual(old.part, part); return old.result; }
    const pieces = uploads.get(part.upload_id) ?? [];
    assert.equal(part.part_index, pieces.length);
    pieces.push(part.fragment); uploads.set(part.upload_id, pieces);
    const committed = pieces.length === part.part_count;
    if (committed) {
      const patch = JSON.parse(pieces.join(""));
      assert.equal(patch.map.id, part.map_id);
      assert.equal(part.expected_revision, actual.revision);
      actual = { ...actual, revision: actual.revision + 1,
        maps: actual.maps.map((map) => map.id === part.map_id ? patch.map : map),
        tileDefinitions: [...actual.tileDefinitions, ...patch.added_tile_definitions],
        furnitureDefinitions: [...actual.furnitureDefinitions, ...patch.added_furniture_definitions] };
      if (options.afterCommit) actual = options.afterCommit(actual, calls);
    }
    const result = { upload_id: part.upload_id, received_parts: pieces.length, committed, changed: committed,
      revision: committed ? part.expected_revision + 1 : part.expected_revision };
    receipts.set(part.mutation_id, { part: structuredClone(part), result });
    if (drop) { drop = false; throw new Error("remote.response_receive_failed"); }
    return result;
  } };
  const writer = new ServerPixelRoomMapWriter(port, async () => {
    if (readFailures > 0) { readFailures -= 1; throw new Error("remote.response_receive_failed"); }
    return structuredClone(actual);
  }, () => member, (value) => value.throwIfAborted(), splitWorldBytes);
  return { writer, calls, actual: () => structuredClone(actual) };
}

test("map save rejects root, foreign map and shared-definition edits before any request", async () => {
  for (const change of [
    (world) => { world.name = "forged root"; },
    (world) => { world.maps[2].name = "foreign room"; },
    (world) => { world.maps[0].ownership = { kind: "public" }; },
    (world) => { world.tileDefinitions[0].name = "tampered common palette"; },
  ]) {
    const state = fixture(), base = state.actual(), next = structuredClone(base); change(next);
    await assert.rejects(state.writer.save(next, base, base.revision, signal()));
    assert.equal(state.calls.length, 0);
  }
});

test("unknown part retries exact original request and changed draft cannot mint a new intent", async () => {
  const state = fixture({ dropReply: true }), base = state.actual(), next = edit(base);
  await assert.rejects(state.writer.save(next, base, 0, signal()), /mutation_outcome_unknown/);
  const first = structuredClone(state.calls[0]);
  const changed = edit(base); changed.maps[0].name += "!";
  await assert.rejects(state.writer.save(changed, base, 0, signal()), /original_save_pending/);
  assert.equal(state.calls.length, 1);
  const saved = await state.writer.save(next, base, 0, signal());
  assert.deepEqual(state.calls[1], first);
  assert.equal(saved.revision, 1);
  assert.equal(saved.maps[0].name, next.maps[0].name);
});

test("committed map with failed readback is read again without sending any acknowledged part", async () => {
  const state = fixture({ readFailures: 1 }), base = state.actual(), next = edit(base);
  await assert.rejects(state.writer.save(next, base, 0, signal()), /mutation_outcome_unknown/);
  const count = state.calls.length;
  assert.equal(state.actual().revision, 1);
  const saved = await state.writer.save(next, base, 0, signal());
  assert.equal(state.calls.length, count);
  assert.equal(saved.revision, 1);
});

test("later map conflict keeps actual saved map and the unsaved draft without whole-world rollback", async () => {
  const state = fixture({ afterCommit(world) {
    const next = structuredClone(world); next.maps[1].name = "Another member updated public room"; return next;
  } }), base = state.actual(), next = edit(base, [0, 1]), progress = [];
  await assert.rejects(state.writer.save(next, base, 0, signal(), (item) => progress.push(item)), /revision_conflict/);
  assert.equal(progress.length, 1);
  assert.deepEqual(progress[0].savedMapIds, [base.maps[0].id]);
  assert.equal(progress[0].committedWorld.maps[0].name, next.maps[0].name);
  assert.equal(progress[0].committedWorld.maps[1].name, "Another member updated public room");
  assert.equal(progress[0].pendingWorld.maps[1].name, next.maps[1].name);
  assert.ok(state.calls.every((part) => part.map_id === base.maps[0].id));
});

test("new definitions follow only current-map references and map saves advance the live persistence revision", async () => {
  const state = fixture(), base = state.actual(), next = edit(base);
  const tile = { ...next.tileDefinitions[0], id: "synthetic-new-tile", name: "Synthetic tile" };
  next.tileDefinitions.push(tile); next.maps[0].tiles[0].definitionId = tile.id;
  const progress = [];
  const persistence = { saveIsPublished: true,
    save: (world, revision, abort, onCommitted) => state.writer.save(world, base, revision, abort, onCommitted) };
  const result = await saveRoomWorld(persistence, next, { editing: true, publish: false, revision: 0, publishedRevision: 0 },
    signal(), () => {}, (item) => progress.push(item));
  assert.equal(result.publishedRevision, 1);
  assert.equal(progress.length, 1);
  const patch = JSON.parse(state.calls.map((part) => part.fragment).join(""));
  assert.deepEqual(Object.keys(patch).sort(), ["added_furniture_definitions", "added_tile_definitions", "map"]);
  assert.deepEqual(patch.added_tile_definitions.map((definition) => definition.id), [tile.id]);
  assert.equal(patch.map.id, base.maps[0].id);
  assert.equal(patch.world, undefined);
});
