import assert from "node:assert/strict";
import test from "node:test";
import { cleanupRetiredPersonalRoomBrowserData } from "./world-browser-cleanup.js";
import { createDefaultWorld } from "./world-model.js";
import { worldStorageKey, type WorldStorage } from "./world-storage.js";

test("local browser retirement precedes scoped asset reconciliation and preserves formal records", async () => {
  const ownerId = "owner-a";
  const retiredKey = "yichen.pixel_room.document.v1:owner-a";
  const currentKey = worldStorageKey(ownerId);
  const current = JSON.stringify({ schema_version: 3, owner_id: ownerId, world: createDefaultWorld(ownerId) });
  const values = new Map([[retiredKey, JSON.stringify({ schema_version: 1 })], [currentKey, current]]);
  const storage: WorldStorage = { getItem: (key) => values.get(key) ?? null, setItem: (key, value) => { values.set(key, value); }, removeItem: (key) => { values.delete(key); } };
  let reconciled = false;
  await cleanupRetiredPersonalRoomBrowserData(ownerId, "personal", { storage, reconcile: async (owner, refs) => {
    assert.equal(owner, ownerId);
    assert.deepEqual([...refs], []);
    assert.equal(values.has(retiredKey), false);
    assert.equal(values.get(currentKey), current);
    reconciled = true;
    return { missingAssetRefs: [], removedAssetRefs: [], retainedAssetRefs: [] };
  } });
  assert.equal(reconciled, true);
});

test("trusted-device cleanup never reads the entry device's browser data as the owner's room", async () => {
  const storage: WorldStorage = { getItem() { assert.fail("must not read B's storage"); }, setItem() { assert.fail("must not write"); } };
  assert.equal(await cleanupRetiredPersonalRoomBrowserData("owner-a", "trusted_device", { storage, reconcile: async () => { assert.fail("must not reconcile B's assets"); } }), null);
});

test("future browser data is refused before any asset reconciliation or retirement", async () => {
  const future = JSON.stringify({ schema_version: 4, owner_id: "owner-a", world: { schemaVersion: 4 } });
  const storage: WorldStorage = { getItem: (key) => key === worldStorageKey("owner-a") ? future : null, setItem() { assert.fail("must not write"); }, removeItem() { assert.fail("must not remove"); } };
  await assert.rejects(cleanupRetiredPersonalRoomBrowserData("owner-a", "personal", { storage, reconcile: async () => { assert.fail("must not erase future assets"); } }), /future_version/);
});
