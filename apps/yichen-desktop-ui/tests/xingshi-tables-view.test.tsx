import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";

import {
  reviewConfirmationModel,
  reviewItems,
  XingshiTablesView,
} from "../src/components/xingshi/xingshi-tables-view.js";
import type { XingshiTableRuntimePort } from "../src/platform/xingshi-table-runtime.js";

const runtime: XingshiTableRuntimePort = {
  externalAccessStatus: async () => Promise.reject(new Error("not called during SSR")),
  pending: async () => Promise.reject(new Error("not called during SSR")),
  knowledge: async () => Promise.reject(new Error("not called during SSR")),
  reviewPlan: async () => Promise.reject(new Error("not called during SSR")),
  reviewConfirm: async () => Promise.reject(new Error("not called during SSR")),
};

test("XingShi tables keep knowledge review separate from resource management", () => {
  const html = renderToStaticMarkup(
    <XingshiTablesView workspaceId="workspace-local" runtime={runtime} />,
  );

  assert.match(html, /星识数据表/);
  assert.doesNotMatch(html, /资源索引/);
  assert.match(html, /待审核知识/);
  assert.match(html, /正式知识/);
  assert.match(html, /暂不能确认认知整理状态/);
  assert.match(html, /aria-label="刷新当前数据表"[^>]*disabled/);
});

test("knowledge review keeps only selected pending revisions and uses confirmation", () => {
  const items = reviewItems(
    {
      query_id: "pending-query-1",
      view_id: "xingshi.pending_knowledge",
      parent_id: null,
      revision: 7,
      page: {
        protocol_version: { major: 0, minor: 1 },
        items: [
          pendingRow(2, 4, "pending"),
          pendingRow(1, 3, "pending"),
          pendingRow(3, 5, "approved"),
        ],
        next_cursor: null,
      },
    },
    ["pending-1", "pending-2", "pending-3"],
    "approve",
  );
  assert.deepEqual(items, [
    { pending_id: 1, expected_revision: 3, action: "approve" },
    { pending_id: 2, expected_revision: 4, action: "approve" },
  ]);
  const model = reviewConfirmationModel({
    confirmation: {
      plan_id: "plan-1",
      plan_version: 1,
      target_type: "xingshi.knowledge_review",
      target_id: "review-1",
      expected_revision: null,
    },
    items,
    approved_count: 2,
    rejected_count: 0,
    created_at_unix_ms: 10,
    expires_at_unix_ms: 20,
  });
  assert.equal(model.risk, "consequential");
  assert.match(model.summary, /批准 2 项/);
});

function pendingRow(id: number, revision: number, status: string) {
  return {
    item_id: `pending-${id}`,
    parent_id: null,
    has_children: false,
    cells: [
      { field_id: "pending.id", value: id },
      { field_id: "pending.revision", value: revision },
      { field_id: "pending.review_status", value: status },
    ],
  };
}
