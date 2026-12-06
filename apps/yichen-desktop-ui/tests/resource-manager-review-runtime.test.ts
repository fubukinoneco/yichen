import assert from "node:assert/strict";
import test from "node:test";

import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";

import type {
  ResourceReviewBatchExecutionResult,
  ResourceReviewBatchPlan,
  ResourceReviewDetail,
  ResourceReviewEventPage,
  ResourceReviewHeader,
  ResourceReviewPage,
  ResourceReviewQuarantineResult,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  RESOURCE_MANAGER_REVIEW_OPERATION_IDS,
  resourceManagerRuntime,
} from "../src/platform/resource-manager-runtime.js";

const header = {
  review_id: "review-1",
  owner_id: "person-1",
  candidate_sha256: "candidate-sha",
  revision: 8,
  draft_revision: 3,
  decision_revision: 2,
  publication_revision: 1,
} as ResourceReviewHeader;
const page = { entries: [header], next_cursor: null } as ResourceReviewPage;
const detail = { header } as ResourceReviewDetail;
const eventPage = { entries: [], next_cursor: null } as ResourceReviewEventPage;
const batchPlan = {
  plan_sha256: "batch-plan-sha",
  owner_id: "person-1",
  query_sha256: "query-sha",
  action: { kind: "claim", lease_duration_ms: 900_000 },
  items: [],
  created_at_unix_ms: 1_786_400_000_000,
} as ResourceReviewBatchPlan;
const batchExecution = {
  plan_sha256: batchPlan.plan_sha256,
  items: [],
} as ResourceReviewBatchExecutionResult;
const quarantineResult = {
  source: "unified",
  invalid_id: "invalid-1",
  diagnostic_event_id: "diagnostic-1",
  quarantined_at_unix_ms: 1_786_400_000_001,
} as ResourceReviewQuarantineResult;

test("stage2 publication is available only through unified review", () => {
  assert.equal("publishStage2Review" in resourceManagerRuntime, false);
});

test("unified review runtime preserves command ids and all CAS revisions", async () => {
  assert.deepEqual(RESOURCE_MANAGER_REVIEW_OPERATION_IDS, {
    list: "resource.manager_review_list",
    detail: "resource.manager_review_detail",
    events: "resource.manager_review_events",
    batchPlan: "resource.manager_review_batch_plan",
    batchExecute: "resource.manager_review_batch_execute",
    claim: "resource.manager_review_claim",
    release: "resource.manager_review_release",
    draftSave: "resource.manager_review_draft_save",
    return: "resource.manager_review_return",
    reject: "resource.manager_review_reject",
    publish: "resource.manager_review_publish",
    reconcile: "resource.manager_review_reconcile",
    quarantine: "resource.manager_review_quarantine",
  });

  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  const seen: Array<
    Readonly<{ command: string; operation: string; payload: unknown }>
  > = [];
  mockIPC((command, input) => {
    const envelope = (input as { request: Record<string, unknown> }).request;
    seen.push({
      command,
      operation: String(envelope.command),
      payload: envelope.payload,
    });
    const data =
      command === "resource_manager_review_list"
        ? page
        : command === "resource_manager_review_detail"
          ? detail
          : command === "resource_manager_review_events"
            ? eventPage
            : command === "resource_manager_review_batch_plan"
              ? batchPlan
              : command === "resource_manager_review_batch_execute"
                ? batchExecution
                : command === "resource_manager_review_quarantine"
                  ? quarantineResult
                  : command === "resource_manager_review_return" ||
                      command === "resource_manager_review_reject" ||
                      command === "resource_manager_review_publish" ||
                      command === "resource_manager_review_reconcile"
                    ? detail
                    : header;
    return {
      protocol_version: envelope.protocol_version,
      trace: envelope.trace,
      command_id: envelope.command_id,
      outcome: { status: "succeeded", data },
    };
  });

  const listFilter = {
    stages: ["stage3" as const],
    states: ["pending" as const],
    resource_id: null,
    item_id: null,
    classification_id: null,
    pipeline_id: null,
    claimed_by: null,
    has_anomaly: null,
    page_size: 25,
    before: null,
  };
  const fullCas = {
    expected_revision: 8,
    expected_draft_revision: 3,
    expected_decision_revision: 2,
    expected_publication_revision: 1,
  };

  try {
    const planResourceReviewBatch =
      resourceManagerRuntime.planResourceReviewBatch;
    const executeResourceReviewBatch =
      resourceManagerRuntime.executeResourceReviewBatch;
    assert.ok(planResourceReviewBatch);
    assert.ok(executeResourceReviewBatch);

    await resourceManagerRuntime.listResourceReviews(listFilter);
    await resourceManagerRuntime.loadResourceReviewDetail({
      review_id: "review-1",
    });
    await resourceManagerRuntime.listResourceReviewEvents({
      review_id: "review-1",
      page_size: 50,
      after: null,
    });
    assert.equal(
      (
        await planResourceReviewBatch({
          query_sha256: batchPlan.query_sha256,
          action: batchPlan.action,
          review_ids: ["review-1"],
        })
      ).plan_sha256,
      batchPlan.plan_sha256,
    );
    assert.equal(
      (
        await executeResourceReviewBatch({
          plan: batchPlan,
        })
      ).plan_sha256,
      batchPlan.plan_sha256,
    );
    await resourceManagerRuntime.claimResourceReview({
      review_id: "review-1",
      expected_revision: 8,
      lease_duration_ms: 900_000,
    });
    await resourceManagerRuntime.releaseResourceReview({
      review_id: "review-1",
      expected_revision: 9,
    });
    await resourceManagerRuntime.saveResourceReviewDraft({
      review_id: "review-1",
      candidate_sha256: "candidate-sha",
      expected_draft_revision: 3,
      draft_revision: 4,
      payload: {
        kind: "stage3_corpus",
        payload: {
          pending_id: "pending-1",
          candidate_manifest_sha256: "candidate-sha",
          decision: "publish_test_corpus",
          reason_code: "review.test_corpus.publish",
          note: "ready",
        },
      },
    });
    await resourceManagerRuntime.returnResourceReview({
      review_id: "review-1",
      ...fullCas,
      reason_code: "review.return_for_revision",
      note: "revise",
    });
    await resourceManagerRuntime.rejectResourceReview({
      review_id: "review-1",
      ...fullCas,
      reason_code: "review.reject",
      note: "invalid",
    });
    assert.equal(
      (
        await resourceManagerRuntime.publishResourceReview({
          review_id: "review-1",
          ...fullCas,
        })
      ).header.review_id,
      "review-1",
    );
    await resourceManagerRuntime.reconcileResourceReview({
      review_id: "review-1",
      ...fullCas,
    });
    assert.equal(
      (
        await resourceManagerRuntime.quarantineResourceReview({
          source: "unified",
          invalid_id: "invalid-1",
          record_label: "unified:invalid-1",
          expected_revision: 4,
          record_fingerprint_sha256: "invalid-record-sha",
        })
      ).diagnostic_event_id,
      quarantineResult.diagnostic_event_id,
    );

    assert.deepEqual(
      seen.map(({ command, operation }) => ({ command, operation })),
      Object.entries(RESOURCE_MANAGER_REVIEW_OPERATION_IDS).map(
        ([key, operation]) => ({
          command: `resource_manager_review_${
            key === "draftSave"
              ? "draft_save"
              : key === "batchPlan"
                ? "batch_plan"
                : key === "batchExecute"
                  ? "batch_execute"
                  : key
          }`,
          operation,
        }),
      ),
    );
    assert.deepEqual(seen[3]?.payload, {
      query_sha256: "query-sha",
      action: { kind: "claim", lease_duration_ms: 900_000 },
      review_ids: ["review-1"],
    });
    assert.deepEqual(seen[4]?.payload, { plan: batchPlan });
    assert.deepEqual(seen[8]?.payload, {
      review_id: "review-1",
      ...fullCas,
      reason_code: "review.return_for_revision",
      note: "revise",
    });
    assert.deepEqual(seen[10]?.payload, {
      review_id: "review-1",
      ...fullCas,
    });
    assert.deepEqual(seen[11]?.payload, {
      review_id: "review-1",
      ...fullCas,
    });
    assert.deepEqual(seen[12]?.payload, {
      source: "unified",
      invalid_id: "invalid-1",
      record_label: "unified:invalid-1",
      expected_revision: 4,
      record_fingerprint_sha256: "invalid-record-sha",
    });
  } finally {
    clearMocks();
    if (previousWindow === undefined) {
      Reflect.deleteProperty(globalThis, "window");
    } else {
      Object.defineProperty(globalThis, "window", {
        value: previousWindow,
        configurable: true,
      });
    }
  }
});
