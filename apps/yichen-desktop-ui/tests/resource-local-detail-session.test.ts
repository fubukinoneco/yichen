import assert from "node:assert/strict";
import test from "node:test";

import type { ResourceManagerResourceInfo } from "../../../.tmp/yichen-contracts/index.js";
import {
  resourceCatalogWithLocalProjection,
  resourceLocalDetailIdentityKey,
  resourceLocalDetailSessionAccepts,
} from "../src/components/resources/resource-local-detail-session.js";

function deferred<T>(): Readonly<{
  promise: Promise<T>;
  resolve: (value: T) => void;
}> {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((finish) => {
    resolve = finish;
  });
  return { promise, resolve };
}

test("a late local-detail save cannot write into a replaced detail session", async () => {
  let activeIdentityKey = resourceLocalDetailIdentityKey("entry-a", "item-a");
  let activeGeneration = 4;
  const token = {
    identityKey: activeIdentityKey,
    generation: activeGeneration,
  };
  const pending = deferred<string>();

  activeIdentityKey = resourceLocalDetailIdentityKey("entry-b", "item-b");
  activeGeneration += 1;
  pending.resolve("saved");
  await pending.promise;

  assert.equal(
    resourceLocalDetailSessionAccepts(
      token,
      activeIdentityKey,
      activeGeneration,
    ),
    false,
  );
});

test("catalog projection rejects a save response older than the visible catalog", () => {
  const resource = {
    entry_id: "entry-a",
    record_revision: 3,
  } as ResourceManagerResourceInfo;
  const current = {
    scope: { generation: 12 },
    resources: [resource],
    refreshedAtUnixMs: 1_000,
    extraProjection: { owner: "workspace-a" },
  };
  const stale = {
    ...resource,
    record_revision: 2,
  } as ResourceManagerResourceInfo;

  assert.deepEqual(resourceCatalogWithLocalProjection(current, stale, 10, 11), {
    action: "ignore",
  });
  assert.deepEqual(resourceCatalogWithLocalProjection(current, stale, 12, 12), {
    action: "ignore",
  });
});

test("catalog projection preserves view fields and reloads across an incomplete generation gap", () => {
  const resource = {
    entry_id: "entry-a",
    record_revision: 3,
  } as ResourceManagerResourceInfo;
  const current = {
    scope: { generation: 1, owner: "workspace-a" },
    resources: [resource],
    refreshedAtUnixMs: 1_000,
    extraProjection: { source: "catalog-view" },
  };
  const saved = {
    ...resource,
    record_revision: 4,
  } as ResourceManagerResourceInfo;

  assert.deepEqual(resourceCatalogWithLocalProjection(current, saved, 5, 6), {
    action: "reload",
  });

  const decision = resourceCatalogWithLocalProjection(current, saved, 1, 6);
  assert.equal(decision.action, "apply");
  if (decision.action !== "apply") return;
  assert.equal(decision.catalog.scope.generation, 6);
  assert.equal(decision.catalog.scope.owner, "workspace-a");
  assert.equal(decision.catalog.refreshedAtUnixMs, 1_000);
  assert.deepEqual(decision.catalog.extraProjection, {
    source: "catalog-view",
  });
  assert.equal(decision.catalog.resources[0], saved);
});
