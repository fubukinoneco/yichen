import assert from "node:assert/strict";
import test from "node:test";
import type { ComponentWorkbenchAssetBinding } from "../../src/components/component-standard-tools/llm-workbench.js";
import {
  bindExecution, buildQuestionTask, buildReadingTask, consumeTerminalDelivery, createDemoPackage,
  createSession, getDeliveryAck, markDeliveryAcked, markSubmissionUnknown, prepareDelivery,
  requestCancellation, requireDeliveryConfirmation, revokePublicationIntent,
  type DeliveryLedger, type ReadingTaskInput, type TerminalDelivery,
} from "../../../../components/system/yichen.research_reader/frontend/domain/index.js";

const profile = { level: "cross_discipline_student", priorKnowledge: [], mathLevel: "basic", language: "zh-CN", goal: "Understand what this source can actually establish." };
const testBinding: ComponentWorkbenchAssetBinding = { asset_id: "synthetic-source", handle: {
  handle_id: "wai-v1-synthetic-test", kind: "file", mime_type: "text/plain", display_name: "synthetic.txt",
  sha256: "a".repeat(64), size_bytes: 32, expires_at_unix_ms: 9_000_000_000_000,
} };
function input(requestRef = "request:1", expectedHeadRevision: number | null = null): ReadingTaskInput {
  return { identity: { requestRef, idempotencyKey: `submit:${requestRef}`, targetRef: `draft:${requestRef}`, targetRevision: 1, scopeRef: `scope:${requestRef}`, publicationIntentRef: `intent:${requestRef}`, expectedHeadRevision },
    mode: "academic", sourceVersions: createDemoPackage().meta.sourceVersions, overviewBlockIds: ["p1", "p2", "p3"], detailBlockIds: ["p1", "p2", "p3"], allowedGapBlockIds: [], profile,
    assetBindings: [structuredClone(testBinding)], externalResearch: "disabled", adaptation: false, revealBoundary: 0 };
}
function prepared(spec = input(), head: DeliveryLedger["activeHead"] = null): DeliveryLedger {
  return bindExecution(prepareDelivery({ entries: [], activeHead: head }, spec), spec.identity.requestRef, "execution:1");
}
function delivery(overrides: Partial<TerminalDelivery> = {}): TerminalDelivery {
  return { reportRef: "report:1", executionRef: "execution:1", targetRef: "draft:request:1", status: "completed", sealed: true, publicationIntentRef: "intent:request:1", candidate: createDemoPackage(), userConfirmed: false, correction: null, ...overrides };
}

test("one full goal builds only the exact public submit fields and no per-form pipeline", () => {
  const spec = input(); const request = buildReadingTask(spec);
  assert.deepEqual(Object.keys(request).sort(), ["acceptance_contract", "asset_bindings", "business_input", "caller_idempotency_key", "context", "external_task_ref", "goal"]);
  assert.equal(request.caller_idempotency_key, spec.identity.idempotencyKey);
  assert.equal(request.business_input.target_ref, spec.identity.targetRef);
  assert.deepEqual(request.context.presentation_targets, ["visual_novel", "courseware"]);
  assert.deepEqual(request.asset_bindings, spec.assetBindings);
  assert.notEqual(request.asset_bindings[0], spec.assetBindings[0]);
  assert.ok(request.goal.includes("one Task"));
  for (const key of ["pipeline", "result_summary", "tools", "provider", "model", "api_key", "task_port_ref", "task_files"]) assert.equal(Object.hasOwn(request, key), false);
  assert.equal(request.acceptance_contract.output_schema_ref, "schema:reading-package-v1");
  assert.deepEqual(buildReadingTask(spec), request);
});

test("novel question snapshots only disclosed source blocks and never hidden selected spans", () => {
  const pkg = createDemoPackage("novel"); const session = createSession(pkg);
  const spec = { identity: input().identity, assetBindings: [], package: pkg, session, question: "Why is the character's certainty not proof?", selectedSpanRefs: ["span2"], includeCurrentContext: true, profile, outputTargets: ["explanation", "slides"] as ("explanation" | "slides")[] };
  const built = buildQuestionTask(spec);
  assert.deepEqual(built.snapshot.authorisedBlockIds, ["p1", "p2"]);
  assert.equal(built.snapshot.revealBoundary, 0);
  assert.deepEqual(built.snapshot.selectedSpanRefs, ["span2"]);
  assert.equal(built.request.business_input.baseline_revision, 1);
  assert.ok(!JSON.stringify(built.request).includes("报时锤"));
  session.revealBoundary = 2;
  assert.equal(built.snapshot.revealBoundary, 0);
  assert.throws(() => buildQuestionTask({ ...spec, session: createSession(pkg), selectedSpanRefs: ["span3"] }), /selection_not_authorised/);
  assert.throws(() => buildQuestionTask({ ...spec, session: createSession(pkg), assetBindings: [testBinding] }), /unfiltered_source_binding/);
});

test("question without current context preserves explicit selection but omits cursor and route history", () => {
  const pkg = createDemoPackage();
  const built = buildQuestionTask({ identity: input().identity, assetBindings: [testBinding], package: pkg, session: createSession(pkg), question: "Clarify this condition.", selectedSpanRefs: ["span1"], includeCurrentContext: false, profile, outputTargets: ["explanation"] });
  assert.equal(built.snapshot.sceneId, null); assert.equal(built.snapshot.slideId, null);
  assert.deepEqual(built.snapshot.choices, []); assert.deepEqual(built.snapshot.selectedSpanRefs, ["span1"]);
  assert.deepEqual(built.request.asset_bindings, [testBinding]);
  assert.notEqual(built.request.asset_bindings[0], testBinding);
});

test("unknown submit outcomes retain the same stable logical attempt and forbid key reuse", () => {
  const spec = input();
  const ledger = markSubmissionUnknown(prepareDelivery({ entries: [], activeHead: null }, spec), spec.identity.requestRef);
  assert.equal(ledger.entries[0]!.submission, "unknown");
  assert.deepEqual(prepareDelivery(ledger, spec), ledger);
  assert.throws(() => prepareDelivery(ledger, { ...spec, identity: { ...spec.identity, targetRef: "other:target" } }), /idempotency_conflict/);
  assert.throws(() => prepareDelivery(ledger, { ...spec, detailBlockIds: ["p1"] }), /idempotency_conflict/);
  assert.throws(() => prepareDelivery(ledger, { ...spec, profile: { ...spec.profile, goal: "A different business goal" } }), /idempotency_conflict/);
  assert.throws(() => bindExecution(prepared(), "request:1", "different:execution"), /execution_conflict/);
});

test("sealed completed delivery activates exactly once; ACK only follows durable ledger decision", () => {
  const ledger = prepared();
  assert.equal(getDeliveryAck(ledger, "request:1"), null);
  assert.throws(() => markDeliveryAcked(ledger, "request:1", "report:1"), /ack_before_consume/);
  const first = consumeTerminalDelivery(ledger, delivery());
  assert.equal(first.activated, true); assert.deepEqual(first.ledger.activeHead, { packageId: "demo_academic", revision: 1 });
  const ack = getDeliveryAck(first.ledger, "request:1");
  assert.deepEqual(ack, { caller_idempotency_key: "ack:submit:request:1", report_ref: "report:1", disposition: "accepted" });
  assert.equal(Object.hasOwn(ack!, "reason"), false);
  const acked = markDeliveryAcked(first.ledger, "request:1", "report:1");
  const duplicate = consumeTerminalDelivery(acked, delivery());
  assert.equal(duplicate.duplicate, true); assert.equal(duplicate.activated, false);
  assert.deepEqual(duplicate.ledger.activeHead, first.ledger.activeHead);
  assert.equal(getDeliveryAck(acked, "request:1"), null);
  assert.equal(ledger.activeHead, null);
});

for (const status of ["failed", "cancelled", "blocked"] as const) test(`${status} with a sealed candidate is quarantined, never published`, () => {
  const result = consumeTerminalDelivery(prepared(), delivery({ status }));
  assert.equal(result.activated, false); assert.equal(result.ledger.activeHead, null);
  assert.equal(result.reason, `task_${status}`);
  const ack = getDeliveryAck(result.ledger, "request:1");
  assert.equal(ack?.disposition, "dropped");
  assert.ok(ack && "reason" in ack && ack.reason.length > 0);
});

test("cancel request or revoked publication intent rejects late completed delivery", () => {
  for (const ledger of [requestCancellation(prepared(), "request:1"), revokePublicationIntent(prepared(), "request:1")]) {
    const result = consumeTerminalDelivery(ledger, delivery());
    assert.equal(result.reason, "publication_intent_invalid"); assert.equal(result.activated, false);
  }
});

test("binding, seal, source-version and active-head CAS gates fail closed", () => {
  assert.equal(consumeTerminalDelivery(prepared(), delivery({ executionRef: "unknown" })).reason, "execution_not_bound");
  assert.equal(consumeTerminalDelivery(prepared(), delivery({ targetRef: "another:draft" })).reason, "target_mismatch");
  assert.equal(consumeTerminalDelivery(prepared(), delivery({ sealed: false })).reason, "sealed_candidate_required");
  const changedSource = createDemoPackage();
  changedSource.sources[0]!.version = "synthetic_v2"; changedSource.meta.sourceVersions[0]!.version = "synthetic_v2";
  for (const span of changedSource.sources[0]!.spans) span.sourceVersion = "synthetic_v2";
  assert.equal(consumeTerminalDelivery(prepared(), delivery({ candidate: changedSource })).reason, "source_version_mismatch");
  const withHead = prepared(input(), { packageId: "demo_academic", revision: 3 });
  assert.equal(consumeTerminalDelivery(withHead, delivery()).reason, "head_cas_conflict");
  assert.equal(consumeTerminalDelivery(prepared(), delivery({ candidate: { ...createDemoPackage(), studies: [] } })).reason, "candidate_invalid");
});

test("explicit revision confirmation and complete correction dependency closure are mandatory", () => {
  const candidate = createDemoPackage(); candidate.meta.revision = 2;
  const ledger = prepared(input("request:1", 1), { packageId: "demo_academic", revision: 1 });
  const confirmedLedger = requireDeliveryConfirmation(ledger, "request:1");
  assert.equal(consumeTerminalDelivery(confirmedLedger, delivery({ candidate })).reason, "confirmation_required");
  const correction = { baselineRevision: 1, changedRefs: ["k2"], updatedRefs: ["k2"], unchangedProofs: [] };
  assert.equal(consumeTerminalDelivery(ledger, delivery({ candidate, correction, userConfirmed: true })).reason, "correction_baseline_required");
  assert.equal(consumeTerminalDelivery(ledger, delivery({ candidate, correction, userConfirmed: true }), createDemoPackage()).reason, "correction_closure_incomplete");
  const next = consumeTerminalDelivery(confirmedLedger, delivery({ candidate, userConfirmed: true }));
  assert.equal(next.activated, true); assert.equal(next.ledger.activeHead?.revision, 2);
});

test("report identities cannot be replayed onto a different execution", () => {
  const once = consumeTerminalDelivery(prepared(), delivery());
  const replay = consumeTerminalDelivery(once.ledger, delivery({ executionRef: "different" }));
  assert.equal(replay.reason, "report_identity_conflict"); assert.equal(replay.activated, false);
});
