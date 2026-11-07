import assert from "node:assert/strict";
import test from "node:test";
import { createDemoPackage } from "../../../../components/system/yichen.research_reader/frontend/domain/fixture.js";
import { createQuestionTaskTarget, validateQuestionPriorAnswerInputs } from "../../../../components/system/yichen.research_reader/frontend/domain/question-target.js";
import { createReadingTaskTarget } from "../../../../components/system/yichen.research_reader/frontend/domain/task-target.js";
import type { ReadingTaskInput } from "../../../../components/system/yichen.research_reader/frontend/domain/types.js";
import { decideQuestionPrivateTool, decideReadingPrivateTool } from "../../../../components/system/yichen.research_reader/frontend/private-tool-operations.js";
import { questionPrivateToolDrafts, readingPrivateToolDrafts } from "../../../../components/system/yichen.research_reader/frontend/private-tools.js";
import { questionFixture } from "./question-fixture.js";

function readingTarget() {
  const pkg = createDemoPackage();
  const input: ReadingTaskInput = { identity: { requestRef: "request.reader", idempotencyKey: "submit.reader", targetRef: "target.reader", targetRevision: 1,
    scopeRef: "scope.reader", publicationIntentRef: "intent.reader", expectedHeadRevision: null }, assetBindings: [], mode: pkg.meta.mode,
    sourceVersions: pkg.meta.sourceVersions, overviewBlockIds: pkg.meta.overviewBlockIds, detailBlockIds: pkg.meta.detailBlockIds, allowedGapBlockIds: [],
    profile: { level: "beginner", priorKnowledge: [], mathLevel: "basic", language: "en", goal: "Study supplied data" }, externalResearch: "disabled", adaptation: false, revealBoundary: 0 };
  return { pkg, input, target: createReadingTaskTarget(input, pkg.sources, { packageId: pkg.meta.id, packageRevision: pkg.meta.revision }) };
}

test("private declarations route all fourteen original forms without adding a provider or file authority", () => {
  const { target } = readingTarget();
  const described = decideReadingPrivateTool(target, "research_reader.target.describe", {});
  const summary = described.value as { forms: { id: string }[]; scopeIdsPagedBySourceList: boolean };
  assert.equal(summary.forms.length, 14);
  assert.equal(summary.scopeIdsPagedBySourceList, true);
  assert.equal(described.changed, false);
  for (const form of summary.forms) {
    const schema = decideReadingPrivateTool(target, "research_reader.form.describe", { formId: form.id }).value;
    assert.equal(typeof schema, "object");
  }
  assert.equal(readingPrivateToolDrafts().every(value => value.name === value.host_operation && value.name === value.handler_ref), true);
  assert.equal(questionPrivateToolDrafts().every(value => value.name.startsWith("research_reader.")), true);
  assert.throws(() => decideReadingPrivateTool(target, "research_reader.form.describe", { formId: "N01" }), /mode_mismatch/);
  assert.throws(() => decideReadingPrivateTool(target, "component_user_data.write", {}), /unknown_operation/);
});

test("model arguments remain closed and an exact mutation replay cannot duplicate a business effect", () => {
  const { pkg, target } = readingTarget();
  const args = { mutationId: "write.one", expectedRevision: 1, formId: "C03", upserts: [{ recordKind: "Knowledge", value: pkg.knowledge[0]! }], removeRowIds: [] };
  const decision = decideReadingPrivateTool(target, "research_reader.form.write", args);
  assert.equal(decision.changed, true);
  assert.equal(decision.target.draft.revision, 2);
  const replay = decideReadingPrivateTool(decision.target, "research_reader.form.write", args);
  assert.equal(replay.changed, false); assert.equal(replay.duplicate, true);
  assert.deepEqual(replay.value, { accepted: true, disposition: "already_applied", revision: 2 });
  assert.throws(() => decideReadingPrivateTool(target, "research_reader.form.write", { ...args, owner: "anything" }), /invalid_arguments/);
  assert.throws(() => decideReadingPrivateTool(target, "research_reader.form.write", { ...args, upserts: [{ recordKind: "Knowledge", value: { ...pkg.knowledge[0], script: "run" } }] }), /invalid_row/);
  assert.throws(() => decideReadingPrivateTool(target, "research_reader.source.read", { sourceRef: pkg.sources[0]!.id, blockId: "outside", offset: 0, limit: 100 }), /block_not_authorised/);
  assert.equal(target.draft.package.knowledge.length, 0);
});

test("large learner context is recoverable through byte-bounded pages instead of an unreturnable summary", () => {
  const f = readingTarget();
  f.input.profile.priorKnowledge = Array.from({ length: 1000 }, (_, index) => `${index}:` + "先".repeat(900));
  const target = createReadingTaskTarget(f.input, f.pkg.sources, { packageId: f.pkg.meta.id, packageRevision: f.pkg.meta.revision });
  const summary = decideReadingPrivateTool(target, "research_reader.target.describe", {}).value as { profile: { priorKnowledge: string[] }; priorKnowledgeCount: number };
  assert.deepEqual(summary.profile.priorKnowledge, []); assert.equal(summary.priorKnowledgeCount, 1000);
  const first = decideReadingPrivateTool(target, "research_reader.target.profile", { offset: 0, limit: 100 }).value as { rows: string[]; nextOffset: number };
  assert.ok(first.rows.length > 0 && first.rows.length < 100); assert.equal(first.nextOffset, first.rows.length);
  assert.ok(new TextEncoder().encode(JSON.stringify(first)).byteLength < 224 * 1024);
  const next = decideReadingPrivateTool(target, "research_reader.target.profile", { offset: first.nextOffset, limit: 100 }).value as { rows: string[] };
  assert.equal(next.rows[0], f.input.profile.priorKnowledge[first.nextOffset]);
});

test("Q01 selected prior answers carry their original scope, not just answer minReveal", () => {
  const { pkg, context, answer } = questionFixture();
  const current = { ...context, requestRef: "question.next", targetRef: "answer.next", selectedPriorAnswerRefs: [answer.id] };
  const pair = { question: context, answer };
  const prior = validateQuestionPriorAnswerInputs(current, pkg, [pair]);
  assert.deepEqual(prior, [pair]);
  const target = createQuestionTaskTarget(current, pkg, [answer]);
  const read = decideQuestionPrivateTool(target, pkg, prior, "research_reader.question.prior_answer", { answerId: answer.id, section: "answerBlocks", offset: 0, limit: 1 });
  assert.equal(read.changed, false);
  assert.deepEqual((read.value as { rows: unknown[] }).rows, [answer.answerBlocks[0]]);
  assert.throws(() => validateQuestionPriorAnswerInputs(current, pkg, [{ ...pair, question: { ...context, revealBoundary: current.revealBoundary + 1 } }]), /out_of_scope/);
  assert.throws(() => validateQuestionPriorAnswerInputs({ ...current, authorisedBlockIds: ["p1"] }, pkg, [pair]), /out_of_scope/);
  assert.throws(() => validateQuestionPriorAnswerInputs({ ...current, selectedPriorAnswerRefs: [] }, pkg, [pair]), /out_of_scope/);
  assert.throws(() => decideQuestionPrivateTool(target, pkg, prior, "research_reader.question.prior_answer", { answerId: "unselected", section: "answerBlocks", offset: 0, limit: 1 }), /out_of_scope/);
});

test("prior-answer reads never hand back a correction candidate package or unselected result", () => {
  const { pkg, context, answer } = questionFixture();
  const current = { ...context, requestRef: "question.next", targetRef: "answer.next", selectedPriorAnswerRefs: [answer.id] };
  const target = createQuestionTaskTarget(current, pkg, [answer]);
  const candidate = structuredClone(pkg); candidate.meta.revision = 2; candidate.meta.description = "UNREVEALED_BASELINE_SENTINEL";
  const prior = [{ question: context, answer: { ...answer, correctionCandidate: { baselineRevision: 1, changedRefs: ["k1"], updatedRefs: ["k1"], unchangedProofs: [], package: candidate } } }];
  const summary = decideQuestionPrivateTool(target, pkg, prior, "research_reader.question.prior_answer", { answerId: answer.id, section: "summary", offset: 0, limit: 100 }).value;
  assert.equal((summary as { hasCorrectionCandidate: boolean }).hasCorrectionCandidate, true);
  assert.equal(JSON.stringify(summary).includes("UNREVEALED_BASELINE_SENTINEL"), false);
  assert.throws(() => decideQuestionPrivateTool(target, pkg, prior, "research_reader.question.prior_answer", { answerId: answer.id, section: "correctionCandidate", offset: 0, limit: 100 }), /invalid_arguments/);
});

test("Q02 row reads and writes are exact-revision and the full answer still needs the original seal", () => {
  const { pkg, context, answer } = questionFixture();
  const initial = createQuestionTaskTarget(context, pkg);
  const written = decideQuestionPrivateTool(initial, pkg, [], "research_reader.question.answer", { mutationId: "answer.one", expectedRevision: 1, answer });
  const page = decideQuestionPrivateTool(written.target, pkg, [], "research_reader.question.read", { section: "answerBlocks", expectedRevision: 2, offset: 0, limit: 1 }).value as { rows: unknown[]; nextOffset: number };
  assert.deepEqual(page.rows, [answer.answerBlocks[0]]); assert.equal(page.nextOffset, 1);
  assert.throws(() => decideQuestionPrivateTool(written.target, pkg, [], "research_reader.question.read", { section: "answerBlocks", expectedRevision: 1, offset: 0, limit: 100 }), /revision_conflict/);
  const sealed = decideQuestionPrivateTool(written.target, pkg, [], "research_reader.question.seal", { mutationId: "seal.one", expectedRevision: 2, completionLevel: "complete" });
  assert.equal(sealed.target.seal?.revision, 3);
  assert.equal(Object.hasOwn(sealed.value as object, "ownerReceipt"), false);
});
