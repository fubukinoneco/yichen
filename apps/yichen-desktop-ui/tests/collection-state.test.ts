import assert from "node:assert/strict";
import test from "node:test";

import type { CollectionQueryResult } from "../../../.tmp/yichen-contracts/index.js";
import {
  appendCollectionPage,
  changeCollectionQuery,
  createCollectionQuery,
  queryNextPage,
  queryTreeChildren,
} from "../src/tools/collection/collection-state.js";

test("query changes reset the cursor instead of mixing snapshots", () => {
  const query = createCollectionQuery(40);
  const next = queryNextPage(query, "page-02");
  assert.ok(next !== null);
  const changed = changeCollectionQuery(next, { search: "  history  " });
  assert.equal(changed.search, "history");
  assert.equal(changed.page.cursor, null);
  assert.equal(changed.page.limit, 40);
});

test("tree children use an explicit parent and an independent cursor", () => {
  const query = queryTreeChildren(
    createCollectionQuery(),
    "folder-01",
    "child-02",
  );
  assert.equal(query.parent_id, "folder-01");
  assert.equal(query.page.cursor, "child-02");
});

test("page append preserves backend order and rejects mixed snapshots", () => {
  const current = result(["item-z"], "next-01");
  const incoming = result(["item-a"], null);
  const appended = appendCollectionPage(current, incoming);
  assert.deepEqual(
    appended.page.items.map((item) => item.item_id),
    ["item-z", "item-a"],
  );
  assert.equal(appended.page.next_cursor, null);

  assert.throws(() =>
    appendCollectionPage(current, { ...incoming, revision: 2 }),
  );
});

function result(
  itemIds: ReadonlyArray<string>,
  nextCursor: string | null,
): CollectionQueryResult {
  return {
    query_id: "query-01",
    view_id: "resource.index",
    parent_id: null,
    revision: 1,
    page: {
      protocol_version: { major: 0, minor: 1 },
      items: itemIds.map((itemId) => ({
        item_id: itemId,
        parent_id: null,
        has_children: false,
        cells: [],
      })),
      next_cursor: nextCursor,
    },
  };
}
