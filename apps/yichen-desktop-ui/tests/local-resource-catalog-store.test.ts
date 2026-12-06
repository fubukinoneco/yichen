import assert from "node:assert/strict";
import test from "node:test";

import { LocalResourceCatalogStore } from "../src/components/resources/local-resource-catalog-store.js";
import type { ResourceManagerRuntimePort } from "../src/platform/resource-manager-runtime.js";

function catalogResult(generation: number, pending = false) {
  return {
    scope: {
      scan_scope_id: "scope-main",
      root_display_name: "资源目录",
      generation,
      activated_at_unix_ms: 0,
    },
    resources: [],
    loaded_at_unix_ms: generation * 10,
    database_published_at_unix_ms: null,
    credential_read_pending: pending,
  } as never;
}

test("local catalog store coalesces the first read and reuses its snapshot", async () => {
  let loads = 0;
  let resolveLoad!: (value: never) => void;
  const runtime = {
    load: () => {
      loads += 1;
      return new Promise<never>((resolve) => {
        resolveLoad = resolve;
      });
    },
  } as unknown as ResourceManagerRuntimePort;
  const store = new LocalResourceCatalogStore(runtime);

  const first = store.load();
  const second = store.load();
  assert.equal(loads, 1);
  resolveLoad(catalogResult(1, true));
  const [left, right] = await Promise.all([first, second]);
  assert.equal(left, right);
  assert.equal(left.credentialReadPending, true);

  assert.equal(await store.load(), left);
  assert.equal(loads, 1);
});

test("local catalog store ignores an older generation and finishes its read", async () => {
  const runtime = {
    load: async () => catalogResult(2),
  } as unknown as ResourceManagerRuntimePort;
  const store = new LocalResourceCatalogStore(runtime);
  store.publish({
    scope: {
      scan_scope_id: "scope-main",
      root_display_name: "资源目录",
      generation: 3,
      activated_at_unix_ms: 0,
    },
    resources: [],
    refreshedAtUnixMs: 30,
    databasePublishedAtUnixMs: null,
    credentialReadPending: false,
  });
  await store.refresh();

  assert.equal(store.getSnapshot().catalog?.scope.generation, 3);
  assert.equal(store.getSnapshot().loading, false);
});

test("local catalog listeners register before one shared read and refresh after reattach", async () => {
  let loads = 0;
  const runtime = {
    load: async () => catalogResult(++loads),
  } as unknown as ResourceManagerRuntimePort;
  const store = new LocalResourceCatalogStore(runtime);
  const first = store.attach(() => undefined);
  const second = store.attach(() => undefined);
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.equal(loads, 1);

  first.dispose();
  second.dispose();
  const reattached = store.attach(() => undefined);
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.equal(loads, 2);
  reattached.dispose();
});
