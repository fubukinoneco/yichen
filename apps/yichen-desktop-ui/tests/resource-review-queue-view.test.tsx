import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import type {
  ResourceReviewHeader,
  ResourceReviewInvalidEntry,
  ResourceReviewPage,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  ResourceReviewQueueView,
  resourceReviewDefaultFilter,
  resourceReviewQueueGroups,
} from "../src/components/resources/resource-review-queue-view.js";

const SHA = "b".repeat(64);

function header(
  reviewId: string,
  overrides: Partial<ResourceReviewHeader> = {},
): ResourceReviewHeader {
  return {
    review_id: reviewId,
    owner_id: "owner-1",
    resource_id: 42,
    item_id: "item-1",
    stage: "stage2",
    payload_kind: "stage2_information",
    payload_ref: "12",
    generation: 1,
    classification_id: "resource.text",
    pipeline_id: "resource.stage2.pipeline.text",
    source_fence_sha256: SHA,
    candidate_sha256: SHA,
    state: "pending",
    revision: 4,
    pending_revision: 2,
    draft_revision: 1,
    decision_revision: 0,
    publication_revision: 0,
    claimed_by: null,
    claim_expires_at_unix_ms: null,
    anomaly_flags: [],
    created_at_unix_ms: 1_700_000_000_000,
    updated_at_unix_ms: 1_700_000_001_000,
    ...overrides,
  };
}

const page: ResourceReviewPage = {
  entries: [
    header("review-2"),
    header("review-3", {
      stage: "stage3",
      payload_kind: "stage3_corpus",
      item_id: null,
      classification_id: null,
      pipeline_id: null,
      state: "integrity_blocked",
      anomaly_flags: ["candidate_digest_mismatch", "source_fence_stale"],
      claimed_by: "reviewer-1",
      claim_expires_at_unix_ms: 4_000_000_000_000,
    }),
    header("review-4", {
      state: "publishing",
      publication_revision: 1,
    }),
  ],
  next_cursor: {
    updated_at_unix_ms: 1_699_999_999_000,
    review_id: "review-1",
  },
};

const resourceDirectory = [
  {
    resource_id: 42,
    package_name: "测试资源包",
    items: [
      {
        item_id: "item-1",
        display_name: "人类可读资源项",
        containing_group: "正文",
      },
      {
        item_id: "item-2",
        display_name: "第二个资源项",
        containing_group: null,
      },
    ],
  },
] as const;

test("builds bounded server-side filters for all or one stage", () => {
  const all = resourceReviewDefaultFilter();
  assert.deepEqual(all.stages, []);
  assert.deepEqual(all.states, [
    "pending",
    "publishing",
    "stale",
    "integrity_blocked",
  ]);
  assert.equal(all.page_size, 50);
  assert.equal(all.before, null);

  const stage3 = resourceReviewDefaultFilter("stage3");
  assert.deepEqual(stage3.stages, ["stage3"]);
});

test("groups review rows by package without dropping service order", () => {
  const groups = resourceReviewQueueGroups([
    header("resource-42-item-1"),
    header("resource-7-item-1", { resource_id: 7 }),
    header("resource-42-item-2", { item_id: "item-2" }),
  ]);
  assert.deepEqual(
    groups.map((group) => ({
      resourceId: group.resourceId,
      reviewIds: group.entries.map((entry) => entry.review_id),
    })),
    [
      {
        resourceId: 42,
        reviewIds: ["resource-42-item-1", "resource-42-item-2"],
      },
      { resourceId: 7, reviewIds: ["resource-7-item-1"] },
    ],
  );
});

test("renders the service page verbatim with cursor pagination and no client filtering", () => {
  const filter = {
    ...resourceReviewDefaultFilter("stage2"),
    states: ["pending" as const],
  };
  const html = renderToStaticMarkup(
    <ResourceReviewQueueView
      page={page}
      filter={filter}
      resourceDirectory={resourceDirectory}
      currentActorId="reviewer-1"
      selectedReviewId="review-2"
      onFilterChange={() => undefined}
      onLoadMore={() => undefined}
      onSelect={() => undefined}
      onClaim={() => undefined}
      onRelease={() => undefined}
      onReconcile={() => undefined}
    />,
  );
  assert.match(html, /data-review-id="review-2"/);
  assert.match(html, /data-review-id="review-3"/);
  assert.match(html, /第二阶段 · 信息索引/);
  assert.match(html, /历史数据库索引记录（不可操作）/);
  assert.doesNotMatch(html, /第三阶段 · 测试知识库/);
  assert.match(html, /加载更早记录/);
  assert.match(html, /筛选与分页由审核服务执行/);
  assert.match(html, /data-selected="true"/);
  assert.match(html, /aria-label="资源包 测试资源包"/);
  assert.match(html, /2 个资源项待处理 · 1 项资源包审核/);
  assert.match(html, /data-resource-level="item"[^>]*data-item-id="item-1"/);
  assert.match(html, /人类可读资源项/);
  assert.match(html, /正文 · 属于 测试资源包 · ID item-1/);
  assert.match(html, /data-resource-level="package"/);
});

test("keeps two child item problems on the two item rows instead of creating a package error", () => {
  const html = renderToStaticMarkup(
    <ResourceReviewQueueView
      page={{
        entries: [
          header("bad-item-1", {
            state: "integrity_blocked",
            anomaly_flags: ["candidate_digest_mismatch"],
          }),
          header("bad-item-2", {
            item_id: "item-2",
            state: "integrity_blocked",
            anomaly_flags: ["source_fence_stale"],
          }),
        ],
        next_cursor: null,
      }}
      filter={resourceReviewDefaultFilter("stage2")}
      resourceDirectory={resourceDirectory}
      onFilterChange={() => undefined}
      onSelect={() => undefined}
    />,
  );
  assert.equal(html.match(/data-review-state="integrity_blocked"/g)?.length, 2);
  assert.equal(html.match(/data-resource-level="package-group"/g)?.length, 1);
  assert.doesNotMatch(
    html,
    /data-resource-level="package-group"[^>]*data-review-state/,
  );
  assert.match(html, /2 个资源项待处理/);
  assert.doesNotMatch(html, /3 个.*(?:错误|异常)/);
});

test("surfaces integrity anomalies, reconcile, claim and release controls", () => {
  const html = renderToStaticMarkup(
    <ResourceReviewQueueView
      page={page}
      filter={resourceReviewDefaultFilter()}
      currentActorId="reviewer-1"
      onFilterChange={() => undefined}
      onSelect={() => undefined}
      onClaim={() => undefined}
      onRelease={() => undefined}
      onReconcile={() => undefined}
    />,
  );
  assert.match(html, /完整性阻断/);
  assert.match(html, /候选摘要不一致、来源围栏已变化/);
  assert.doesNotMatch(html, /aria-label="对账修复 review-3"/);
  assert.match(html, /aria-label="对账修复 review-4"/);
  assert.match(html, /aria-label="领取审核记录 review-2"/);
  assert.match(html, /aria-label="释放审核记录 review-3"/);
});

test("Stage2 simple mode hides lease, batch and reconcile controls", () => {
  const html = renderToStaticMarkup(
    <ResourceReviewQueueView
      page={{
        entries: [
          header("review-simple", {
            state: "publishing",
            anomaly_flags: ["legacy_unreconciled"],
          }),
        ],
        next_cursor: null,
      }}
      filter={resourceReviewDefaultFilter("stage2")}
      fixedStage="stage2"
      stage2SimpleMode
      onFilterChange={() => undefined}
      onSelect={() => undefined}
      onClaim={() => undefined}
      onRelease={() => undefined}
      onReconcile={() => undefined}
    />,
  );
  assert.match(html, /旧记录状态异常/);
  assert.match(html, /aria-label="打开审核详情 review-simple"/);
  assert.doesNotMatch(html, /领取|释放|对账|批量选择|批量领取|批量释放/);
});

test("exposes bounded batch selection with claim and release commands", () => {
  const html = renderToStaticMarkup(
    <ResourceReviewQueueView
      page={page}
      filter={resourceReviewDefaultFilter()}
      selectedBatchReviewIds={["review-2", "review-3"]}
      onFilterChange={() => undefined}
      onSelect={() => undefined}
      onToggleBatchReview={() => undefined}
      onToggleAllBatchReviews={() => undefined}
      onBatchClaim={() => undefined}
      onBatchRelease={() => undefined}
    />,
  );
  assert.match(html, /2 条已选/);
  assert.match(html, /批量领取/);
  assert.match(html, /批量释放/);
  assert.match(html, /aria-label="批量选择审核记录 review-2"[^>]*checked=""/);
  assert.match(html, /aria-label="批量选择审核记录 review-4"/);
});

test("renders one corrupt row in red without hiding healthy reviews", () => {
  const html = renderToStaticMarkup(
    <ResourceReviewQueueView
      page={{
        ...page,
        invalid_entries: [
          {
            source: "unified",
            invalid_id: "invalid-review-1",
            record_label: "legacy-row-1",
            entry_id: "entry-1",
            resource_id: 42,
            stage: "stage2",
            expected_revision: 3,
            record_fingerprint_sha256: SHA,
            diagnostic_code: "resource.review.record_schema_invalid",
            quarantine_blocked_reason: null,
            updated_at_unix_ms: 1_700_000_002_000,
          } as ResourceReviewInvalidEntry & {
            quarantine_blocked_reason: null;
          },
        ],
      }}
      filter={resourceReviewDefaultFilter()}
      onFilterChange={() => undefined}
      onSelect={() => undefined}
      onQuarantine={() => undefined}
    />,
  );
  assert.match(html, /data-review-id="invalid-review-1"/);
  assert.match(html, /记录异常/);
  assert.match(html, /resource.review.record_schema_invalid/);
  assert.match(html, /aria-label="隔离系统诊断记录 invalid-review-1"/);
  assert.match(html, /data-review-id="review-2"/);
  assert.match(html, /aria-label="系统诊断"/);
  assert.match(html, /1 条无法解码的活动记录，不替代资源包或资源项/);
  assert.match(html, /3 个审核对象 · 1 条系统诊断/);
});

test("publication-uncertain corrupt rows stay visible and cannot be quarantined", () => {
  const html = renderToStaticMarkup(
    <ResourceReviewQueueView
      page={{
        entries: [],
        invalid_entries: [
          {
            source: "unified",
            invalid_id: "invalid-publishing-review",
            record_label: "review-42",
            entry_id: "entry-42",
            resource_id: 42,
            stage: "stage2",
            expected_revision: 9,
            record_fingerprint_sha256: SHA,
            diagnostic_code: "resource.review.stage_payload_invalid",
            quarantine_blocked_reason: "publication_uncertain",
            updated_at_unix_ms: 1_700_000_002_000,
          } as ResourceReviewInvalidEntry & {
            quarantine_blocked_reason: "publication_uncertain";
          },
        ],
        next_cursor: null,
      }}
      filter={resourceReviewDefaultFilter()}
      onFilterChange={() => undefined}
      onSelect={() => undefined}
      onQuarantine={() => undefined}
    />,
  );
  assert.match(html, /发布状态未确定，只能保留诊断并进行对账/);
  assert.match(html, /title="发布状态未确定，禁止隔离"[^>]*disabled=""/);
});

test("corrupt rows without an exact record label cannot submit quarantine", () => {
  const html = renderToStaticMarkup(
    <ResourceReviewQueueView
      page={{
        entries: [],
        invalid_entries: [
          {
            source: "unified",
            invalid_id: "invalid-without-label",
            record_label: null,
            entry_id: "entry-42",
            resource_id: 42,
            stage: "stage2",
            expected_revision: 9,
            record_fingerprint_sha256: SHA,
            diagnostic_code: "resource.review.record_schema_invalid",
            quarantine_blocked_reason: null,
            updated_at_unix_ms: 1_700_000_002_000,
          } as ResourceReviewInvalidEntry & {
            quarantine_blocked_reason: null;
          },
        ],
        next_cursor: null,
      }}
      filter={resourceReviewDefaultFilter()}
      onFilterChange={() => undefined}
      onSelect={() => undefined}
      onQuarantine={() => undefined}
    />,
  );
  assert.match(html, /活动记录定位字段缺失，禁止提交不完整的隔离请求/);
  assert.match(html, /title="活动记录定位字段缺失，禁止隔离"[^>]*disabled=""/);
});

test("keeps load-more disabled until the service returns a cursor", () => {
  const html = renderToStaticMarkup(
    <ResourceReviewQueueView
      page={{ entries: [], next_cursor: null }}
      filter={resourceReviewDefaultFilter()}
      onFilterChange={() => undefined}
      onSelect={() => undefined}
      onLoadMore={() => undefined}
    />,
  );
  assert.match(html, /当前筛选条件下没有审核记录/);
  const button = html.match(
    /<button[^>]*disabled=""[^>]*>加载更早记录<\/button>/,
  );
  assert.ok(button);
});
