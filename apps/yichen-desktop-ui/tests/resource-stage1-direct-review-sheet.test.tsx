import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";

import {
  ResourceIndexReviewPage,
  resourceStage1DirectDraftFromReviews,
  resourceStage1DirectReviewFieldColumns,
  resourceStage1DirectReviewRowFieldContract,
  resourceStage1DirectSaveDecisions,
  resourceStage1ReviewCellLabel,
} from "../src/components/resources/resource-manager-view.js";

function fieldContract(
  fieldId: string,
  displayName: string,
  overrides: Readonly<Record<string, unknown>> = {},
) {
  return {
    field_id: fieldId,
    display_name: displayName,
    explanation: `${displayName} 的说明`,
    filling_requirement: `${displayName} 的填写要求`,
    value_type: "text",
    cardinality: "single",
    minimum_values: 1,
    maximum_values: 1,
    json_object_contract: null,
    scope: "item",
    producer: "llm",
    unknown_policy: "allowed",
    evidence_requirement: "required",
    quality_rules: [],
    activation_profiles: [],
    ...overrides,
  };
}

function reviewProjection(
  id: string,
  contracts: readonly ReturnType<typeof fieldContract>[],
  fields: readonly Readonly<Record<string, unknown>>[],
) {
  return {
    schema_id: "yichen.resource.stage1.review_projection",
    schema_version: 1,
    session_id: `session-${id}`,
    generation: 1,
    source_draft_revision: 1,
    review_atomicity: "per_item_with_group_summary_after_all_complete",
    frozen_schema: {
      scheme_revision: 1,
      classification_catalog_generation: 1,
      field_catalog_sha256: "a".repeat(64),
      classification_catalog_sha256: "b".repeat(64),
      field_contracts: contracts,
      classification_definitions: [
        {
          classification_id: "resource.article",
          display_name: "文章",
          explanation: "文字资源",
        },
      ],
    },
    units: [
      {
        boundary: {
          candidate_id: `candidate-${id}`,
          parent_candidate_id: `package-${id}`,
          mechanical_label: `资源项 ${id}`,
          containing_group: null,
        },
        fact: {
          target: {
            target_id: `target-${id}`,
            source_draft_revision: 1,
            target_kind: "item",
            identity_state: "confirmed",
            identity_candidate: { standard_name: `资源项 ${id}` },
            identity_verification_candidate: null,
            classification_state: "known",
            classification_id: "resource.article",
            classification_verification_id: null,
          },
          fields,
        },
        review_binding: {
          entry_id: `entry-${id}`,
          unit_id: `unit-${id}`,
          payload_sha256: "c".repeat(64),
          automatic_payload_sha256: "d".repeat(64),
          operator_revision: 1,
        },
      },
    ],
  };
}

const textShared = fieldContract("fact.shared", "文本字段");
const objectShared = fieldContract("fact.shared", "对象字段", {
  value_type: "json_object",
  json_object_contract: {
    allow_additional_properties: false,
    properties: [
      {
        property_id: "score",
        display_name: "分数",
        explanation: "整数分数",
        filling_requirement: "填写整数",
        value_type: "integer",
        cardinality: "single",
        minimum_values: 1,
        maximum_values: 1,
      },
    ],
  },
});
const onlySecond = fieldContract("fact.only_second", "第二行专用字段");

test("direct Stage 1 sheet unions columns but keeps each row frozen contract", () => {
  const first = reviewProjection(
    "first",
    [textShared],
    [
      {
        field_id: "fact.shared",
        research_state: "known",
        candidate_value: "plain text",
        candidate_sources: [],
        verified_value: null,
      },
    ],
  );
  const second = reviewProjection(
    "second",
    [objectShared, onlySecond],
    [
      {
        field_id: "fact.shared",
        research_state: "known",
        candidate_value: { score: 8 },
        candidate_sources: [],
        verified_value: null,
      },
      {
        field_id: "fact.only_second",
        research_state: "known",
        candidate_value: "only here",
        candidate_sources: [],
        verified_value: null,
      },
    ],
  );
  const reviews = [first, second] as never;
  const columns = resourceStage1DirectReviewFieldColumns(reviews);

  assert.deepEqual(
    columns.map((column) => [column.fieldId, column.displayName]),
    [
      ["fact.shared", "fact.shared"],
      ["fact.only_second", "第二行专用字段"],
    ],
  );
  assert.equal(
    resourceStage1DirectReviewRowFieldContract(
      first as never,
      first.units[0] as never,
      "fact.shared",
    )?.value_type,
    "text",
  );
  assert.equal(
    resourceStage1DirectReviewRowFieldContract(
      second as never,
      second.units[0] as never,
      "fact.shared",
    )?.value_type,
    "json_object",
  );
  assert.equal(
    resourceStage1DirectReviewRowFieldContract(
      first as never,
      first.units[0] as never,
      "fact.only_second",
    ),
    null,
  );

  const draft = resourceStage1DirectDraftFromReviews(reviews);
  const firstDraftEntry = [...draft.entries()].find(([key]) =>
    key.includes("target-first"),
  );
  assert.ok(firstDraftEntry);
  const [firstDraftKey, firstDraft] = firstDraftEntry;
  const draftWithGhost = new Map(draft);
  draftWithGhost.set(firstDraftKey, {
    ...firstDraft,
    fields: {
      ...firstDraft.fields,
      "fact.only_second": { mode: "replace", replacement: "ghost" },
    },
  });
  const firstDecision = resourceStage1DirectSaveDecisions(
    reviews,
    draftWithGhost,
  ).find((decision) => decision.entry_id === "entry-first");
  assert.ok(firstDecision);
  if (firstDecision.decision.kind !== "fact") {
    throw new Error("expected fact decision");
  }
  assert.deepEqual(
    firstDecision.decision.field_decisions.map((field) => field.field_id),
    ["fact.shared"],
  );

  const html = renderToStaticMarkup(
    <ResourceIndexReviewPage
      stage="facts"
      units={[]}
      directReviews={reviews}
      directDraft={draft}
      draft={new Map()}
      busy={false}
      error={null}
      notice={null}
      rerunDisabledReason={null}
      refillActive={false}
      refillCancelling={false}
      onStageChange={() => undefined}
      onBack={() => undefined}
      onView={() => undefined}
      onClassificationDraftChange={() => undefined}
      onFieldDraftChange={() => undefined}
      onRerun={() => undefined}
      onCancelRefill={() => undefined}
      onSubmitDraft={() => undefined}
    />,
  );
  const header = html.slice(html.indexOf("<thead"), html.indexOf("</thead>"));
  assert.match(header, />fact\.shared</);
  assert.doesNotMatch(header, />对象字段</);
  assert.match(
    html,
    /data-stage1-review-cell="not-applicable"[^>]*>不适用<\/td>/,
  );
});

test("direct Stage 1 sheet labels blocked JSON values by their actual invalid reason", () => {
  assert.equal(
    resourceStage1ReviewCellLabel({
      kind: "field",
      fieldId: "fact.shared",
      required: true,
      value: null,
      draft: { mode: "replace", replacement: '{"score":"not-an-integer"}' },
      fieldContract: objectShared as never,
    }),
    "JSON 字段结构或类型无效",
  );
  assert.equal(
    resourceStage1ReviewCellLabel({
      kind: "field",
      fieldId: "fact.required",
      required: true,
      value: null,
      draft: { mode: "unresolved", replacement: "" },
    }),
    "必填内容待处理",
  );
});
