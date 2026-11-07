import assert from "node:assert/strict";
import test from "node:test";
import { createDefaultWorld, type ImageRef, type World, WorldValidationError } from "./world-model.js";
import { createTestWorld } from "./world-test-fixtures.js";
import {
  discardRetiredWorldStorage,
  loadPublishedWorld,
  loadWorld,
  loadWorldAssetReferences,
  loadWorldRecord,
  publishWorld,
  saveSharedWorld,
  saveWorld,
  WorldRevisionConflictError,
  WorldStorageError,
  worldStorageKey,
  type WorldStorage,
} from "./world-storage.js";

function memoryStorage(): WorldStorage & { values: Map<string, string>; writes: number } {
  return { values: new Map(), writes: 0, get length() { return this.values.size; }, key(index) { return [...this.values.keys()][index] ?? null; }, getItem(key) { return this.values.get(key) ?? null; }, setItem(key, value) { this.writes += 1; this.values.set(key, value); }, removeItem(key) { this.values.delete(key); } };
}

test("read and unchanged confirmations do not persist defaults or allocate periodic work", () => {
  const storage = memoryStorage();
  const record = loadWorldRecord("owner-a", storage);
  assert.equal(record.source, "default");
  assert.equal(storage.writes, 0);
  assert.equal(saveWorld("owner-a", record.world, { expectedRevision: 0, storage }).changed, false);
  assert.equal(storage.writes, 0);
});

test("event changes persist once and unchanged confirmations do not bump revision", () => {
  const storage = memoryStorage();
  const world = loadWorld("owner-a", storage);
  const first = saveWorld("owner-a", { ...world, name: "New name" }, { expectedRevision: world.revision, storage });
  assert.equal(first.changed, true);
  assert.equal(first.world.revision, 1);
  assert.equal(storage.writes, 1);
  const second = saveWorld("owner-a", first.world, { expectedRevision: 1, storage });
  assert.equal(second.changed, false);
  assert.equal(second.world.revision, 1);
  assert.equal(storage.writes, 1);
});

test("owner keys are isolated and payload cannot claim a different owner", () => {
  const storage = memoryStorage();
  const a = createDefaultWorld("owner-a");
  saveWorld("owner-a", { ...a, name: "A" }, { expectedRevision: 0, storage });
  assert.equal(loadWorld("owner-b", storage).name, "我的像素房间");
  assert.throws(() => saveWorld("owner-b", a, { expectedRevision: 0, storage }), /owner_mismatch/);
  assert.notEqual(worldStorageKey("owner:a"), worldStorageKey("owner/a"));
});

test("stale viewer cannot overwrite a committed revision", () => {
  const storage = memoryStorage();
  const a = loadWorld("owner-a", storage);
  const b = loadWorld("owner-a", storage);
  saveWorld("owner-a", { ...a, name: "first" }, { expectedRevision: 0, storage });
  assert.throws(() => saveWorld("owner-a", { ...b, name: "stale" }, { expectedRevision: 0, storage }), WorldRevisionConflictError);
  assert.equal(loadWorld("owner-a", storage).name, "first");
  assert.equal(storage.writes, 1);
});

test("draft and published layout use separate atomic records", () => {
  const storage = memoryStorage();
  const draft = saveWorld("owner-a", { ...loadWorld("owner-a", storage), name: "draft-v1" }, { expectedRevision: 0, storage }).world;
  const published = publishWorld("owner-a", draft, { expectedRevision: 0, storage });
  assert.equal(published.world.revision, 1);
  saveWorld("owner-a", { ...draft, name: "unfinished next draft", maps: draft.maps.map((map) => ({ ...map, portals: [], entry: { column: 0, row: 0 }, tiles: map.tiles.map((tile, index) => index === 0 ? { ...tile, walkableOverride: false } : tile) })) }, { expectedRevision: 1, storage });
  assert.equal(loadPublishedWorld("owner-a", storage)!.name, "draft-v1");
  assert.equal(loadWorld("owner-a", storage).name, "unfinished next draft");
  assert.throws(() => publishWorld("owner-a", loadWorld("owner-a", storage), { expectedRevision: 1, storage }), (cause: unknown) => cause instanceof WorldValidationError && cause.issues.some((issue) => issue.code === "blocked_entry"));
});

test("shared saves synchronize owned appearance and matching content without publishing draft layout", () => {
  const storage = memoryStorage();
  const ownerId = "owner-a";
  const image = (assetRef: string): ImageRef => ({ kind: "asset", assetRef, width: 24, height: 24 });
  const base = createTestWorld(ownerId);
  const foreignAvatar = { ...base.avatars[0]!, id: "foreign-avatar", ownerId: "owner-b", image: image("foreign-original") };
  const published: World = { ...base, avatars: [...base.avatars, foreignAvatar] };
  publishWorld(ownerId, published, { expectedRevision: 0, storage });
  const content = (id: string, text: string) => ({ id, authorId: ownerId, authorName: "A", createdAt: "1970-01-01T00:00:00.000Z", content: { kind: "text" as const, text } });
  const home = base.maps[0]!;
  const sharedInstance = home.furniture[0]!;
  const draftOnlyMap = { ...base.maps[1]!, id: "draft-only", portals: [], furniture: [{ ...sharedInstance, content: [content("draft-only-note", "Not shared")] }] };
  const foreignCharacter = { id: "foreign-character", ownerId: "owner-b", name: "Foreign draft character", image: image("foreign-draft-character") };
  const draft: World = {
    ...published,
    name: "Unpublished world",
    tileDefinitions: published.tileDefinitions.map((definition, index) => index === 0 ? { ...definition, name: "Unpublished tile" } : definition),
    furnitureDefinitions: published.furnitureDefinitions.map((definition, index) => index === 0 ? { ...definition, name: "Unpublished furniture" } : definition),
    avatars: [...base.avatars, { ...foreignAvatar, image: image("foreign-draft") }, { ...base.avatars[0]!, id: "removed-owned-avatar" }],
    characterDefinitions: [{ id: "removed-owned-character", ownerId, name: "Remove me", image: image("removed-character") }, foreignCharacter],
    maps: [...published.maps.map((map) => map.id === home.id ? {
      ...map,
      entry: { column: 0, row: 0 },
      portals: [],
      furniture: map.furniture.filter((instance) => instance.id !== "desk").map((instance) => instance.id === sharedInstance.id ? { ...instance, position: { ...instance.position, row: instance.position.row + 1 }, content: [content("old-note", "Old shared text")] } : instance),
    } : map), draftOnlyMap],
  };
  const firstDraft = saveWorld(ownerId, draft, { expectedRevision: 0, storage }).world;
  const latestDraft = saveWorld(ownerId, { ...firstDraft, name: "Latest unpublished world" }, { expectedRevision: 1, storage }).world;
  const shared: World = {
    ...published,
    avatars: [...base.avatars.map((avatar, index) => index === 0 ? { ...avatar, image: image("new-owned-appearance") } : avatar), { ...foreignAvatar, image: image("incoming-foreign") }, { ...base.avatars[0]!, id: "added-owned-avatar" }],
    characterDefinitions: [{ id: "added-owned-character", ownerId, name: "New personal character", image: image("new-owned-character") }, { ...foreignCharacter, image: image("incoming-foreign-character") }],
    maps: published.maps.map((map) => ({ ...map, furniture: map.furniture.map((instance) => instance.id === sharedInstance.id ? { ...instance, content: [content("new-note", "Latest shared text")], currentContentId: "new-note", switchedBy: { memberId: ownerId, displayName: "A" } } : instance) })),
  };
  storage.writes = 0;
  const result = saveSharedWorld(ownerId, shared, { expectedRevision: 1, storage });
  const storedDraft = loadWorld(ownerId, storage);
  assert.equal(result.world.revision, 2);
  assert.equal(storedDraft.revision, 3);
  assert.equal(storedDraft.name, latestDraft.name);
  assert.deepEqual(storedDraft.tileDefinitions, latestDraft.tileDefinitions);
  assert.deepEqual(storedDraft.furnitureDefinitions, latestDraft.furnitureDefinitions);
  assert.deepEqual(storedDraft.maps[0]!.entry, latestDraft.maps[0]!.entry);
  assert.deepEqual(storedDraft.maps[0]!.portals, latestDraft.maps[0]!.portals);
  assert.deepEqual(storedDraft.maps[0]!.furniture.map((instance) => [instance.id, instance.position]), latestDraft.maps[0]!.furniture.map((instance) => [instance.id, instance.position]));
  assert.deepEqual(storedDraft.maps.at(-1), draftOnlyMap);
  assert.deepEqual(storedDraft.maps[0]!.furniture[0]!.content, shared.maps[0]!.furniture[0]!.content);
  assert.equal(storedDraft.maps[0]!.furniture[0]!.currentContentId, "new-note");
  assert.deepEqual(storedDraft.maps[0]!.furniture[0]!.switchedBy, { memberId: ownerId, displayName: "A" });
  assert.deepEqual(storedDraft.avatars.find((avatar) => avatar.id === "owner")!.image, image("new-owned-appearance"));
  assert.deepEqual(storedDraft.avatars.find((avatar) => avatar.id === foreignAvatar.id), latestDraft.avatars.find((avatar) => avatar.id === foreignAvatar.id));
  assert.equal(storedDraft.avatars.some((avatar) => avatar.id === "removed-owned-avatar"), false);
  assert.equal(storedDraft.avatars.some((avatar) => avatar.id === "added-owned-avatar"), true);
  assert.deepEqual(storedDraft.characterDefinitions, [foreignCharacter, shared.characterDefinitions![0]!]);
  assert.equal(loadPublishedWorld(ownerId, storage)!.name, published.name);
  assert.deepEqual(loadPublishedWorld(ownerId, storage)!.maps, shared.maps);
  assert.equal(storage.writes, 2);
  const unchanged = saveSharedWorld(ownerId, result.world, { expectedRevision: 2, storage });
  assert.equal(unchanged.changed, false);
  assert.equal(loadWorld(ownerId, storage).revision, 3);
  assert.equal(storage.writes, 2);
  const cleared: World = {
    ...result.world,
    avatars: result.world.avatars.filter((avatar) => avatar.id !== "added-owned-avatar"),
    characterDefinitions: result.world.characterDefinitions!.filter((character) => character.ownerId !== ownerId),
    maps: result.world.maps.map((map) => ({ ...map, furniture: map.furniture.map((instance) => instance.id === sharedInstance.id ? { ...instance, content: [], currentContentId: null, switchedBy: null } : instance) })),
  };
  saveSharedWorld(ownerId, cleared, { expectedRevision: 2, storage });
  const clearedDraft = loadWorld(ownerId, storage);
  assert.deepEqual(clearedDraft.maps[0]!.furniture[0]!.content, []);
  assert.equal(clearedDraft.maps[0]!.furniture[0]!.currentContentId, null);
  assert.equal(clearedDraft.maps[0]!.furniture[0]!.switchedBy, null);
  assert.deepEqual(clearedDraft.characterDefinitions, [foreignCharacter]);
  assert.equal(clearedDraft.avatars.some((avatar) => avatar.id === "added-owned-avatar"), false);
});

test("shared saves seed a missing draft from the published world rather than the default", () => {
  const storage = memoryStorage();
  const base = createTestWorld("owner-a");
  const published = publishWorld("owner-a", { ...base, name: "Published custom layout" }, { expectedRevision: 0, storage }).world;
  const shared = { ...published, avatars: published.avatars.map((avatar, index) => index === 0 ? { ...avatar, name: "New appearance" } : avatar) };
  saveSharedWorld("owner-a", shared, { expectedRevision: 1, storage });
  const draft = loadWorld("owner-a", storage);
  assert.equal(draft.revision, 1);
  assert.equal(draft.name, published.name);
  assert.deepEqual(draft.maps, published.maps);
  assert.deepEqual(draft.avatars, shared.avatars);
  assert.equal(loadPublishedWorld("owner-a", storage)!.revision, 2);
});

test("shared save conflicts and invalid data cannot change either record", () => {
  const storage = memoryStorage();
  const base = createTestWorld("owner-a");
  publishWorld("owner-a", base, { expectedRevision: 0, storage });
  saveWorld("owner-a", { ...base, name: "Draft layout" }, { expectedRevision: 0, storage });
  const original = new Map(storage.values);
  storage.writes = 0;
  assert.throws(() => saveSharedWorld("owner-a", base, { expectedRevision: 0, storage }), WorldRevisionConflictError);
  assert.throws(() => saveSharedWorld("owner-a", { ...base, ownerId: "owner-b" }, { expectedRevision: 1, storage }), /owner_mismatch/);
  assert.throws(() => saveSharedWorld("owner-a", { ...base, maps: base.maps.map((map) => ({ ...map, entry: { column: 0, row: 0 } })) }, { expectedRevision: 1, storage }), (cause: unknown) => cause instanceof WorldValidationError && cause.issues.some((issue) => issue.code === "blocked_entry"));
  assert.deepEqual(storage.values, original);
  assert.equal(storage.writes, 0);
  storage.values.set(worldStorageKey("owner-a"), "corrupt");
  assert.throws(() => saveSharedWorld("owner-a", base, { expectedRevision: 1, storage }), /storage_corrupt/);
  assert.equal(storage.values.get(worldStorageKey("owner-a", "published")), original.get(worldStorageKey("owner-a", "published")));
  assert.equal(storage.writes, 0);
});

test("shared synchronization cannot take over a foreign draft avatar ID", () => {
  const storage = memoryStorage();
  const base = createTestWorld("owner-a");
  const foreign = { ...base.avatars[0]!, id: "foreign-avatar", ownerId: "owner-b" };
  saveWorld("owner-a", { ...base, avatars: [...base.avatars, foreign] }, { expectedRevision: 0, storage });
  const original = new Map(storage.values);
  storage.writes = 0;
  assert.throws(() => saveSharedWorld("owner-a", { ...base, avatars: [...base.avatars, { ...foreign, ownerId: "owner-a" }] }, { expectedRevision: 0, storage }), /owner_mismatch/);
  assert.deepEqual(storage.values, original);
  assert.equal(storage.writes, 0);
});

test("a failed published write leaves shared draft data recoverable and retry does not bump it again", () => {
  const storage = memoryStorage();
  const base = createTestWorld("owner-a");
  publishWorld("owner-a", base, { expectedRevision: 0, storage });
  saveWorld("owner-a", { ...base, name: "Unpublished layout" }, { expectedRevision: 0, storage });
  let fail = true;
  const guarded: WorldStorage = {
    getItem: (key) => storage.getItem(key),
    setItem(key, value) {
      if (fail && key === worldStorageKey("owner-a", "published")) throw new Error("blocked published record");
      storage.setItem(key, value);
    },
  };
  const shared = { ...base, avatars: base.avatars.map((avatar, index) => index === 0 ? { ...avatar, name: "Confirmed personal appearance" } : avatar) };
  const original = new Map(storage.values);
  const refuseDraft: WorldStorage = {
    getItem: (key) => storage.getItem(key),
    setItem() { throw new Error("blocked draft record"); },
  };
  assert.throws(() => saveSharedWorld("owner-a", shared, { expectedRevision: 1, storage: refuseDraft }), /storage_write_failed/);
  assert.deepEqual(storage.values, original);
  assert.throws(() => saveSharedWorld("owner-a", shared, { expectedRevision: 1, storage: guarded }), /storage_write_failed/);
  const draft = loadWorld("owner-a", storage);
  assert.equal(draft.name, "Unpublished layout");
  assert.equal(draft.avatars[0]!.name, "Confirmed personal appearance");
  assert.equal(draft.revision, 2);
  assert.equal(loadPublishedWorld("owner-a", storage)!.revision, 1);
  fail = false;
  assert.equal(saveSharedWorld("owner-a", shared, { expectedRevision: 1, storage: guarded }).world.revision, 2);
  assert.equal(loadWorld("owner-a", storage).revision, draft.revision);
});

test("retired v1 and v2 pixel-room records are removed without importing test content or touching other owners", () => {
  const storage = memoryStorage();
  const world = createTestWorld("owner-a");
  const retiredWorld = { ...world, schemaVersion: 2, name: "Retired room" };
  for (const channel of ["draft", "published"] as const) storage.values.set(worldStorageKey("owner-a", channel), JSON.stringify({ schema_version: 2, owner_id: "owner-a", world: retiredWorld }));
  storage.values.set("yichen.pixel_room.document.v1:owner-a", JSON.stringify({ schema_version: 1, document: { schemaVersion: 1, name: "Retired content" } }));
  storage.values.set("yichen.pixel_room.native_migration.v1:owner-a:workspace-a", JSON.stringify({ schemaVersion: 1 }));
  storage.values.set("yichen.pixel_room.native_migration.v1:owner-b:workspace-b", "other owner's marker");
  storage.values.set("another.module:owner-a", "unrelated");
  const record = loadWorldRecord("owner-a", storage);
  assert.equal(record.source, "default");
  assert.equal(record.world.schemaVersion, 3);
  assert.notEqual(record.world.name, retiredWorld.name);
  assert.equal(loadPublishedWorld("owner-a", storage), null);
  assert.deepEqual([...storage.values.keys()].sort(), ["another.module:owner-a", "yichen.pixel_room.native_migration.v1:owner-b:workspace-b"]);
  assert.equal(storage.writes, 0);
  discardRetiredWorldStorage("owner-a", storage);
  assert.equal(storage.writes, 0);
});

test("formal records survive retirement and newly saved envelopes carry schema3", () => {
  const storage = memoryStorage();
  const world = createDefaultWorld("owner-a");
  saveWorld("owner-a", { ...world, name: "Formal draft" }, { expectedRevision: 0, storage });
  publishWorld("owner-a", { ...world, name: "Formal published" }, { expectedRevision: 0, storage });
  const before = new Map(storage.values);
  storage.values.set("yichen.pixel_room.document.v1:owner-a", JSON.stringify({ schema_version: 1 }));
  discardRetiredWorldStorage("owner-a", storage);
  assert.deepEqual(storage.values, before);
  assert.equal(loadWorld("owner-a", storage).name, "Formal draft");
  assert.equal(loadPublishedWorld("owner-a", storage)?.name, "Formal published");
  for (const raw of storage.values.values()) assert.equal(JSON.parse(raw).schema_version, 3);
});

test("corrupt, future-version and wrongly-owned records are not silently replaced", () => {
  for (const invalid of ["{invalid", JSON.stringify({ schema_version: 4 }), JSON.stringify({ schema_version: 3, owner_id: "someone-else", world: createDefaultWorld("owner-a") })]) {
    const storage = memoryStorage();
    storage.values.set(worldStorageKey("owner-a"), invalid);
    assert.throws(() => loadWorld("owner-a", storage), WorldStorageError);
    assert.throws(() => saveWorld("owner-a", createDefaultWorld("owner-a"), { expectedRevision: 0, storage }), WorldStorageError);
    assert.equal(storage.values.get(worldStorageKey("owner-a")), invalid);
    assert.equal(storage.writes, 0);
  }
});

test("future worlds prevent all retirement rather than being erased or downgraded", () => {
  for (const [schema_version, schemaVersion] of [[4, 4], [2, 4], [3, 4]]) {
    const storage = memoryStorage();
    storage.values.set("yichen.pixel_room.document.v1:owner-a", JSON.stringify({ schema_version: 1 }));
    storage.values.set(worldStorageKey("owner-a", "published"), JSON.stringify({ schema_version, owner_id: "owner-a", world: { ...createDefaultWorld("owner-a"), schemaVersion } }));
    const before = new Map(storage.values);
    assert.throws(() => discardRetiredWorldStorage("owner-a", storage), /future_version/);
    assert.deepEqual(storage.values, before);
    assert.equal(loadWorldAssetReferences("owner-a", storage), null);
  }
});

test("retirement requires successful removal and never reports an unavailable cleanup as complete", () => {
  const storage = memoryStorage();
  storage.values.set("yichen.pixel_room.document.v1:owner-a", JSON.stringify({ schema_version: 1 }));
  const unavailable: WorldStorage = { getItem: (key) => storage.getItem(key), setItem: (key, value) => storage.setItem(key, value) };
  assert.throws(() => discardRetiredWorldStorage("owner-a", unavailable), /storage_unavailable/);
  const failing: WorldStorage = { ...unavailable, removeItem() { throw new Error("blocked removal"); } };
  assert.throws(() => discardRetiredWorldStorage("owner-a", failing), /storage_write_failed/);
  assert.equal(storage.values.has("yichen.pixel_room.document.v1:owner-a"), true);
});

test("read/write failures surface and cannot be reported as successful saves", () => {
  const failingRead: WorldStorage = { getItem() { throw new Error("blocked"); }, setItem() { assert.fail("must not write"); } };
  assert.throws(() => loadWorld("owner-a", failingRead), /storage_unavailable/);
  const failingWrite: WorldStorage = { getItem() { return null; }, setItem() { throw new Error("quota"); } };
  assert.throws(() => saveWorld("owner-a", { ...createDefaultWorld("owner-a"), name: "new" }, { expectedRevision: 0, storage: failingWrite }), /storage_write_failed/);
  assert.throws(() => loadWorld("owner-a", null), /storage_unavailable/);
});

test("GC protects both channels and fails closed on corrupt or unavailable records", () => {
  const storage = memoryStorage();
  const image = (assetRef: string): ImageRef => ({ kind: "asset", assetRef, width: 24, height: 24 });
  const world = createDefaultWorld("owner-a");
  const published = { ...world, avatars: [{ ...world.avatars[0]!, image: image("published-ref") }, world.avatars[1]!] };
  publishWorld("owner-a", published, { expectedRevision: 0, storage });
  saveWorld("owner-a", { ...world, avatars: [{ ...world.avatars[0]!, image: image("draft-ref") }, world.avatars[1]!] }, { expectedRevision: 0, storage });
  assert.deepEqual([...(loadWorldAssetReferences("owner-a", storage) ?? [])].sort(), ["draft-ref", "published-ref"]);
  assert.deepEqual([...(loadWorldAssetReferences("owner-b", storage) ?? [])], []);
  storage.values.set(worldStorageKey("owner-a", "published"), "corrupt");
  assert.equal(loadWorldAssetReferences("owner-a", storage), null);
  assert.equal(loadWorldAssetReferences("owner-a", null), null);
});

test("unknown compatible fields are retained rather than erased on a metadata edit", () => {
  const storage = memoryStorage();
  const world = { ...createDefaultWorld("owner-a"), extensionMetadata: { note: "future compatible" } };
  storage.values.set(worldStorageKey("owner-a"), JSON.stringify({ schema_version: 3, owner_id: "owner-a", world }));
  saveWorld("owner-a", { ...loadWorld("owner-a", storage), name: "updated" }, { expectedRevision: 0, storage });
  const stored = JSON.parse(storage.values.get(worldStorageKey("owner-a"))!) as { world: { extensionMetadata: unknown } };
  assert.deepEqual(stored.world.extensionMetadata, { note: "future compatible" });
});
