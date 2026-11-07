import assert from "node:assert/strict";
import test from "node:test";
import {
  checkQuestionTaskTarget, createQuestionTaskTarget, readQuestionTaskSource,
  sealQuestionTaskTarget, writeQuestionTaskAnswer, writeQuestionTaskRows,
} from "../../../../components/system/yichen.research_reader/frontend/domain/question-target.js";
import type { QuestionAnswerRowsMutation } from "../../../../components/system/yichen.research_reader/frontend/domain/question-target.js";
import { questionFixture } from "./question-fixture.js";

test("question target freezes Q01 without inventing an answer or copying a mutable baseline", () => {
  const { pkg, context } = questionFixture();
  const target = createQuestionTaskTarget(context, pkg);
  assert.equal(target.answer, null);
  assert.equal(target.seal, null);
  assert.equal(target.revision, 1);
  assert.equal(Object.hasOwn(target, "baseline"), false);
  assert.equal(checkQuestionTaskTarget(target, pkg)[0]!.code, "question_target.answer_required");
  context.questionText = "Changed afterwards";
  assert.notEqual(target.question.questionText, context.questionText);
  assert.throws(() => { target.question.questionText = "Illegal edit"; }, TypeError);
  assert.throws(() => createQuestionTaskTarget({ ...context, packageRevision: 9 }, pkg), /invalid_context/);
});

test("Q01 source reads enforce its actual block allowlist and exact baseline revision", () => {
  const { pkg, context } = questionFixture();
  const target = createQuestionTaskTarget({ ...context, authorisedBlockIds: ["p1"] }, pkg);
  const page = readQuestionTaskSource(target, pkg, { sourceRef: pkg.sources[0]!.id, blockId: "p1", offset: 0, limit: 100 });
  assert.equal(page.text, Array.from(pkg.sources[0]!.blocks[0]!.text).slice(0, 100).join(""));
  assert.throws(() => readQuestionTaskSource(target, pkg, { sourceRef: pkg.sources[0]!.id, blockId: "p2", offset: 0, limit: 100 }), /block_not_authorised/);
  assert.throws(() => readQuestionTaskSource(target, { ...pkg, meta: { ...pkg.meta, revision: 2 } }, { sourceRef: pkg.sources[0]!.id, blockId: "p1", offset: 0, limit: 100 }), /baseline_mismatch/);
});

test("answer mutations are exact replayable decisions and never change request or answer identity", () => {
  const { pkg, context, answer } = questionFixture();
  const initial = createQuestionTaskTarget(context, pkg);
  const mutation = { mutationId: "write.one", expectedRevision: 1, answer };
  const next = writeQuestionTaskAnswer(initial, mutation);
  assert.equal(next.target.revision, 2);
  assert.equal(writeQuestionTaskAnswer(next.target, mutation).duplicate, true);
  assert.throws(() => writeQuestionTaskAnswer(next.target, { ...mutation, answer: { ...answer, assumptions: ["Changed"] } }), /mutation_conflict/);
  assert.throws(() => writeQuestionTaskAnswer(initial, { ...mutation, answer: { ...answer, targetRef: "another.target" } }), /binding_mismatch/);
  assert.throws(() => writeQuestionTaskAnswer(next.target, { mutationId: "write.two", expectedRevision: 2, answer: { ...answer, id: "another.answer" } }), /answer_identity_changed/);
  assert.throws(() => writeQuestionTaskAnswer(next.target, { mutationId: "write.stale", expectedRevision: 1, answer }), /revision_conflict/);
  assert.equal(initial.answer, null);
});

test("paged Q02 row writes use original schemas and defer forward-reference decisions to full seal", () => {
  const { pkg, context, answer } = questionFixture();
  const initial = writeQuestionTaskAnswer(createQuestionTaskTarget(context, pkg), { mutationId: "write.one", expectedRevision: 1, answer }).target;
  const bad = structuredClone(answer.newEvidenceRows[0]!);
  bad.targetRef = "missing.record";
  const mutation: QuestionAnswerRowsMutation = { mutationId: "rows.one", expectedRevision: 2, section: "newEvidenceRows", upserts: [bad], removeRowIds: [] };
  const next = writeQuestionTaskRows(initial, mutation);
  assert.equal(next.target.revision, 3);
  assert.equal(writeQuestionTaskRows(next.target, mutation).duplicate, true);
  assert.notEqual(checkQuestionTaskTarget(next.target, pkg).length, 0);
  assert.throws(() => sealQuestionTaskTarget(next.target, { mutationId: "seal.bad", expectedRevision: 3, completionLevel: "complete" }, pkg), /seal_rejected/);
  assert.throws(() => writeQuestionTaskRows(initial, { ...mutation, upserts: [{ ...bad, script: "execute" }] }), /invalid_row/);
  assert.throws(() => writeQuestionTaskRows(initial, { ...mutation, removeRowIds: [bad.id] }), /duplicate_row/);
  assert.throws(() => writeQuestionTaskRows(initial, { ...mutation, section: "unregistered" } as unknown as QuestionAnswerRowsMutation), /invalid_section/);
  assert.equal(initial.answer!.newEvidenceRows[0]!.targetRef, answer.newEvidenceRows[0]!.targetRef);
});

test("Q02 seal validates all supplementary views before returning one immutable candidate", () => {
  const { pkg, context, answer } = questionFixture();
  const target = writeQuestionTaskAnswer(createQuestionTaskTarget(context, pkg), { mutationId: "write.one", expectedRevision: 1, answer }).target;
  assert.equal(checkQuestionTaskTarget(target, pkg).length, 0);
  const command = { mutationId: "seal.one", expectedRevision: 2, completionLevel: "complete" as const };
  const sealed = sealQuestionTaskTarget(target, command, pkg);
  assert.deepEqual(sealed.target.seal, { revision: 3, answerId: answer.id, answerRevision: answer.revision });
  assert.equal(sealQuestionTaskTarget(sealed.target, command, pkg).duplicate, true);
  assert.throws(() => writeQuestionTaskAnswer(sealed.target, { mutationId: "late", expectedRevision: 3, answer }), /sealed/);
  assert.throws(() => { sealed.target.answer!.assumptions.push("Illegal edit"); }, TypeError);
});
