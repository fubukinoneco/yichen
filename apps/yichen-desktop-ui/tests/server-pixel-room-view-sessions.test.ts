import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import type { WorkspacePixelRoomMapBinding } from "../../../.tmp/yichen-contracts/WorkspacePixelRoomMapBinding.js";
import type { WorkspacePixelRoomMapWriteRequest } from "../../../.tmp/yichen-contracts/WorkspacePixelRoomMapWriteRequest.js";
import type { WorkspaceRemoteCapabilityInvokeRequest } from "../../../.tmp/yichen-contracts/index.js";
import { createDefaultWorld, type World } from "../src/modules/pixel-room/world-model.js";
import { createAuthenticatedServerRuntimeBundle } from "../src/platform/authenticated-server-runtime-bundle.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { createServerPixelRoomBoundMapRuntime } from "../src/platform/server-pixel-room-bound-map-runtime.js";
import { ServerPixelRoomViews } from "../src/platform/server-pixel-room-view-sessions.js";

const workspace = "a".repeat(32), member = "b".repeat(32), person = "c".repeat(64);
const signal = () => new AbortController().signal;
type Call = Readonly<{ tauri: string; protocol: string; payload: unknown }>;
type Mutable<T> = { -readonly [Key in keyof T]: Mutable<T[Key]> };
type DraftWorld = Mutable<World>;
const draftWorld = (world: World) => structuredClone(world) as DraftWorld;

function fixture() {
  const world = draftWorld(createDefaultWorld(person));
  const home = world.maps[0]!;
  world.maps.push({ ...structuredClone(home), id: "member-room", ownership: { kind: "personal", ownerId: `member:${workspace}:${member}` } },
    { ...structuredClone(home), id: "foreign-room", ownership: { kind: "personal", ownerId: `member:${workspace}:${"9".repeat(32)}` } },
    { ...structuredClone(home), id: "public-map", ownership: { kind: "public" } });
  const binding: WorkspacePixelRoomMapBinding = { schema_version: 1, native_epoch: "native-epoch-1", owner_person_id: "d".repeat(64),
    personal_workspace_id: "e".repeat(32), device_id: "f".repeat(32), connection_sha256: "1".repeat(64),
    publication: { schema_version: 1, source_epoch: "source-epoch-1", published_workspace_id: workspace, member_id: member,
      published_source: { owner_person_id: person, personal_workspace_id: "2".repeat(32), owner_member_id: "3".repeat(32), framework_actor_id: null } } };
  const calls: Call[] = [], receipts = new Map<string, unknown>(), uploads = new Map<string, string[]>();
  let supported = true, loseReply = false, conflict = false, failRead = false, hold: Promise<void> | null = null;
  let nextRead: (() => Promise<void>) | null = null;
  const bundle = createAuthenticatedServerRuntimeBundle("synthetic-native-identity", async <TRequest, TResponse>(
    tauri: string, protocol: string, payload: TRequest): Promise<TResponse> => {
    calls.push({ tauri, protocol, payload: structuredClone(payload) });
    if (tauri === "workspace_pixel_room_map_binding_read") return (supported ? structuredClone(binding) : null) as TResponse;
    if (tauri === "workspace_interconnect_reconnect") {
      assert.equal(protocol, "workspace.interconnect.reconnect");
      assert.deepEqual(payload, { workspace_id: workspace });
      if (failRead) throw new DesktopRuntimeError("remote.connection_refused", "synthetic");
      return {} as TResponse;
    }
    if (tauri === "workspace_remote_capability_invoke") {
      const request = payload as WorkspaceRemoteCapabilityInvokeRequest;
      assert.equal(request.workspace_id, workspace);
      assert.equal(request.content_id, "server.pixel_room");
      assert.equal(request.action, "pixel_room.world_read", "map writes never fall back to generic/current-subject dispatch");
      if (failRead) throw new DesktopRuntimeError("remote.connection_refused", "synthetic");
      const delay = nextRead;
      nextRead = null;
      if (delay) await delay();
      const bytes = new TextEncoder().encode(JSON.stringify(world)), offset = request.arguments.byte_offset as number;
      let end = Math.min(offset + Math.min(request.arguments.max_bytes as number, 24 * 1024), bytes.length);
      while (end < bytes.length && (bytes[end]! & 0xc0) === 0x80) end -= 1;
      return { content_id: "server.pixel_room", action: request.action, data: { range: {
        revision: world.revision, source_revision: world.revision, source_channel: "published",
        fragment: new TextDecoder().decode(bytes.subarray(offset, end)), next_byte_offset: end < bytes.length ? end : null,
        total_byte_length: bytes.length, current_member_id: binding.publication.member_id, current_member_display_name: "Member",
        role_kind: "administrator", published_source: binding.publication.published_source,
      } } } as TResponse;
    }
    assert.equal(tauri, "workspace_pixel_room_map_write_part", "no local-host/native-owner writer fallback is available");
    assert.equal(protocol, "workspace.pixel_room.map_write_part");
    const request = payload as WorkspacePixelRoomMapWriteRequest, part = request.part;
    if (conflict) { conflict = false; throw new DesktopRuntimeError("remote.idempotency_conflict", "synthetic"); }
    if (JSON.stringify(request.binding) !== JSON.stringify(binding) || JSON.stringify(part.expected_binding) !== JSON.stringify(binding.publication))
      throw new DesktopRuntimeError("remote.request_context_changed", "synthetic");
    let progress = receipts.get(part.mutation_id);
    if (!progress) {
      if (world.revision !== part.expected_revision) throw new DesktopRuntimeError("pixel_room.revision_conflict", "synthetic");
      const fragments = uploads.get(part.upload_id) ?? [];
      assert.equal(part.part_index, fragments.length);
      fragments.push(part.fragment); uploads.set(part.upload_id, fragments);
      const committed = fragments.length === part.part_count;
      if (committed) {
        const patch = JSON.parse(fragments.join("")) as { map: DraftWorld["maps"][number] };
        assert.ok(world.maps.some((map) => map.id === part.map_id));
        world.maps = world.maps.map((map) => map.id === part.map_id ? patch.map : map);
        world.revision += 1;
      }
      progress = { upload_id: part.upload_id, received_parts: fragments.length, committed, changed: committed, revision: world.revision };
      receipts.set(part.mutation_id, progress);
    }
    if (hold) await hold;
    if (loseReply) { loseReply = false; throw new DesktopRuntimeError("remote.mutation_outcome_unknown", "synthetic"); }
    return { content_id: "server.pixel_room", action: "pixel_room.map_write_part", data: { progress } } as TResponse;
  });
  return { owner: new ServerPixelRoomViews(bundle.remotePixelRoom), calls, binding, world: () => world,
    writes: () => calls.filter((call) => call.tauri === "workspace_pixel_room_map_write_part").map((call) => call.payload as WorkspacePixelRoomMapWriteRequest),
    loseNextReply: () => { loseReply = true; }, supported: (next: boolean) => { supported = next; },
    conflictNext: () => { conflict = true; },
    failRead: (next: boolean) => { failRead = next; },
    reconnect: () => bundle.workspaceInterconnect.reconnect(workspace),
    delayNextRead: (next: () => Promise<void>) => { nextRead = next; },
    hold: (pending: Promise<void> | null) => { hold = pending; } };
}

test("Desktop authenticated Server entry writes existing public and exact member maps through the original guarded port", async () => {
  const source = fixture(), view = await source.owner.open(workspace, "window:draft", signal());
  const state = view.composition.viewState!.restore()!, draft = draftWorld(state.world);
  const publicMap = draft.maps.find((map) => map.ownership.kind === "public")!;
  publicMap.name = "Public edit by an ordinary scoped member";
  draft.maps.find((map) => map.id === "member-room")!.name = "My private edit";
  assert.ok(view.persistence.saveShared);
  const saved = await view.persistence.save(draft, state.committedWorld.revision, signal());
  assert.equal(saved.revision, state.world.revision + 2);
  assert.equal(source.world().maps.find((map) => map.id === publicMap.id)!.name, publicMap.name);
  assert.equal(source.world().maps.find((map) => map.id === "member-room")!.name, "My private edit");
  for (const request of source.writes()) {
    assert.deepEqual(request.binding, source.binding);
    assert.deepEqual(request.part.expected_binding, source.binding.publication);
    assert.match(request.part.mutation_id, /^[a-f0-9]{32}$/);
  }
  assert.ok(source.calls.every((call) => !call.tauri.startsWith("server_local")));
  await assert.rejects(view.runtime.assetBackend.save({ bytes: new Uint8Array([1]), displayName: "new private bytes", mimeType: "image/png" }, signal()));
  view.detach(); source.owner.dispose();
});

test("Desktop Unknown close/reopen retains original draft, source binding and part IDs without automatic replay", async () => {
  const source = fixture(), first = await source.owner.open(workspace, "window:draft", signal());
  const state = first.composition.viewState!.restore()!, draft = draftWorld(state.world);
  draft.maps.find((map) => map.id === "member-room")!.name = "Original uncertain intent";
  source.loseNextReply();
  await assert.rejects(first.persistence.save(draft, state.world.revision, signal()), /待确认/);
  assert.equal(first.snapshot()!.status, "unknown");
  assert.equal(typeof first.discardConflict, "function");
  await assert.rejects(first.discardConflict(signal()));
  assert.equal(first.snapshot()!.status, "unknown");
  const request = source.writes()[0]!;
  const altered = structuredClone(draft); altered.maps[0]!.name = "Replacement is not the original save";
  await assert.rejects(first.persistence.save(altered, state.world.revision, signal()), /待确认/);
  assert.equal(source.writes().length, 1);
  first.detach();
  assert.equal(first.assets.snapshot().disposed, true);
  const reopened = await source.owner.open(workspace, "window:draft", signal());
  assert.equal(source.writes().length, 1, "opening cannot resend an uncertain mutation");
  assert.equal(reopened.composition.viewState!.restore()!.world.maps.find((map) => map.id === "member-room")!.name, "Original uncertain intent");
  await reopened.retryOriginal(signal());
  assert.deepEqual(source.writes()[1], request);
  assert.equal(source.writes().length, request.part.part_count + 1);
  assert.equal(reopened.snapshot()!.status, "ready");
  assert.equal(source.world().revision, state.world.revision + 1, "original receipts prevent double commit");
  reopened.detach(); source.owner.dispose();
});

test("closing while a physical part is accepted keeps its receipt, stops display and never sends a replacement", async () => {
  const source = fixture(), first = await source.owner.open(workspace, "window:draft", signal());
  const state = first.composition.viewState!.restore()!, draft = draftWorld(state.world);
  draft.maps.find((map) => map.id === "member-room")!.name = "Accepted before close";
  let release: () => void = () => assert.fail("fixture hold not initialized");
  source.hold(new Promise<void>((done) => { release = done; }));
  const controller = new AbortController(), pending = first.persistence.save(draft, state.world.revision, controller.signal);
  const rejected = assert.rejects(pending);
  assert.equal(source.writes().length, 1, "the first physical part has reached its original owner");
  controller.abort(); first.detach(); release(); await rejected; source.hold(null);
  const original = source.writes()[0]!;
  assert.equal(source.writes().length, 1, "view cleanup never supplements the save or sends an abort");
  const reopened = await source.owner.open(workspace, "window:draft", signal());
  await reopened.retryOriginal(signal());
  assert.equal(source.writes().length, original.part.part_count, "the receipt from the cancelled display is reused without re-sending that part");
  assert.equal(reopened.snapshot()!.status, "ready");
  reopened.detach(); source.owner.dispose();
});

test("new sender/source epochs retire the old attachment, never importing its Unknown intent into the new source", async () => {
  for (const change of ["native", "source", "member"] as const) {
    const source = fixture(), first = await source.owner.open(workspace, "window:draft", signal());
    const state = first.composition.viewState!.restore()!, draft = draftWorld(state.world);
    draft.maps.find((map) => map.id === "member-room")!.name = "Do not transplant";
    source.loseNextReply(); await assert.rejects(first.persistence.save(draft, state.world.revision, signal())); first.detach();
    if (change === "native") source.binding.native_epoch = "native-epoch-2";
    else if (change === "source") source.binding.publication.source_epoch = "source-epoch-2";
    else source.binding.publication.member_id = "8".repeat(32);
    const next = await source.owner.open(workspace, "window:draft", signal());
    const before = source.writes().length;
    await assert.rejects(first.retryOriginal(signal()));
    assert.equal(source.writes().length, before);
    assert.equal(next.composition.viewState!.restore()!.dirty, false);
    assert.equal(next.snapshot()!.status, "ready");
    next.detach(); source.owner.dispose();
  }
});

test("scoped administrator labels cannot edit foreign/native private rooms, create maps, alter roots or add asset bytes", async () => {
  for (const edit of [
    (world: DraftWorld) => { world.maps.find((map) => map.id === "foreign-room")!.name = "Forbidden"; },
    (world: DraftWorld) => { world.maps[0]!.name = "Native owner private room"; },
    (world: DraftWorld) => { world.maps.push({ ...structuredClone(world.maps[0]!), id: "public-created", ownership: { kind: "public" } }); },
    (world: DraftWorld) => { world.name = "New root"; },
    (world: DraftWorld) => { world.maps.find((map) => map.id === "member-room")!.ownership = { kind: "public" }; },
  ]) {
    const source = fixture(), view = await source.owner.open(workspace, "window:draft", signal());
    const state = view.composition.viewState!.restore()!, draft = draftWorld(state.world); edit(draft);
    await assert.rejects(view.persistence.save(draft, state.world.revision, signal()), /尚未发送/);
    assert.equal(source.writes().length, 0);
    assert.equal(view.snapshot()!.status, "ready");
    view.detach(); source.owner.dispose();
  }
});

test("CAS prevents overwriting a newer publication, and unsupported guard sources remain published-only", async () => {
  const source = fixture(), view = await source.owner.open(workspace, "window:draft", signal());
  const state = view.composition.viewState!.restore()!, draft = draftWorld(state.world);
  draft.maps.find((map) => map.id === "member-room")!.name = "Stale attempt";
  source.world().revision += 1;
  await assert.rejects(view.persistence.save(draft, state.world.revision, signal()), /房间已有变更/);
  assert.equal(view.snapshot()!.status, "conflict");
  assert.notEqual(source.world().maps.find((map) => map.id === "member-room")!.name, "Stale attempt");
  view.detach(); source.owner.dispose();
  const old = fixture(); old.supported(false);
  const readonly = await old.owner.open(workspace, "window:draft", signal());
  assert.equal(readonly.persistence.saveShared, undefined, "a legacy publication cannot advertise an editable shared persistence");
  assert.equal(readonly.persistence.loadDraft, undefined);
  assert.equal(readonly.persistence.publish, undefined);
  await assert.rejects(readonly.persistence.save(readonly.composition.viewState!.restore()!.world, 0, signal()));
  assert.equal(old.writes().length, 0);
  readonly.detach(); old.owner.dispose();
});

test("confirmed conflict keeps the original draft; only explicit recovery from a fresh baseline resumes writes", async () => {
  const source = fixture(), first = await source.owner.open(workspace, "window:draft", signal());
  const original = draftWorld(first.composition.viewState!.restore()!.world);
  const name = (world: World) => world.maps.find((map) => map.id === "member-room")!.name;
  original.maps.find((map) => map.id === "member-room")!.name = "Original conflict draft";
  source.conflictNext();
  await assert.rejects(first.persistence.save(original, original.revision, signal()), /房间已有变更/);
  const rejected = source.writes()[0]!;
  first.detach();
  source.world().maps.find((map) => map.id === "member-room")!.name = "New published baseline";
  source.world().revision += 1;
  const inspect = await source.owner.open(workspace, "window:draft", signal(), "inspect");
  assert.equal(name(inspect.composition.viewState!.restore()!.world), "New published baseline");
  assert.equal(inspect.persistence.saveShared, undefined);
  await assert.rejects(inspect.persistence.save(original, source.world().revision, signal()));
  await assert.rejects(inspect.discardConflict(signal()));
  inspect.detach();
  const reopened = await source.owner.open(workspace, "window:draft", signal());
  assert.equal(name(reopened.composition.viewState!.restore()!.world), "Original conflict draft");
  assert.equal(reopened.snapshot()!.status, "conflict");
  assert.equal(source.writes().length, 1, "inspect, return and rejecting the discard never write");
  assert.equal(typeof reopened.discardConflict, "function");
  source.failRead(true);
  await assert.rejects(reopened.discardConflict(signal()));
  assert.equal(name(reopened.composition.viewState!.restore()!.world), "Original conflict draft");
  assert.equal(reopened.snapshot()!.status, "conflict");
  assert.equal(source.writes().length, 1);
  source.failRead(false);
  await assert.rejects(reopened.discardConflict(signal()), "room recovery cannot bypass the paused authenticated connection");
  await source.reconnect();
  await reopened.discardConflict(signal());
  const fresh = reopened.composition.viewState!.restore()!;
  assert.equal(name(fresh.world), "New published baseline");
  assert.equal(fresh.publishedRevision, source.world().revision);
  assert.equal(fresh.dirty, false);
  assert.equal(reopened.snapshot()!.status, "ready");
  assert.equal(source.writes().length, 1, "discard only reads and never replays");
  const edited = draftWorld(fresh.world);
  edited.maps.find((map) => map.id === "member-room")!.name = "New intentional edit";
  await reopened.persistence.save(edited, fresh.committedWorld.revision, signal());
  assert.equal(name(source.world()), "New intentional edit");
  assert.equal(source.writes()[1]!.part.expected_revision, fresh.committedWorld.revision);
  assert.notEqual(source.writes()[1]!.part.mutation_id, rejected.part.mutation_id);
  assert.deepEqual(source.writes()[1]!.binding, rejected.binding);
  reopened.detach(); source.owner.dispose();
});

test("a rejection after a lost receipt does not convert an earlier unknown part into a discardable conflict", async () => {
  const source = fixture(), view = await source.owner.open(workspace, "window:draft", signal());
  const draft = draftWorld(view.composition.viewState!.restore()!.world);
  draft.maps.find((map) => map.id === "member-room")!.name = "Possibly already saved";
  source.loseNextReply();
  await assert.rejects(view.persistence.save(draft, draft.revision, signal()), /待确认/);
  source.conflictNext();
  await assert.rejects(view.retryOriginal(signal()), /待确认/);
  assert.equal(view.snapshot()!.status, "unknown");
  assert.deepEqual(source.writes()[1], source.writes()[0]);
  await assert.rejects(view.discardConflict(signal()));
  assert.deepEqual(view.composition.viewState!.restore()!.world, draft);
  view.detach(); source.owner.dispose();
});

test("discard invalidates the old editor's final draft capture even when the published revision did not change", async () => {
  const source = fixture(), view = await source.owner.open(workspace, "window:draft", signal());
  const previousEditor = view.composition.viewState!;
  const previousPersistence = view.persistence, previousGeneration = view.snapshot()!.editorGeneration;
  const before = previousEditor.restore()!, draft = draftWorld(before.world);
  draft.maps.find((map) => map.id === "member-room")!.name = "Must not reappear after discard";
  source.conflictNext();
  await assert.rejects(view.persistence.save(draft, before.committedWorld.revision, signal()), /房间已有变更/);
  await view.discardConflict(signal());
  assert.equal(view.composition.viewState!.restore()!.committedWorld.revision, before.committedWorld.revision);
  previousEditor.store({ ...before, world: draft, dirty: true, editing: true });
  await assert.rejects(previousPersistence.save(draft, before.committedWorld.revision, signal()));
  assert.equal(view.composition.viewState!.restore()!.dirty, false);
  assert.deepEqual(view.composition.viewState!.restore()!.world, before.world);
  assert.notEqual(view.snapshot()!.editorGeneration, previousGeneration);
  assert.equal(source.writes().length, 1);
  view.detach(); source.owner.dispose();
});

test("closing or changing the exact publication epoch during conflict recovery leaves the original draft untouched", async () => {
  const source = fixture(), first = await source.owner.open(workspace, "window:draft", signal());
  const draft = draftWorld(first.composition.viewState!.restore()!.world);
  draft.maps.find((map) => map.id === "member-room")!.name = "Retained drift draft";
  source.world().revision += 1;
  await assert.rejects(first.persistence.save(draft, draft.revision, signal()), /房间已有变更/);
  let started = () => {}, release = () => {};
  const enteringRead = new Promise<void>((done) => { started = done; });
  const reading = new Promise<void>((done) => { release = done; });
  source.delayNextRead(async () => { started(); await reading; });
  const pending = assert.rejects(first.discardConflict(signal()));
  await enteringRead;
  assert.equal(first.snapshot()!.status, "reloading");
  await assert.rejects(first.discardConflict(signal()));
  first.detach(); release(); await pending;
  const reopened = await source.owner.open(workspace, "window:draft", signal());
  assert.equal(reopened.snapshot()!.status, "conflict");
  source.delayNextRead(async () => { source.binding.publication.source_epoch = "source-epoch-2"; });
  await assert.rejects(reopened.discardConflict(signal()));
  assert.equal(reopened.snapshot()!.status, "conflict");
  assert.deepEqual(reopened.composition.viewState!.restore()!.world, draft);
  assert.equal(source.writes().length, 1);
  const next = await source.owner.open(workspace, "window:draft", signal());
  assert.equal(next.snapshot()!.status, "ready");
  assert.equal(next.composition.viewState!.restore()!.dirty, false);
  assert.equal(reopened.snapshot(), null);
  next.detach(); source.owner.dispose();
});

test("discard after a second map conflict preserves the first confirmed map and does not replay the failed one", async () => {
  const source = fixture(), view = await source.owner.open(workspace, "window:draft", signal());
  const draft = draftWorld(view.composition.viewState!.restore()!.world);
  const name = (id: string) => source.world().maps.find((map) => map.id === id)!.name;
  draft.maps.find((map) => map.id === "member-room")!.name = "First confirmed map";
  draft.maps.find((map) => map.id === "public-map")!.name = "Second stale map";
  await assert.rejects(view.persistence.save(draft, draft.revision, signal(), (progress) => {
    if (progress.savedMapIds.length !== 1) return;
    source.world().maps.find((map) => map.id === "public-map")!.name = "Other publication update";
    source.world().revision += 1;
  }), /房间已有变更/);
  assert.equal(name("member-room"), "First confirmed map");
  assert.equal(name("public-map"), "Other publication update");
  const before = source.writes().length;
  await view.discardConflict(signal());
  assert.deepEqual(view.composition.viewState!.restore()!.world, source.world());
  assert.equal(source.writes().length, before);
  assert.equal(view.snapshot()!.status, "ready");
  view.detach(); source.owner.dispose();
});

test("normal Desktop Server routing uses the authenticated retained lease and not a permanent read-only override", async () => {
  const source = await readFile("apps/yichen-desktop-ui/src/modules/pixel-room/pixel-room-workspace-surface.tsx", "utf8");
  assert.match(source, /runtimePorts=\{props\.serverRuntimes\.remotePixelRoom\}/);
  assert.match(source, /serverPixelRoomViews\(props\.runtimePorts\)/);
  assert.match(source, /persistence: connection\.lease\.persistence/);
  assert.match(source, /sessionComposition=\{connection\.lease\.composition\}/);
  assert.match(source, /readOnlyLayout: inspect \|\| view\?\.status !== "ready" \|\| connection\.lease\.persistence\.saveShared === undefined/);
  assert.match(source, /controller\.signal, inspect \? "inspect" : "edit"/);
  assert.match(source, /if \(!window\.confirm\([^\n]+\)\) return;\s*try \{\s*await connection\.lease\.discardConflict/);
  assert.doesNotMatch(source, /readOnlyLayout: true/);
});

test("older native command absence is read-only, while a transport failure is not mistaken for unsupported guard", async () => {
  const old = createServerPixelRoomBoundMapRuntime(async () => {
    throw new DesktopRuntimeError("Command workspace_pixel_room_map_binding_read not found", "synthetic");
  });
  assert.equal(await old.capture(workspace, signal()), null);
  const offline = createServerPixelRoomBoundMapRuntime(async () => {
    throw new DesktopRuntimeError("remote.connection_refused", "synthetic");
  });
  await assert.rejects(offline.capture(workspace, signal()), (error: unknown) => error instanceof DesktopRuntimeError
    && error.code === "remote.connection_refused");
});

test("a verified native idempotency conflict remains terminal and cannot mint a replacement part", async () => {
  const source = fixture(), view = await source.owner.open(workspace, "window:draft", signal());
  const state = view.composition.viewState!.restore()!, draft = draftWorld(state.world);
  draft.maps.find((map) => map.id === "member-room")!.name = "Conflicting original key";
  source.conflictNext();
  await assert.rejects(view.persistence.save(draft, state.world.revision, signal()), /房间已有变更/);
  assert.equal(view.snapshot()!.status, "conflict");
  const count = source.writes().length;
  await assert.rejects(view.retryOriginal(signal()));
  assert.equal(source.writes().length, count);
  assert.equal(source.world().revision, state.world.revision);
  view.detach(); source.owner.dispose();
});
