import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import type {
  ResourceReviewEventPage,
  ResourceReviewHeader,
  ResourceReviewListFilter,
  ResourceReviewPage,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  ResourceReviewController,
  resourceReviewBatchQuerySha256,
  resourceReviewDraftRecoveryKey,
  resourceReviewEditLockReason,
  resourceReviewFullCas,
  resourceReviewMergePage,
  resourceStage2EditLockReason,
  resourceStage2NeedsAutomaticLease,
  resourceStage2SaveThenPublish,
} from "../src/components/resources/resource-review-controller.js";
import { ResourceReviewEventsView } from "../src/components/resources/resource-review-events-view.js";
import type { ResourceManagerRuntimePort } from "../src/platform/resource-manager-runtime.js";

const header = {
  review_id: "review-1",
  owner_id: "person-1",
  state: "pending",
  revision: 8,
  draft_revision: 3,
  decision_revision: 2,
  publication_revision: 1,
  claimed_by: null,
} as ResourceReviewHeader;

test("review controller derives full-head CAS and requires an owned claim", () => {
  assert.deepEqual(resourceReviewFullCas(header), {
    expected_revision: 8,
    expected_draft_revision: 3,
    expected_decision_revision: 2,
    expected_publication_revision: 1,
  });
  assert.equal(
    resourceReviewEditLockReason(header, "person-1"),
    "请先领取审核记录，再编辑或执行审核决定。",
  );
  assert.equal(
    resourceReviewEditLockReason(
      {
        ...header,
        claimed_by: "person-2",
        claim_expires_at_unix_ms: 200,
      },
      "person-1",
      100,
    ),
    "审核记录已由 person-2 领取。",
  );
  assert.equal(
    resourceReviewEditLockReason(
      {
        ...header,
        claimed_by: "person-1",
        claim_expires_at_unix_ms: 200,
      },
      "person-1",
      100,
    ),
    null,
  );
  assert.equal(
    resourceReviewEditLockReason(
      {
        ...header,
        claimed_by: "person-1",
        claim_expires_at_unix_ms: 100,
      },
      "person-1",
      100,
    ),
    "审核领取已过期，请重新领取后继续编辑。",
  );
});

test("Stage2 keeps the lease internal and publishes with the saved revision", async () => {
  const stage2Header = {
    ...header,
    stage: "stage2",
    claim_expires_at_unix_ms: null,
  } as ResourceReviewHeader;
  assert.equal(resourceStage2NeedsAutomaticLease(stage2Header, 100), true);
  const lockReason = resourceStage2EditLockReason(
    stage2Header,
    "person-1",
    100,
  );
  assert.equal(lockReason, "当前审核记录正在处理中，请稍后刷新。");
  assert.doesNotMatch(lockReason ?? "", /领取|claim/u);

  const savedHeader = {
    ...stage2Header,
    revision: 9,
    draft_revision: 4,
    claimed_by: "person-1",
    claim_expires_at_unix_ms: 200,
  };
  const calls: string[] = [];
  const result = await resourceStage2SaveThenPublish(
    true,
    stage2Header,
    async () => {
      calls.push("save");
      return savedHeader;
    },
    async (publishHeader) => {
      calls.push(`publish:D${publishHeader.draft_revision}`);
      assert.equal(publishHeader.revision, 9);
      return "published";
    },
  );
  assert.equal(result, "published");
  assert.deepEqual(calls, ["save", "publish:D4"]);
});

test("review draft recovery is fenced by review and candidate identity", () => {
  assert.notEqual(
    resourceReviewDraftRecoveryKey({
      review_id: "review-1",
      candidate_sha256: "a".repeat(64),
    }),
    resourceReviewDraftRecoveryKey({
      review_id: "review-1",
      candidate_sha256: "b".repeat(64),
    }),
  );
});

test("batch query digest is deterministic and changes with the server filter", async () => {
  const filter = {
    stages: ["stage2"],
    states: ["integrity_blocked", "pending"],
    resource_id: null,
    item_id: null,
    classification_id: null,
    pipeline_id: null,
    claimed_by: null,
    has_anomaly: null,
    page_size: 50,
    before: null,
  } as ResourceReviewListFilter;
  const first = await resourceReviewBatchQuerySha256(filter, "stage2");
  const reordered = await resourceReviewBatchQuerySha256(
    { ...filter, states: ["pending", "integrity_blocked"] },
    "stage2",
  );
  const changed = await resourceReviewBatchQuerySha256(
    { ...filter, has_anomaly: true },
    "stage2",
  );
  assert.match(first, /^[0-9a-f]{64}$/u);
  assert.equal(reordered, first);
  assert.notEqual(changed, first);
});

test("server cursor pages append without duplicating review ids", () => {
  const current = {
    entries: [header],
    next_cursor: { updated_at_unix_ms: 100, review_id: "review-1" },
  } as ResourceReviewPage;
  const next = {
    entries: [header, { ...header, review_id: "review-2" }],
    next_cursor: null,
  } as ResourceReviewPage;
  const merged = resourceReviewMergePage(
    current,
    next,
    (entry) => entry.review_id,
  );
  assert.deepEqual(
    merged.entries.map((entry) => entry.review_id),
    ["review-1", "review-2"],
  );
  assert.equal(merged.next_cursor, null);
});

test("Stage2 controller exposes direct review without lease or draft controls", () => {
  const html = renderToStaticMarkup(
    <ResourceReviewController
      runtime={{} as ResourceManagerRuntimePort}
      stage="stage2"
    />,
  );
  assert.match(html, /打开资源项后可直接修改并批准/);
  assert.doesNotMatch(html, /领取|释放|对账|保存草稿|批量选择/);
});

test("event view exposes service-owned event cursor pagination", () => {
  const page = {
    entries: [
      {
        event_id: "event-1",
        kind: "draft_saved",
        actor_id: "person-1",
        review_revision: 4,
        draft_revision: 2,
        decision_revision: 0,
        publication_revision: 0,
        created_at_unix_ms: 1_700_000_000_000,
      },
    ],
    next_cursor: { created_at_unix_ms: 1_700_000_000_001, event_id: "event-2" },
  } as ResourceReviewEventPage;
  const html = renderToStaticMarkup(<ResourceReviewEventsView page={page} />);
  assert.match(html, /草稿已保存/);
  assert.match(html, /R4 · D2 · C0 · P0/);
  assert.match(html, /加载后续事件/);
});
