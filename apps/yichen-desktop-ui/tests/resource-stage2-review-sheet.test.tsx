import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import type {
  ResourceIndexPipelineFieldContract,
  ResourceManagerStage2ReviewRecord,
  ResourceManagerStage2ReviewSheetRow,
  ResourceStage2InformationReviewField,
  ResourceStage2InformationReviewFieldDecision,
  ResourceStage2Session,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  CellEditor,
  ResourceStage2ReviewSheetView,
  resourceStage2SheetRedCellCount,
} from "../src/components/resources/resource-stage2-review-sheet-controller.js";

const SHA = "a".repeat(64);

function contract(
  fieldId: string,
  displayName: string,
  evidence: "none" | "required" = "none",
): ResourceIndexPipelineFieldContract {
  return {
    field_id: fieldId,
    display_name: displayName,
    explanation: `${displayName}说明`,
    filling_requirement: `填写${displayName}`,
    value_type: "text",
    cardinality: "single",
    minimum_values: fieldId === "tags" ? 1 : 0,
    maximum_values: 1,
    json_object_contract: null,
    scope: "resource_item",
    producer: "llm",
    unknown_policy: "allowed",
    evidence_requirement: evidence,
    index_projection: "searchable",
    quality_rules: [],
    activation_profiles: ["default"],
  };
}

function field(
  fieldId: string,
  displayName: string,
  value: string,
  sourceRefs: string[] = [],
): ResourceStage2InformationReviewField {
  return {
    field_id: fieldId,
    field_contract: contract(
      fieldId,
      displayName,
      sourceRefs.length > 0 ? "required" : "none",
    ),
    candidate_status: "present",
    candidate_values: [value],
    candidate_source_refs: sourceRefs,
    verification_status: "passed",
    verification_note: "已复查",
  };
}

function row(
  sessionId: number,
  entryId: string,
  packageName: string,
  itemId: string,
  fields: ResourceStage2InformationReviewField[],
): ResourceManagerStage2ReviewSheetRow {
  const pending = {
    pending_id: `pending-${sessionId}`,
    session_id: String(sessionId),
    state: "pending" as const,
    source: {
      record_id: `record-${sessionId}`,
      publication_revision: 1,
      data_revision: 1,
      index_revision: 1,
      stage_id: "resource.stage1.direct",
      schema_manifest_sha256: SHA,
    },
    classification_id: "resource.text",
    classification_explanation: "文本资源",
    output_manifest_sha256: SHA,
    pending_revision: 1,
    fields,
  };
  const review = {
    review_id: sessionId,
    session_id: sessionId,
    owner_id: "owner-1",
    state: "pending",
    pending,
    pending_revision: 1,
    draft: null,
    draft_revision: 0,
    publishing: null,
    receipt: null,
    closure: null,
  } as ResourceManagerStage2ReviewRecord;
  const session = {
    session_id: String(sessionId),
    owner_id: "owner-1",
    resource_id: sessionId,
    item_id: itemId,
    source: pending.source,
    source_schema_manifest_sha256: SHA,
    classification_catalog_version: 1,
    classification_id: "resource.text",
    pipeline_id: "stage2.text",
    pipeline_version: 1,
    output_schema_manifest_sha256: SHA,
    generation: 1,
    revision: 1,
    state: "ready_for_review",
    nodes: [],
  } as unknown as ResourceStage2Session;
  return {
    session_id: sessionId,
    resource_id: sessionId,
    entry_id: entryId,
    package_name: packageName,
    item_id: itemId,
    item_display_name: `项目 ${itemId}`,
    item_containing_group: null,
    review,
    session,
    sources: fields.flatMap((itemField) =>
      (itemField.candidate_source_refs ?? []).map((sourceRef) => ({
        field_id: itemField.field_id,
        source_ref: sourceRef,
        url: `https://example.com/${itemId}`,
        title: `${itemId} 来源`,
        error: null,
      })),
    ),
    system_errors: [],
  };
}

test("renders one continuous dynamic sheet with package row spans", () => {
  const rows = [
    row(1, "package-a", "资源包 A", "a-1", [
      field("encyclopedia", "百科", "百科正文", ["11"]),
      field("tags", "标签", "接口"),
    ]),
    row(2, "package-a", "资源包 A", "a-2", [field("tags", "标签", "文档")]),
    row(3, "package-b", "资源包 B", "b-1", [
      field("tags", "标签", "教程"),
      field("rating", "评价", "值得阅读"),
    ]),
  ];
  const html = renderToStaticMarkup(
    <ResourceStage2ReviewSheetView
      rows={rows}
      truncated={false}
      loading={false}
      busy={false}
      loadError=""
      cellErrors={{}}
      approvalErrors={{}}
      onReload={() => undefined}
      onSaveCell={async () => true}
      onApprove={() => undefined}
    />,
  );

  assert.match(html, /rowSpan="2"|rowspan="2"/u);
  assert.equal((html.match(/资源包 A/gu) ?? []).length, 1);
  assert.match(html, />百科</u);
  assert.match(html, />评价</u);
  assert.ok(html.indexOf(">百科<") < html.indexOf(">标签<"));
  assert.match(html, /data-approval-eligible="true"/u);
  assert.match(html, /title="内容有效；双击编辑"/u);
  assert.doesNotMatch(html, />11</u);
  assert.equal(resourceStage2SheetRedCellCount(rows, false), 0);
});

test("missing source projection is a concrete red field", () => {
  const broken = row(4, "package-c", "资源包 C", "c-1", [
    field("tags", "标签", "资料"),
    field("comment", "评论", "完整评论", ["44"]),
  ]);
  broken.sources = [
    {
      field_id: "comment",
      source_ref: "44",
      url: null,
      title: null,
      error: "来源记录缺失，无法核对真实网址。",
    },
  ];

  assert.equal(resourceStage2SheetRedCellCount([broken], false), 1);
  const html = renderToStaticMarkup(
    <ResourceStage2ReviewSheetView
      rows={[broken]}
      truncated={false}
      loading={false}
      busy={false}
      loadError=""
      cellErrors={{}}
      approvalErrors={{}}
      onReload={() => undefined}
      onSaveCell={async () => true}
      onApprove={() => undefined}
    />,
  );
  assert.equal((html.match(/data-has-red="true"/gu) ?? []).length, 2);
});

test("replacement cell editor shows editable real URL and title", () => {
  const reviewRow = row(5, "package-d", "资源包 D", "d-1", [
    field("comment", "评论", "候选评论", ["55"]),
  ]);
  const reviewField = reviewRow.review?.pending.fields[0];
  assert.ok(reviewField);
  const decision = {
    field_id: "comment",
    decision: "replace",
    replacement_values: ["人工替换评论"],
    replacement_source_refs: ["55"],
    reason: "人工复核",
  } as ResourceStage2InformationReviewFieldDecision;
  const html = renderToStaticMarkup(
    <CellEditor
      target={{
        row: reviewRow,
        field: reviewField,
        decision,
        sources: [
          {
            url: "https://example.com/full-review",
            title: "完整评论原文",
          },
        ],
      }}
      busy={false}
      onClose={() => undefined}
      onSave={async () => true}
    />,
  );

  assert.match(html, /value="https:\/\/example\.com\/full-review"/u);
  assert.match(html, /value="完整评论原文"/u);
  assert.match(html, /href="https:\/\/example\.com\/full-review"/u);
  assert.doesNotMatch(html, />55</u);
});

test("JSON object fields use named property controls and record actions", () => {
  const objectField = field("reviews", "评论", "", []);
  objectField.field_contract = {
    ...objectField.field_contract,
    value_type: "json_object",
    cardinality: "multiple",
    maximum_values: 8,
    json_object_contract: {
      allow_additional_properties: false,
      properties: [
        {
          property_id: "title",
          display_name: "评论标题",
          explanation: "标题",
          filling_requirement: "填写标题",
          value_type: "text",
          cardinality: "single",
          minimum_values: 1,
          maximum_values: 1,
        },
        {
          property_id: "full_text",
          display_name: "评论全文",
          explanation: "完整引用",
          filling_requirement: "填写全文",
          value_type: "long_text",
          cardinality: "single",
          minimum_values: 1,
          maximum_values: 1,
        },
        {
          property_id: "url",
          display_name: "原文网址",
          explanation: "来源网址",
          filling_requirement: "填写网址",
          value_type: "url",
          cardinality: "single",
          minimum_values: 1,
          maximum_values: 1,
        },
      ],
    },
  };
  const reviewRow = row(6, "package-e", "资源包 E", "e-1", [objectField]);
  const decision = {
    field_id: "reviews",
    decision: "replace",
    replacement_values: [
      {
        title: "长评",
        full_text: "完整评论正文",
        url: "https://example.com/review",
      },
    ],
    replacement_source_refs: [],
    reason: "",
  } as ResourceStage2InformationReviewFieldDecision;
  const html = renderToStaticMarkup(
    <CellEditor
      target={{ row: reviewRow, field: objectField, decision, sources: [] }}
      busy={false}
      onClose={() => undefined}
      onSave={async () => true}
    />,
  );

  assert.match(html, /aria-label="评论标题 第 1 条"/u);
  assert.match(html, /aria-label="评论全文 第 1 条"/u);
  assert.match(html, /aria-label="原文网址 第 1 条"/u);
  assert.match(html, />添加记录</u);
  assert.match(html, /aria-label="删除记录 1"/u);
  assert.doesNotMatch(html, /JSON|粘贴 JSON/u);
});

test("publishing failures stay visible but do not block retry approval", () => {
  const publishing = row(7, "package-f", "资源包 F", "f-1", [
    field("tags", "标签", "可重试"),
  ]);
  assert.ok(publishing.review);
  publishing.review.state = "publishing";
  const html = renderToStaticMarkup(
    <ResourceStage2ReviewSheetView
      rows={[publishing]}
      truncated={false}
      loading={false}
      busy={false}
      loadError=""
      cellErrors={{}}
      approvalErrors={{ "7": "上次写入失败，当前行仍保留。" }}
      onReload={() => undefined}
      onSaveCell={async () => true}
      onApprove={() => undefined}
    />,
  );

  assert.equal(resourceStage2SheetRedCellCount([publishing], false), 0);
  assert.match(html, /data-approval-eligible="true"/u);
  assert.match(html, /上次写入失败，当前行仍保留/u);
  assert.match(html, /data-review-cell-tone="uncertain"/u);
});

test("sheet reuses Stage 1 tones and keeps all identity columns fixed", () => {
  const css = readFileSync(
    "apps/yichen-desktop-ui/src/components/resources/resource-stage2-review-sheet-controller.css",
    "utf8",
  );
  assert.match(
    css,
    /data-review-cell-tone="blocked"[\s\S]*#fff0f2[\s\S]*#ed4658/u,
  );
  assert.match(
    css,
    /data-review-cell-tone="uncertain"[\s\S]*#fff7d3[\s\S]*#e7b533/u,
  );
  assert.match(
    css,
    /data-review-cell-tone="optional"[\s\S]*#e9f5ff[\s\S]*#58a9e2/u,
  );
  assert.match(
    css,
    /stage2-sheet-item[\s\S]*position: sticky[\s\S]*left: var\(--stage2-package-column-width\)/u,
  );
  assert.match(
    css,
    /stage2-sheet-system-cell[\s\S]*position: sticky[\s\S]*left:\s*calc\(\s*var\(--stage2-package-column-width\)\s*\+\s*var\(--stage2-item-column-width\)\s*\)/u,
  );
});

test("approval refreshes the typed pending gate before reloading the sheet", () => {
  const source = readFileSync(
    "apps/yichen-desktop-ui/src/components/resources/resource-stage2-review-sheet-controller.tsx",
    "utf8",
  );
  const approveStart = source.indexOf("const approve = useCallback");
  const mutationRefresh = source.indexOf("await onMutation?.();", approveStart);
  const sheetReload = source.indexOf(
    "await runtime.loadStage2ReviewSheet();",
    mutationRefresh,
  );

  assert.ok(approveStart >= 0);
  assert.ok(mutationRefresh > approveStart);
  assert.ok(sheetReload > mutationRefresh);
});
