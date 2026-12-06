import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";

import type {
  CollectionQueryResult,
  CollectionViewDefinition,
} from "../../../.tmp/yichen-contracts/index.js";
import { createCollectionQuery } from "../src/tools/collection/collection-state.js";
import { CollectionViewTool } from "../src/tools/collection/collection-view.js";

test("table view renders one bounded page and explicit search controls", () => {
  const html = renderToStaticMarkup(
    <CollectionViewTool
      capabilities={{
        search: true,
        filter: true,
        sort: true,
        multiSelect: true,
      }}
      definition={definition("table")}
      onQuery={() => undefined}
      onSelectAllQuery={() => undefined}
      onSelectionChange={() => undefined}
      query={createCollectionQuery()}
      result={result(false, "page-02")}
      selectedItemIds={[]}
    />,
  );
  assert.match(html, /data-view-kind="table"/);
  assert.match(html, /<table/);
  assert.match(html, /搜索集合/);
  assert.match(html, /筛选字段/);
  assert.match(html, /排序字段/);
  assert.match(html, /全选筛选结果/);
  assert.match(html, /0 项已选/);
  assert.match(html, /加载更多/);
});

test("tree view exposes expand controls without preloading descendants", () => {
  const html = renderToStaticMarkup(
    <CollectionViewTool
      capabilities={{
        search: false,
        filter: false,
        sort: false,
        multiSelect: false,
      }}
      definition={definition("tree")}
      onQuery={() => undefined}
      onSelectionChange={() => undefined}
      query={createCollectionQuery()}
      result={result(true, null)}
      selectedItemIds={[]}
      treePages={{}}
    />,
  );
  assert.match(html, /data-view-kind="tree"/);
  assert.match(html, /aria-label="展开"/);
  assert.doesNotMatch(html, /child-item/);
});

function definition(kind: "list" | "table" | "tree"): CollectionViewDefinition {
  return {
    view_id: "resource.index",
    kind,
    fields: [
      {
        field_id: "resource.title",
        label: "标题",
        value_kind: "text",
        sortable: true,
        filterable: true,
        primary: true,
      },
    ],
    selectable: true,
    multi_select: true,
  };
}

function result(
  hasChildren: boolean,
  nextCursor: string | null,
): CollectionQueryResult {
  return {
    query_id: "query-01",
    view_id: "resource.index",
    parent_id: null,
    revision: 1,
    page: {
      protocol_version: { major: 0, minor: 1 },
      items: [
        {
          item_id: "item-01",
          parent_id: null,
          has_children: hasChildren,
          cells: [{ field_id: "resource.title", value: "示例资源" }],
        },
      ],
      next_cursor: nextCursor,
    },
  };
}
