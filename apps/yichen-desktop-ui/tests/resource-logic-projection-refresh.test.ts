import assert from "node:assert/strict";
import test from "node:test";
import { ResourceLogicStore } from "../src/components/resources/resource-logic-store.js";
import type {
  ResourceManagerLogicLoadResult,
  ResourceManagerLogicPackageTree,
  ResourceManagerRuntimePort,
} from "../src/platform/resource-manager-runtime.js";

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

const tree = (version: number) =>
  ({
    resource_id: 1,
    root_items: [],
    groups: [],
    version,
  }) as unknown as ResourceManagerLogicPackageTree;
const directory = {} as ResourceManagerLogicLoadResult;

test("directory-only invalidation allows an in-flight package read to finish", async () => {
  const pending = deferred<ResourceManagerLogicPackageTree>();
  const store = new ResourceLogicStore({
    loadLogicPackageTree: () => pending.promise,
  } as unknown as ResourceManagerRuntimePort);
  const load = store.loadPackageTree(1);
  store.invalidateDirectories();
  pending.resolve(tree(1));
  await load;
  assert.deepEqual(store.getSnapshot().packageTrees.get(1), {
    data: tree(1),
    loading: false,
    error: null,
  });
});

test("resource projection changes reload package data while ordinary directory reads reuse it", async () => {
  let reads = 0;
  const store = new ResourceLogicStore({
    loadLogic: async () => directory,
    loadLogicPackageTree: async () => tree(++reads),
  } as unknown as ResourceManagerRuntimePort);
  await store.loadPackageTree(1);
  await store.loadDirectory({ kind: "all" }, true);
  assert.deepEqual(await store.loadPackageTree(1), tree(1));
  store.invalidateResourceProjection();
  assert.deepEqual(await store.loadPackageTree(1), tree(2));
  assert.equal(reads, 2);
});

test("resource invalidation discards old package results without overwriting the new read", async () => {
  const old = deferred<ResourceManagerLogicPackageTree>();
  let reads = 0;
  const store = new ResourceLogicStore({
    loadLogicPackageTree: () =>
      ++reads === 1 ? old.promise : Promise.resolve(tree(2)),
  } as unknown as ResourceManagerRuntimePort);
  const stale = store.loadPackageTree(1);
  store.invalidateResourceProjection();
  await store.loadPackageTree(1);
  old.resolve(tree(1));
  await stale;
  assert.deepEqual(store.getSnapshot().packageTrees.get(1)?.data, tree(2));
  assert.equal(store.getSnapshot().packageTrees.get(1)?.loading, false);
});
