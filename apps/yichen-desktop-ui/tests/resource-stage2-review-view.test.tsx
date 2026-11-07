import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import type {
  ResourceIndexPipelineFieldContract,
  ResourceReviewDetail,
  ResourceReviewHeader,
  ResourceStage2InformationReviewDraft,
  ResourceStage2InformationReviewField,
  ResourceStage2InformationReviewFieldDecision,
  ResourceStage2InformationReviewPending,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  type ResourceStage2JsonValue,
  type ResourceStage2ReviewDetail,
  ResourceStage2ReviewView,
  resourceStage2ReviewCellTone,
  resourceStage2ReviewRedCellCount,
  resourceStage2ReviewToggleReplacementSourceRef,
  resourceStage2ReviewValueFromText,
  resourceStage2ReviewValuesText,
  resourceStage2ReviewWorkingDraft,
  validateResourceStage2ReviewDetail,
  validateResourceStage2ReviewIssues,
} from "../src/components/resources/resource-stage2-review-view.js";

const SHA = "a".repeat(64);

function reviewDecision(
  decision: Readonly<{
    field_id: string;
    decision: ResourceStage2InformationReviewFieldDecision["decision"];
    replacement_values: unknown[];
    reason: string;
  }>,
  replacementSourceRefs: readonly string[] = [],
): ResourceStage2InformationReviewFieldDecision {
  return {
    ...decision,
    replacement_source_refs: [...replacementSourceRefs],
  } as ResourceStage2InformationReviewFieldDecision;
}

function fieldContract(
  overrides: Partial<ResourceIndexPipelineFieldContract> = {},
): ResourceIndexPipelineFieldContract {
  return {
    field_id: "short_review",
    display_name: "短评",
    explanation: "对资源价值的简短判断。",
    filling_requirement: "一句话写清资源价值。",
    value_type: "text",
    cardinality: "single",
    minimum_values: 1,
    maximum_values: 1,
    json_object_contract: null,
    scope: "resource_item",
    producer: "llm",
    unknown_policy: "allowed",
    evidence_requirement: "required",
    index_projection: "searchable",
    quality_rules: ["不得复述文件名"],
    activation_profiles: ["default"],
    ...overrides,
  };
}

function reviewField(
  overrides: Partial<ResourceStage2InformationReviewField> = {},
): ResourceStage2InformationReviewField {
  const field = fieldContract();
  return {
    field_id: field.field_id,
    field_contract: field,
    candidate_status: "present",
    candidate_values: ["包含完整接口说明。"],
    candidate_source_refs: ["artifact://stage1/fact/4"],
    verification_status: "passed",
    verification_note: "字段和值均符合要求。",
    ...overrides,
  };
}

function pending(
  overrides: Partial<ResourceStage2InformationReviewPending> = {},
): ResourceStage2InformationReviewPending {
  return {
    pending_id: "pending_12",
    session_id: "12",
    state: "pending",
    source: {
      record_id: "stage1-record-4",
      publication_revision: 2,
      data_revision: 2,
      index_revision: 2,
      stage_id: "resource.stage1.direct",
      schema_manifest_sha256: SHA,
    },
    classification_id: "resource.text",
    classification_explanation: "文本：以文字内容为主体的资源。",
    output_manifest_sha256: SHA,
    pending_revision: 7,
    fields: [reviewField()],
    ...overrides,
  };
}

function header(
  overrides: Partial<ResourceReviewHeader> = {},
): ResourceReviewHeader {
  return {
    review_id: "review-12",
    owner_id: "owner-1",
    resource_id: 4,
    item_id: "item-8",
    stage: "stage2",
    payload_kind: "stage2_information",
    payload_ref: "12",
    generation: 1,
    classification_id: "resource.text",
    pipeline_id: "resource.stage2.pipeline.text",
    source_fence_sha256: SHA,
    candidate_sha256: SHA,
    state: "pending",
    revision: 5,
    pending_revision: 7,
    draft_revision: 3,
    decision_revision: 0,
    publication_revision: 0,
    claimed_by: "reviewer-1",
    claim_expires_at_unix_ms: 1_800_000_000_000,
    anomaly_flags: [],
    created_at_unix_ms: 1_700_000_000_000,
    updated_at_unix_ms: 1_700_000_000_500,
    ...overrides,
  };
}

function detail(
  overrides: Readonly<{
    header?: Partial<ResourceReviewHeader>;
    pending?: Partial<ResourceStage2InformationReviewPending>;
    draft?: ResourceStage2InformationReviewDraft | null;
  }> = {},
): ResourceStage2ReviewDetail {
  return {
    header: header(overrides.header),
    payload: {
      kind: "stage2_information",
      payload: {
        pending: pending(overrides.pending),
        draft:
          overrides.draft === undefined
            ? {
                pending_id: "pending_12",
                expected_pending_revision: 7,
                draft_revision: 3,
                classification_id: "resource.text",
                classification_explanation: "文本：以文字内容为主体的资源。",
                field_decisions: [
                  reviewDecision({
                    field_id: "short_review",
                    decision: "accept_candidate",
                    replacement_values: [],
                    reason: "",
                  }),
                ],
              }
            : overrides.draft,
      },
    },
  };
}

test("keeps typed candidate values separate and parses editor input strictly", () => {
  const values = ["接口", "工作台"] as const;
  assert.equal(resourceStage2ReviewValuesText(values), "接口\n工作台");
  assert.equal(resourceStage2ReviewValueFromText("4", "integer"), 4);
  assert.equal(resourceStage2ReviewValueFromText("4x", "integer"), "4x");
  assert.equal(resourceStage2ReviewValueFromText("4.5", "decimal"), 4.5);
  assert.equal(resourceStage2ReviewValueFromText("yes", "boolean"), "yes");
  assert.deepEqual(
    resourceStage2ReviewValueFromText('{"score":8}', "json_object"),
    { score: 8 },
  );
});

test("builds the next CAS draft only from generated pending and saved contracts", () => {
  const review = detail();
  const working = resourceStage2ReviewWorkingDraft(review);
  assert.equal(working.pending_id, review.payload.payload.pending.pending_id);
  assert.equal(
    working.expected_pending_revision,
    review.header.pending_revision,
  );
  assert.equal(working.draft_revision, review.header.draft_revision + 1);
  assert.equal(working.field_decisions[0]?.decision, "accept_candidate");
  assert.deepEqual(
    (
      working
        .field_decisions[0] as ResourceStage2InformationReviewFieldDecision & {
        replacement_source_refs?: string[];
      }
    )?.replacement_source_refs,
    [],
  );

  const firstDraft = resourceStage2ReviewWorkingDraft(
    detail({
      header: { draft_revision: 0 },
      draft: null,
      pending: {
        fields: [
          reviewField({
            candidate_status: "unknown",
            candidate_values: [],
          }),
        ],
      },
    }),
  );
  assert.equal(firstDraft.draft_revision, 1);
  assert.equal(firstDraft.field_decisions[0]?.decision, "accept_unknown");
});

function replacementReview(
  valueType: ResourceIndexPipelineFieldContract["value_type"],
  value: ResourceStage2JsonValue,
  contractOverrides: Partial<ResourceIndexPipelineFieldContract> = {},
) {
  const field = reviewField({
    field_contract: fieldContract({
      value_type: valueType,
      evidence_requirement: "optional",
      ...contractOverrides,
    }),
    candidate_values: [value],
  });
  const review = detail({ pending: { fields: [field] } });
  const draft = resourceStage2ReviewWorkingDraft(review);
  draft.field_decisions = [
    reviewDecision({
      field_id: field.field_id,
      decision: "replace",
      replacement_values: [value],
      reason: "人工修正。",
    }),
  ];
  return { review, draft };
}

test("validates typed replacements and nested JSON against generated field contracts", () => {
  const invalidCases = [
    replacementReview("integer", "12x"),
    replacementReview("decimal", Number.POSITIVE_INFINITY),
    replacementReview("boolean", "true"),
    replacementReview("url", "ftp://example.test/file"),
    replacementReview("date", "2026-02-30"),
    replacementReview("json_object", []),
  ];
  for (const { review, draft } of invalidCases) {
    assert.ok(validateResourceStage2ReviewDetail(review, draft).length > 0);
  }

  const invalidProperty = replacementReview(
    "json_object",
    { score: "8" },
    {
      json_object_contract: {
        allow_additional_properties: false,
        properties: [
          {
            property_id: "score",
            display_name: "分数",
            explanation: "整数分数。",
            filling_requirement: "填写整数。",
            value_type: "integer",
            cardinality: "single",
            minimum_values: 1,
            maximum_values: 1,
          },
        ],
      },
    },
  );
  assert.ok(
    validateResourceStage2ReviewDetail(
      invalidProperty.review,
      invalidProperty.draft,
    ).some((error) => error.includes("score")),
  );
});

test("does not turn legacy verification notes or reasons into approval gates", () => {
  const review = detail({
    pending: {
      fields: [reviewField({ verification_status: "needs_modification" })],
    },
  });
  const draft = resourceStage2ReviewWorkingDraft(review);
  assert.deepEqual(validateResourceStage2ReviewDetail(review, draft), []);
  assert.equal(resourceStage2ReviewRedCellCount(review, draft), 0);

  const html = renderToStaticMarkup(
    <ResourceStage2ReviewView
      detail={review}
      draft={draft}
      draftDirty={false}
      onApprove={() => undefined}
    />,
  );
  assert.match(html, /data-red-cell-count="0"/);
  assert.match(html, /data-review-cell-tone="trusted"/);
  assert.match(html, /data-approval-eligible="true"/);
  assert.doesNotMatch(html, /必须说明处理理由|verification_note/);
});

test("attributes a missing required value to its wide-table cell", () => {
  const pageCount = reviewField({
    field_id: "page_count",
    field_contract: fieldContract({
      field_id: "page_count",
      display_name: "页数",
      value_type: "integer",
      evidence_requirement: "optional",
    }),
    candidate_status: "missing",
    candidate_values: [],
    candidate_source_refs: [],
    verification_note: "等待人工填写。",
  });
  const review = detail({
    pending: { fields: [reviewField(), pageCount] },
  });
  const draft = resourceStage2ReviewWorkingDraft(review);
  const issues = validateResourceStage2ReviewIssues(review, draft);

  assert.ok(
    issues.some(
      (issue) => issue.fieldId === "page_count" && issue.control === "value",
    ),
  );
  assert.ok(
    issues.every(
      (issue) =>
        issue.code.startsWith("review.") || issue.fieldId !== undefined,
    ),
  );

  const html = renderToStaticMarkup(
    <ResourceStage2ReviewView
      detail={review}
      draft={draft}
      draftDirty={false}
      packageName="研究资料包"
      itemDisplayName="精神分析导论"
      itemContainingGroup="图书"
      onDraftChange={() => undefined}
      onApprove={() => undefined}
    />,
  );
  assert.match(html, /data-review-health="needs-input"/);
  assert.match(html, /data-red-cell-count="1"/);
  assert.match(html, /<th scope="col">资源包<\/th>/);
  assert.match(html, /<th scope="col">资源项<\/th>/);
  assert.match(html, /研究资料包/);
  assert.match(html, /精神分析导论/);
  assert.match(html, /图书/);
  assert.match(
    html,
    /<td[^>]*data-field-id="page_count"[^>]*data-review-cell-tone="blocked"/,
  );
  assert.match(
    html,
    /<td[^>]*data-field-id="short_review"[^>]*data-review-cell-tone="trusted"/,
  );
  assert.match(html, /<span class="stage2-review-cell-state">待处理<\/span>/);
  assert.match(html, /<pre>空<\/pre>/);
  assert.match(html, /data-approval-eligible="false"/);
});

test("maps the four review states to blocked, trusted, uncertain and optional cells", () => {
  const tags = reviewField({
    field_id: "tags",
    field_contract: fieldContract({
      field_id: "tags",
      display_name: "标签",
      minimum_values: 0,
      evidence_requirement: "none",
    }),
    candidate_status: "missing",
    candidate_values: [],
    candidate_source_refs: [],
  });
  const unknown = reviewField({
    field_id: "publication_status",
    field_contract: fieldContract({
      field_id: "publication_status",
      display_name: "出版状态",
      minimum_values: 0,
      evidence_requirement: "optional",
    }),
    candidate_status: "unknown",
    candidate_values: [],
    candidate_source_refs: [],
  });
  const optional = reviewField({
    field_id: "optional_note",
    field_contract: fieldContract({
      field_id: "optional_note",
      display_name: "可选备注",
      minimum_values: 0,
      evidence_requirement: "optional",
    }),
    candidate_status: "not_applicable",
    candidate_values: [],
    candidate_source_refs: [],
  });
  const review = detail({
    pending: {
      fields: [tags, reviewField(), unknown, optional],
    },
  });
  const draft = resourceStage2ReviewWorkingDraft(review);
  const issues = validateResourceStage2ReviewIssues(review, draft);
  const decisions = new Map(
    draft.field_decisions.map((decision) => [decision.field_id, decision]),
  );
  const tones = review.payload.payload.pending.fields.map((field) => {
    const decision = decisions.get(field.field_id);
    assert.ok(decision);
    return resourceStage2ReviewCellTone(field, decision, issues);
  });
  assert.deepEqual(tones, ["blocked", "trusted", "uncertain", "optional"]);
  assert.equal(resourceStage2ReviewRedCellCount(review, draft), 1);

  const html = renderToStaticMarkup(
    <ResourceStage2ReviewView
      detail={review}
      draft={draft}
      draftDirty={false}
      onDraftChange={() => undefined}
      onApprove={() => undefined}
    />,
  );
  for (const tone of ["blocked", "trusted", "uncertain", "optional"]) {
    assert.match(html, new RegExp(`data-review-cell-tone="${tone}"`));
  }
  assert.match(html, /待处理/);
  assert.match(html, /确定/);
  assert.match(html, /不确定/);
  assert.match(html, /暂无/);
  assert.match(html, /data-red-cell-count="1"/);
  assert.doesNotMatch(html, /必须说明处理理由|verification_note/);
});

test("does not reuse candidate evidence for a human replacement", () => {
  const review = detail();
  const draft = resourceStage2ReviewWorkingDraft(review);
  const firstDecision = draft.field_decisions[0];
  assert.ok(firstDecision);
  draft.field_decisions[0] = reviewDecision({
    ...firstDecision,
    decision: "replace",
    replacement_values: ["人工替换内容"],
    reason: "人工修正。",
  });
  assert.ok(
    validateResourceStage2ReviewDetail(review, draft).some((error) =>
      error.includes("缺少必需凭证"),
    ),
  );
});

test("replacement evidence selection is explicit, stable and reversible", () => {
  const initial = reviewDecision({
    field_id: "short_review",
    decision: "replace",
    replacement_values: ["人工替换内容"],
    reason: "人工修正。",
  });
  const selected = resourceStage2ReviewToggleReplacementSourceRef(
    initial,
    "artifact://stage2/evidence/2",
    true,
  );
  const withBoth = resourceStage2ReviewToggleReplacementSourceRef(
    selected,
    "artifact://stage2/evidence/1",
    true,
  ) as ResourceStage2InformationReviewFieldDecision & {
    replacement_source_refs: string[];
  };
  assert.deepEqual(withBoth.replacement_source_refs, [
    "artifact://stage2/evidence/1",
    "artifact://stage2/evidence/2",
  ]);

  const removed = resourceStage2ReviewToggleReplacementSourceRef(
    withBoth,
    "artifact://stage2/evidence/2",
    false,
  ) as ResourceStage2InformationReviewFieldDecision & {
    replacement_source_refs: string[];
  };
  assert.deepEqual(removed.replacement_source_refs, [
    "artifact://stage2/evidence/1",
  ]);
});

test("renders one wide review row with field values, sources and approval", () => {
  const review = detail();
  const html = renderToStaticMarkup(
    <ResourceStage2ReviewView
      detail={review}
      draft={resourceStage2ReviewWorkingDraft(review)}
      draftDirty={false}
      onDraftChange={() => undefined}
      onOpenSourceRef={() => undefined}
      onApprove={() => undefined}
    />,
  );
  assert.match(html, /信息索引审核/);
  assert.match(html, /class="stage2-review-sheet"/);
  assert.match(html, /<th scope="col">资源包<\/th>/);
  assert.match(html, /<th scope="col">资源项<\/th>/);
  assert.match(html, /<th scope="col"[^>]*>短评<\/th>/);
  assert.match(
    html,
    /<td[^>]*data-field-id="short_review"[^>]*data-review-cell-tone="trusted"/,
  );
  assert.match(html, /包含完整接口说明/);
  assert.match(html, /artifact:\/\/stage1\/fact\/4/);
  assert.match(html, /来源 1/);
  assert.match(html, /data-red-cell-count="0"/);
  assert.match(html, /data-approval-eligible="true"/);
  assert.match(html, />批准<\/button>/);
  assert.doesNotMatch(
    html,
    /采用候选|接受未知|待审核修订|草稿修订|resource\.stage2\.pipeline/,
  );
});

test("keeps multiple accepted values together in one wide-table cell", () => {
  const field = reviewField({
    field_id: "long_notes",
    field_contract: fieldContract({
      field_id: "long_notes",
      display_name: "长评",
      value_type: "long_text",
      cardinality: "multiple",
      minimum_values: 0,
      maximum_values: 64,
      evidence_requirement: "optional",
    }),
    candidate_values: ["第一项", "第二项"],
  });
  const review = detail({ pending: { fields: [field] } });
  const draft = resourceStage2ReviewWorkingDraft(review);
  draft.field_decisions = [
    reviewDecision({
      field_id: "long_notes",
      decision: "replace",
      replacement_values: ["第一项", "第二项"],
      reason: "保留两个独立值。",
    }),
  ];
  const html = renderToStaticMarkup(
    <ResourceStage2ReviewView
      detail={review}
      draft={draft}
      draftDirty={false}
      onDraftChange={() => undefined}
    />,
  );
  assert.match(
    html,
    /<td[^>]*data-field-id="long_notes"[^>]*data-review-cell-tone="trusted"/,
  );
  assert.match(html, /<pre>第一项\n第二项<\/pre>/);
  assert.match(html, /data-red-cell-count="0"/);
  assert.doesNotMatch(html, /data-value-index=|长评第 1 个值|删除长评/);
});

test("uses redCount as the only business approval gate", () => {
  const clean = detail();
  const cleanHtml = renderToStaticMarkup(
    <ResourceStage2ReviewView
      detail={clean}
      draft={resourceStage2ReviewWorkingDraft(clean)}
      draftDirty={false}
      onApprove={() => undefined}
    />,
  );
  const cleanPublish = cleanHtml.match(
    /<button[^>]*class="stage2-review-publish"[^>]*>/,
  )?.[0];
  assert.ok(cleanPublish);
  assert.doesNotMatch(cleanPublish, /disabled/);
  assert.match(cleanPublish, /data-approval-eligible="true"/);

  const dirtyHtml = renderToStaticMarkup(
    <ResourceStage2ReviewView
      detail={clean}
      draft={resourceStage2ReviewWorkingDraft(clean)}
      draftDirty
      onApprove={() => undefined}
    />,
  );
  assert.match(dirtyHtml, /正在保存单格修改/);
  assert.match(dirtyHtml, /data-red-cell-count="0"/);
  assert.match(dirtyHtml, /data-approval-eligible="true"/);
  assert.doesNotMatch(
    dirtyHtml.match(/<button[^>]*class="stage2-review-publish"[^>]*>/)?.[0] ??
      "",
    /disabled/,
  );
  assert.doesNotMatch(dirtyHtml, /立即保存|保存草稿/);

  const missingTags = reviewField({
    field_id: "tags",
    field_contract: fieldContract({
      field_id: "tags",
      display_name: "标签",
      minimum_values: 1,
      evidence_requirement: "none",
    }),
    candidate_status: "missing",
    candidate_values: [],
    candidate_source_refs: [],
  });
  const blocked = detail({ pending: { fields: [missingTags] } });
  const blockedDraft = resourceStage2ReviewWorkingDraft(blocked);
  assert.equal(resourceStage2ReviewRedCellCount(blocked, blockedDraft), 1);
  const blockedHtml = renderToStaticMarkup(
    <ResourceStage2ReviewView
      detail={blocked}
      draft={blockedDraft}
      draftDirty={false}
      onApprove={() => undefined}
    />,
  );
  assert.match(blockedHtml, /data-red-cell-count="1"/);
  assert.match(blockedHtml, /data-review-cell-tone="blocked"/);
  assert.match(blockedHtml, /data-approval-eligible="false"/);
  assert.match(
    blockedHtml.match(/<button[^>]*class="stage2-review-publish"[^>]*>/)?.[0] ??
      "",
    /disabled/,
  );
});

test("projects stale, integrity and load failures into the red system cell", () => {
  for (const state of ["stale", "integrity_blocked"] as const) {
    const review = detail({ header: { state } });
    const draft = resourceStage2ReviewWorkingDraft(review);
    assert.equal(resourceStage2ReviewRedCellCount(review, draft), 1);

    const html = renderToStaticMarkup(
      <ResourceStage2ReviewView
        detail={review}
        draft={draft}
        draftDirty={false}
        onApprove={() => undefined}
      />,
    );
    assert.match(html, /data-red-cell-count="1"/);
    assert.match(
      html,
      /<td[^>]*data-field-id="__system__"[^>]*data-review-cell-tone="blocked"/,
    );
    assert.match(html, /data-approval-eligible="false"/);
  }

  const review = detail();
  const draft = resourceStage2ReviewWorkingDraft(review);
  assert.equal(
    resourceStage2ReviewRedCellCount(review, draft, "审核详情读取失败"),
    1,
  );
  const html = renderToStaticMarkup(
    <ResourceStage2ReviewView
      detail={review}
      draft={draft}
      draftDirty={false}
      loadError="审核详情读取失败"
      onApprove={() => undefined}
    />,
  );
  assert.match(html, /审核详情读取失败/);
  assert.match(html, /data-red-cell-count="1"/);
  assert.match(
    html,
    /<td[^>]*data-field-id="__system__"[^>]*data-review-cell-tone="blocked"/,
  );
  assert.match(html, /data-approval-eligible="false"/);
});

test("a concurrency lock stays read-only without exposing claim terminology", () => {
  const review = detail();
  const html = renderToStaticMarkup(
    <ResourceStage2ReviewView
      detail={review}
      draft={resourceStage2ReviewWorkingDraft(review)}
      draftDirty={false}
      editLockedReason="当前审核记录正在处理中，请稍后刷新。"
      onApprove={() => undefined}
    />,
  );
  assert.match(html, /审核操作已锁定/);
  assert.match(html, /当前审核记录正在处理中/);
  assert.doesNotMatch(html, /领取|对账|保存草稿|verification/);
  assert.match(
    html.match(/<button[^>]*class="stage2-review-publish"[^>]*>/)?.[0] ?? "",
    /disabled/,
  );
});

test("rejects a Stage3 payload instead of interpreting it as Stage2", () => {
  const wrong: ResourceReviewDetail = {
    header: header({ stage: "stage3", payload_kind: "stage3_corpus" }),
    payload: {
      kind: "stage3_corpus",
      payload: {
        pending: {
          pending_id: "pending-3",
          candidate_id: "candidate-3",
          candidate_manifest_sha256: SHA,
          owner_id: "owner-1",
          resource_id: 4,
          subject: { kind: "resource" },
          generation: 1,
          content_scope: { kind: "whole_file" },
          source_fence_sha256: SHA,
          summary: "测试候选。",
          artifact_ids: ["artifact-3"],
          node_count: 3,
          retrieval_node_count: 2,
          created_at_unix_ms: 1_700_000_000_000,
        },
        candidate: {
          candidate_id: "candidate-3",
          session_id: "session-3",
          generation: 1,
          source_fence_sha256: SHA,
          manifest_sha256: SHA,
          state: "ready_for_review",
          artifact_ids: ["artifact-3"],
          node_count: 3,
          retrieval_node_count: 2,
          gates: [],
          unresolved_effect_count: 0,
          created_at_unix_ms: 1_700_000_000_000,
        },
        draft: null,
      },
    },
  };
  const html = renderToStaticMarkup(
    <ResourceStage2ReviewView detail={wrong} />,
  );
  assert.match(html, /审核载荷类型不匹配/);
});
