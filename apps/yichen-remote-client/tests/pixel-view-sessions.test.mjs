import assert from "node:assert/strict";
import test from "node:test";
import { build } from "esbuild";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../frontend/src/", import.meta.url));
const built = await build({ stdin: { contents: 'export * from "./pixel-view-sessions.ts"; export * from "../../../yichen-desktop-ui/src/modules/pixel-room/world-model.ts";',
  resolveDir: root, loader: "ts" }, bundle: true, write: false, format: "esm", platform: "node", target: "es2022" });
const { SessionPixelRoomViews, createDefaultWorld } = await import(`data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`);
const A = { scope_epoch: "owned-epoch", workspace_id: "a".repeat(32), source_revision: "b".repeat(32) };
const B = { ...A, workspace_id: "7".repeat(32), source_revision: "8".repeat(32) };
const signal = () => new AbortController().signal;

function fixture() {
  const worlds = new Map(), calls = [], receipts = new Map(), parts = new Map();
  let loseReply = false, hold = null;
  const member = "c".repeat(32), person = "d".repeat(64);
  const world = (selection) => {
    if (!worlds.has(selection.workspace_id)) {
      const room = structuredClone(createDefaultWorld(person));
      room.maps[0].ownership = { kind: "personal", ownerId: `member:${selection.workspace_id}:${member}` };
      worlds.set(selection.workspace_id, room);
    }
    return worlds.get(selection.workspace_id);
  };
  const broker = {
    async pixelRoomRead(selection, read) {
      calls.push({ selection: { ...selection }, read: { ...read } });
      if (read.kind === "presences") throw "pixel_room.presences_unavailable";
      const room = world(selection), bytes = new TextEncoder().encode(JSON.stringify(room));
      let end = Math.min(read.byte_offset + Math.min(read.max_bytes, 24 * 1024), bytes.length);
      while (end < bytes.length && (bytes[end] & 0xc0) === 0x80) end -= 1;
      return { content_id: "server.pixel_room", action: "pixel_room.world_read", data: { range: { revision: room.revision,
        source_revision: room.revision, source_channel: "published", fragment: new TextDecoder().decode(bytes.subarray(read.byte_offset, end)),
        next_byte_offset: end < bytes.length ? end : null, total_byte_length: bytes.length, current_member_id: member,
        current_member_display_name: "Synthetic member", role_kind: "member", published_source: { owner_person_id: person,
          personal_workspace_id: "e".repeat(32), owner_member_id: "f".repeat(32), framework_actor_id: null } } } };
    },
    async pixelRoomMutate(selection, mutation) {
      calls.push({ selection: { ...selection }, mutation: structuredClone(mutation) });
      assert.equal(mutation.kind, "map_part");
      const part = mutation.part;
      let progress = receipts.get(part.mutation_id);
      if (!progress) {
        const fragments = parts.get(part.upload_id) ?? [];
        assert.equal(part.part_index, fragments.length);
        fragments.push(part.fragment); parts.set(part.upload_id, fragments);
        const committed = fragments.length === part.part_count;
        const room = world(selection);
        if (committed) {
          const patch = JSON.parse(fragments.join(""));
          room.maps = room.maps.map((map) => map.id === patch.map.id ? patch.map : map);
          room.revision += 1;
        }
        progress = { upload_id: part.upload_id, received_parts: fragments.length, committed, changed: committed, revision: room.revision };
        receipts.set(part.mutation_id, progress);
      }
      if (hold) await hold;
      if (loseReply) { loseReply = false; throw "client.offline"; }
      return { content_id: "server.pixel_room", action: "pixel_room.map_write_part", data: { progress } };
    },
  };
  return { broker, calls, world, loseNextReply: () => { loseReply = true; }, hold: (pending) => { hold = pending; } };
}

test("closed pixel view retains the exact unknown save, authenticates its member again, and retries only original parts", async () => {
  const source = fixture(), owner = new SessionPixelRoomViews(source.broker); owner.select([A]);
  const first = await owner.open(A, "primary", signal());
  const state = first.composition.viewState.restore(), draft = structuredClone(state.world);
  draft.maps[0].name = "Retained original draft";
  source.loseNextReply();
  await assert.rejects(first.persistence.save(draft, 0, signal()), /待确认/);
  assert.equal(first.snapshot().status, "unknown");
  const request = source.calls.find((call) => call.mutation).mutation;
  const changed = structuredClone(draft); changed.maps[0].name = "Must not replace an unknown intent";
  await assert.rejects(first.persistence.save(changed, 0, signal()), /待确认/);
  assert.equal(source.calls.filter((call) => call.mutation).length, 1);
  first.detach();
  assert.equal(first.assets.snapshot().disposed, true, "an unknown map intent cannot retain display resources");
  const reopened = await owner.open(A, "primary", signal());
  assert.notEqual(reopened.assets, first.assets, "resumed display uses the original factory with a fresh view asset port");
  assert.equal(first.composition.createAssets(), first.assets, "a stale attachment cannot borrow the resumed asset port");
  assert.equal(reopened.assets.snapshot().disposed, false);
  assert.equal(source.calls.filter((call) => call.mutation).length, 1, "resume must not replay the accepted map intent");
  assert.equal(reopened.composition.viewState.restore().world.maps[0].name, draft.maps[0].name);
  assert.equal(source.calls.filter((call) => call.read).at(-1).read.max_bytes, 1, "member/source recheck precedes exposing a retained draft");
  await reopened.retryOriginal(signal());
  const mutations = source.calls.filter((call) => call.mutation).map((call) => call.mutation);
  assert.equal(mutations.length, 1 + request.part.part_count);
  assert.deepEqual(mutations[1], request);
  assert.deepEqual(mutations.slice(2).map((item) => item.part.part_index),
    Array.from({ length: request.part.part_count - 1 }, (_, index) => index + 1));
  assert.equal(reopened.snapshot().status, "ready");
  const restored = reopened.composition.viewState.restore();
  assert.equal(restored.dirty, false); assert.equal(restored.committedWorld.revision, 1);
  assert.equal(source.world(A).revision, 1);
  reopened.detach(); owner.dispose();
});

test("pixel drafts are isolated per view and a retired source cannot publish a late save or retry into another source", async () => {
  const source = fixture(), owner = new SessionPixelRoomViews(source.broker); owner.select([A, B]);
  const first = await owner.open(A, "one", signal()), second = await owner.open(A, "two", signal());
  const state = first.composition.viewState.restore(), draft = structuredClone(state.world);
  draft.maps[0].name = "View one only";
  first.composition.viewState.store({ ...state, world: draft, dirty: true, editing: true });
  assert.notEqual(second.composition.viewState.restore().world.maps[0].name, draft.maps[0].name);
  let release; source.hold(new Promise((resolve) => { release = resolve; }));
  const pending = first.persistence.save(draft, 0, signal());
  for (let turn = 0; turn < 16 && !source.calls.some((call) => call.mutation); turn += 1) {
    await new Promise((resolve) => setImmediate(resolve));
  }
  assert.ok(source.calls.some((call) => call.mutation), "the original save reached the bounded broker fixture");
  owner.select([B]);
  assert.equal(first.snapshot(), null); assert.equal(second.snapshot(), null);
  release(); await assert.rejects(pending);
  const next = await owner.open(B, "one", signal());
  assert.notEqual(next.composition.viewState.restore().world.maps[0].name, draft.maps[0].name);
  const count = source.calls.filter((call) => call.mutation).length;
  await assert.rejects(first.retryOriginal(signal()), (error) => error === "remote.request_context_changed");
  assert.equal(source.calls.filter((call) => call.mutation).length, count);
  next.detach(); owner.dispose();
});

test("parent detach admits only the same turn's child draft capture, never a later view or retired source", async () => {
  const source = fixture(), owner = new SessionPixelRoomViews(source.broker); owner.select([A]);
  const first = await owner.open(A, "cleanup", signal());
  const state = first.composition.viewState.restore(), draft = structuredClone(state.world);
  draft.maps[0].name = "Last edit before close";
  first.detach();
  assert.equal(first.snapshot(), null);
  assert.equal(first.assets.snapshot().disposed, true);
  first.composition.viewState.store({ ...state, world: draft, dirty: true, editing: true });
  await Promise.resolve();
  const reopened = await owner.open(A, "cleanup", signal());
  assert.equal(reopened.composition.viewState.restore().world.maps[0].name, draft.maps[0].name);
  first.composition.viewState.store(state);
  assert.equal(reopened.composition.viewState.restore().dirty, true, "old cleanup cannot replace the new attachment");
  reopened.detach(); owner.select([B]);
  reopened.composition.viewState.store({ ...state, world: draft, dirty: true });
  owner.select([A]);
  const fresh = await owner.open(A, "cleanup", signal());
  assert.equal(fresh.composition.viewState.restore().dirty, false);
  assert.equal(source.calls.filter((call) => call.mutation).length, 0);
  fresh.detach(); owner.dispose();
});

test("inspect cannot publish through the lease or the independent runtime broker", async () => {
  const source = fixture(), owner = new SessionPixelRoomViews(source.broker); owner.select([A]);
  const inspect = await owner.open(A, "current-room", signal(), "inspect");
  const draft = structuredClone(inspect.composition.viewState.restore().world);
  draft.maps[0].name = "never publish";
  assert.equal(inspect.persistence.saveShared, undefined);
  assert.equal(inspect.runtime.persistence.saveShared, undefined);
  await assert.rejects(inspect.persistence.save(draft, 0, signal()), (error) => error === "pixel_room.published_projection_read_only");
  await assert.rejects(inspect.runtime.persistence.save(draft, 0, signal()), (error) => error.code === "pixel_room.published_projection_read_only");
  assert.equal(source.calls.filter((call) => call.mutation).length, 0);
  inspect.detach(); owner.dispose();
});

test("conflict recovery revalidates the independent client's active source and never replays a rejected map", async () => {
  const source = fixture();
  let current = A, online = true;
  const snapshot = async () => ({ scope_epoch: current.scope_epoch, identity: { person_id: "d".repeat(64) },
    sources: [{ ...current, status: online ? "connected" : "offline", pixel_room_available: online }] });
  const owner = new SessionPixelRoomViews(source.broker, snapshot); owner.select([A]);
  const edit = await owner.open(A, "primary", signal(), "edit");
  const state = edit.composition.viewState.restore(), draft = structuredClone(state.world);
  const staleEditor = edit.persistence;
  draft.maps[0].name = "Preserve on refusal";
  const mutate = source.broker.pixelRoomMutate;
  source.broker.pixelRoomMutate = async (selection, mutation) => {
    source.calls.push({ selection, mutation });
    throw "pixel_room.revision_conflict";
  };
  await assert.rejects(edit.persistence.save(draft, 0, signal()), /房间已有变更/);
  source.broker.pixelRoomMutate = mutate;
  assert.equal(edit.snapshot().status, "conflict");
  source.world(A).revision += 1;
  source.world(A).maps[0].name = "Current remote room";
  for (const [selection, connected] of [[B, true], [{ ...A, scope_epoch: "new" }, true],
    [{ ...A, source_revision: "0".repeat(32) }, true], [A, false]]) {
    current = selection; online = connected;
    await assert.rejects(edit.discardConflict(signal()));
    assert.equal(edit.snapshot().status, "conflict");
    assert.equal(edit.composition.viewState.restore().world.maps[0].name, "Preserve on refusal");
  }
  current = A; online = true;
  await edit.discardConflict(signal());
  assert.equal(edit.snapshot().status, "ready");
  assert.equal(edit.snapshot().editorGeneration, 1);
  const fresh = edit.composition.viewState.restore();
  assert.equal(fresh.world.maps[0].name, "Current remote room");
  await assert.rejects(staleEditor.save(draft, 0, signal()), (error) => error === "remote.request_context_changed");
  assert.equal(source.calls.filter((call) => call.mutation).length, 1);
  const next = structuredClone(fresh.world);
  next.maps[0].name = "New intent";
  await edit.persistence.save(next, fresh.committedWorld.revision, signal());
  assert.equal(source.world(A).maps[0].name, "New intent");
  edit.detach(); owner.dispose();
});

test("retained pixel views have a finite internal budget and clean views release it without deleting pending drafts", async () => {
  const source = fixture(), owner = new SessionPixelRoomViews(source.broker); owner.select([A]);
  for (let index = 0; index < 8; index += 1) {
    const view = await owner.open(A, `draft-${index}`, signal());
    const state = view.composition.viewState.restore();
    view.composition.viewState.store({ ...state, dirty: true, editing: true }); view.detach();
  }
  const reads = source.calls.length;
  await assert.rejects(owner.open(A, "overflow", signal()), (error) => error === "client.pixel_room_pending_limit");
  assert.equal(source.calls.length, reads);
  const retained = await owner.open(A, "draft-0", signal());
  const state = retained.composition.viewState.restore();
  assert.equal(state.dirty, true);
  retained.composition.viewState.store({ ...state, dirty: false }); retained.detach();
  await Promise.resolve();
  const fresh = await owner.open(A, "fresh", signal()); fresh.detach(); await Promise.resolve();
  const another = await owner.open(A, "another", signal()); another.detach(); owner.dispose();
});
