import assert from "node:assert/strict";
import test from "node:test";
import { canonicalReadingJson } from "../../../../components/system/yichen.research_reader/frontend/domain/json.js";
import { createDemoPackage } from "../../../../components/system/yichen.research_reader/frontend/domain/fixture.js";
import { beginQuestionCorrection, checkQuestionCorrection, describeQuestionCorrectionForm, readQuestionCorrectionForm, writeQuestionCorrectionForm, writeQuestionCorrectionMetadata } from "../../../../components/system/yichen.research_reader/frontend/domain/question-correction.js";
import { createQuestionTaskTarget, readQuestionTaskMetadata, sealQuestionTaskTarget, writeQuestionTaskAnswer, writeQuestionTaskMetadata, writeQuestionTaskMetadataList } from "../../../../components/system/yichen.research_reader/frontend/domain/question-target.js";
import { serializeReaderState, ResearchReaderController } from "../../../../components/system/yichen.research_reader/frontend/controller.js";
import { READER_PRIVATE_IO_RESERVATION } from "../../../../components/system/yichen.research_reader/frontend/private-tools.js";
import type { FrozenQuestionContext, ReadingPackage } from "../../../../components/system/yichen.research_reader/frontend/domain/types.js";
import { questionFixture } from "./question-fixture.js";
import { completeWorkerCorrection, questionWorkerFixture } from "./question-worker-fixture.js";
import { MAX_READER_TASK_DOCUMENT_BYTES, serializeReaderTaskDocument, type ReaderTaskAttempt } from "../../../../components/system/yichen.research_reader/frontend/task-documents.js";

const bytes = (value: unknown) => new TextEncoder().encode(canonicalReadingJson(value)).byteLength;
function pureFixture(pkg?: ReadingPackage) {
  const q = questionFixture(pkg), context: FrozenQuestionContext = { ...q.context, outputTargets: ["explanation", "correction"] };
  const target = writeQuestionTaskAnswer(createQuestionTaskTarget(context, q.pkg), { mutationId: "answer.init", expectedRevision: 1, answer: q.answer }).target;
  return { ...q, context, target };
}

test("bounded Q02 metadata shares the original revision, supports long lists and cannot retarget identity", () => {
  const f = pureFixture(); let target = f.target;
  const patch = { mutationId: "metadata.one", expectedRevision: target.revision, patch: { assumptions: ["First assumption"], sourceCheckLevel: "supplied_only" } };
  target = writeQuestionTaskMetadata(target, patch).target;
  assert.equal(writeQuestionTaskMetadata(target, patch).duplicate, true);
  assert.throws(() => writeQuestionTaskMetadata(target, { ...patch, patch: { targetRef: "other.target" } }), /invalid_metadata/);
  assert.throws(() => writeQuestionTaskMetadata(target, { ...patch, mutationId: "metadata.old" }), /revision_conflict/);
  for (let index = 0; index < 3; index++) target = writeQuestionTaskMetadataList(target, { mutationId: `list.${index}`, expectedRevision: target.revision,
    field: "assumptions", start: target.answer!.assumptions.length, deleteCount: 0, items: Array.from({ length: 100 }, () => "A".repeat(999)) }).target;
  assert.ok(bytes(target.answer!.assumptions) > 192 * 1024);
  const page = readQuestionTaskMetadata(target, { field: "assumptions", expectedRevision: target.revision, offset: 1, limit: 100 });
  assert.equal(page.rows.length, 100); assert.ok(bytes(page) < 192 * 1024);
  assert.equal(target.answer!.id, f.answer.id); assert.deepEqual(f.pkg, questionFixture().pkg);
});

test("full correction uses original form rows and original complete Q02 seal without changing the baseline", () => {
  const f = pureFixture(), original = JSON.stringify(f.pkg);
  let target = beginQuestionCorrection(f.target, { mutationId: "correction.begin", expectedRevision: f.target.revision }, f.pkg).target;
  const description = describeQuestionCorrectionForm(target, f.pkg, "C08"); assert.equal(description.id, "C08");
  const rows = readQuestionCorrectionForm(target, f.pkg, { formId: "C08", expectedRevision: target.revision, offset: 0, limit: 100 });
  assert.equal(rows.rows[0]!.recordKind, "Reference");
  target = writeQuestionCorrectionForm(target, { mutationId: "correction.reference", expectedRevision: target.revision, formId: "C08",
    upserts: [{ recordKind: "Reference", value: { ...f.pkg.references[0]!, revision: 2, reason: "Synthetic corrected reference explanation" } }], removeRowIds: [] }, f.pkg).target;
  target = writeQuestionCorrectionMetadata(target, { mutationId: "correction.metadata", expectedRevision: target.revision,
    patch: { changedRefs: [f.pkg.references[0]!.id], updatedRefs: [f.pkg.references[0]!.id], unchangedProofs: [] } }, f.pkg).target;
  assert.deepEqual(checkQuestionCorrection(target, f.pkg), []);
  target = sealQuestionTaskTarget(target, { mutationId: "q02.seal", expectedRevision: target.revision, completionLevel: "complete" }, f.pkg).target;
  assert.equal(target.answer!.correctionCandidate!.package.meta.revision, 2); assert.ok(target.seal);
  assert.throws(() => writeQuestionTaskMetadata(target, { mutationId: "after.seal", expectedRevision: target.revision, patch: { assumptions: [] } }), /sealed/);
  assert.equal(JSON.stringify(f.pkg), original);
});

test("novel correction cannot read hidden rows, probe original IDs or update a partly disclosed container", () => {
  const f = pureFixture(createDemoPackage("novel"));
  const target = beginQuestionCorrection(f.target, { mutationId: "correction.begin", expectedRevision: f.target.revision }, f.pkg).target;
  const rows = readQuestionCorrectionForm(target, f.pkg, { formId: "C03", expectedRevision: target.revision, offset: 0, limit: 100 });
  assert.equal(JSON.stringify(rows).includes('"k3"'), false);
  const attempt = (id: string) => () => writeQuestionCorrectionForm(target, { mutationId: "probe", expectedRevision: target.revision, formId: "C03",
    upserts: [{ recordKind: "Knowledge", value: { ...f.pkg.knowledge[0]!, id, revision: 2 } }], removeRowIds: [] }, f.pkg);
  assert.throws(attempt("k3"), /scope_blocked/); assert.throws(attempt("unknown-original"), /scope_blocked/);
  assert.throws(() => writeQuestionCorrectionMetadata(target, { mutationId: "hidden.proof", expectedRevision: target.revision,
    patch: { unchangedProofs: [{ ref: "k3", reason: "Guessed hidden content" }] } }, f.pkg), /scope_blocked/);
  assert.throws(() => writeQuestionTaskAnswer(target, { mutationId: "whole.package", expectedRevision: target.revision,
    answer: { ...f.answer, correctionCandidate: target.answer!.correctionCandidate } }), /use_bound_tools/);
});

test("near-8MiB frozen baseline is not copied into correction wire or main Q02, and every observed call stays inside its declared reservation", { timeout: 180000 }, async () => {
  const pkg = createDemoPackage();
  for (let index = 0; index < 9; index++) pkg.sources[0]!.blocks.push({ ...pkg.sources[0]!.blocks[0]!, id: `capacity.block.${index}`, ordinal: pkg.sources[0]!.blocks.length, required: false, text: "" });
  let remaining = 8 * 1024 * 1024 - 32768 - bytes(pkg);
  for (const block of pkg.sources[0]!.blocks.slice(3)) { const amount = Math.min(1000000, remaining); block.text = "X".repeat(amount); remaining -= amount; }
  assert.equal(remaining, 0);
  const f = await questionWorkerFixture(pkg), { target, result } = await completeWorkerCorrection(f, true), raw = await f.raw();
  assert.ok(bytes(target.answer) > 8 * 1024 * 1024, "the logical answer includes existing frozen sources, unlike its bounded wire payload");
  assert.equal(Object.hasOwn(raw.body.target.answer.correctionCandidate.package, "sources"), false);
  assert.equal(raw.body.target.correctionSources.version, 1); assert.equal(raw.body.target.correctionSources.baselineSha256, f.entry.baseline!.sha256);
  assert.ok(raw.bytes!.byteLength < 1024 * 1024); assert.ok(result.commit.bytes.byteLength < 10 * 1024 * 1024);
  const saved = JSON.parse(new TextDecoder().decode(result.commit.bytes));
  assert.equal(saved.questions[0].answer.correctionCandidate, null); assert.equal(saved.questions[0].correctionReference.version, 1);
  assert.equal(saved.reading.package.meta.revision, 1);
  for (const observation of f.observations) { assert.ok(observation.writeBytes <= READER_PRIVATE_IO_RESERVATION.database_write_bytes); assert.ok(observation.logicalBytes <= READER_PRIVATE_IO_RESERVATION.step_working_set_bytes); }
  assert.equal(f.taskCalls(), 0);
  await f.controller.dispose();
});

test("stored candidate references load without Tasks; explicit adoption CAS persists a self-contained new package", async () => {
  const f = await questionWorkerFixture(); await completeWorkerCorrection(f); await f.controller.dispose();
  const reopened = new ResearchReaderController(f.runtime, f.host); await reopened.initialize();
  assert.equal(reopened.getSnapshot().questions[0]!.answer!.correctionCandidate, null);
  await reopened.loadQuestionCorrection(f.entry.requestRef);
  const record = reopened.getSnapshot().questions[0]!, reference = record.correctionReference!;
  assert.ok(record.answer!.correctionCandidate); assert.equal(reopened.getSnapshot().package.meta.revision, 1);
  await reopened.exportQuestionCorrection(record.id); assert.equal(JSON.parse(f.exported()).package.meta.revision, 2);
  await reopened.adoptQuestionCorrection(record.id, { requestRef: record.id, baselinePackageId: record.context.packageId, baselineRevision: 1, candidateRevision: 2, packageSha256: "0".repeat(64) });
  assert.equal(reopened.getSnapshot().package.meta.revision, 1);
  await reopened.adoptQuestionCorrection(record.id, { requestRef: record.id, baselinePackageId: record.context.packageId, baselineRevision: 1, candidateRevision: 2, packageSha256: reference.packageSha256 });
  assert.equal(reopened.getSnapshot().package.meta.revision, 2); assert.equal(reopened.getSnapshot().package.references[0]!.reason, "Synthetic corrected reference explanation");
  const persisted = JSON.parse(new TextDecoder().decode(serializeReaderState(reopened.getSnapshot()))); assert.equal(persisted.reading.package.meta.revision, 2); assert.equal(persisted.questions[0].answer.correctionCandidate, null);
  assert.equal(f.taskCalls(), 0); await reopened.dispose();
});

test("uncertain adoption never publishes the new in-memory package before exact original writer readback", async () => {
  const f = await questionWorkerFixture(); await completeWorkerCorrection(f); const record = f.controller.getSnapshot().questions[0]!, ref = record.correctionReference!;
  const original = f.storage.port.atomicReplace; let lose = true;
  f.storage.port.atomicReplace = async (name, values) => { await original(name, values); if (lose && name.startsWith("head-")) { lose = false; throw new Error("test.lost_adoption_reply"); } };
  await f.controller.adoptQuestionCorrection(record.id, { requestRef: record.id, baselinePackageId: record.context.packageId, baselineRevision: 1, candidateRevision: 2, packageSha256: ref.packageSha256 });
  assert.equal(f.controller.getSnapshot().package.meta.revision, 1); assert.equal(f.controller.getSnapshot().storageState, "failed");
  await f.controller.retrySave(); assert.equal(f.controller.getSnapshot().package.meta.revision, 2); assert.equal(f.controller.getSnapshot().storageState, "saved");
  assert.equal(f.taskCalls(), 0); await f.controller.dispose();
});

test("future projection, cross-task baseline and missing frozen bytes fail without substituting the current package", async () => {
  for (const change of ["future", "cross-task", "missing"] as const) {
    const f = await questionWorkerFixture(); await completeWorkerCorrection(f); const current = await f.raw();
    if (change === "missing") f.documentStorage(f.entry.baseline!.namespace).files.clear();
    else { if (change === "future") current.body.target.correctionSources.version = 2; else current.body.target.correctionSources.baselineNamespace = "reading-base-00000000-0000-4000-8000-000000000099";
      await f.registry.store(f.entry.targetNamespace).save(current.revision, new TextEncoder().encode(JSON.stringify(current.body))); }
    const writes = f.documentStorage(f.entry.targetNamespace).writes.length;
    await f.controller.loadQuestionCorrection(f.entry.requestRef); assert.match(f.controller.getSnapshot().error!, /未能核实|未完成/);
    assert.equal(f.controller.getSnapshot().package.meta.revision, 1); assert.equal(f.documentStorage(f.entry.targetNamespace).writes.length, writes); assert.equal(f.taskCalls(), 0);
    await f.controller.dispose();
  }
});

function fillArrayBudget<T>(values: T[], currentBytes: number, maximumBytes: number, maximumPadding: number, item: (padding: number, index: number) => T) {
  while (currentBytes < maximumBytes) {
    const comma = values.length ? 1 : 0;
    if (bytes(item(0, values.length)) + comma > maximumBytes - currentBytes) break;
    let low = 0, high = maximumPadding;
    while (low < high) { const mid = Math.ceil((low + high) / 2); if (bytes(item(mid, values.length)) + comma <= maximumBytes - currentBytes) low = mid; else high = mid - 1; }
    const value = item(low, values.length); currentBytes += bytes(value) + comma; values.push(value);
    if (low < maximumPadding) break;
  }
  return currentBytes;
}

test("the complete serialized target, not isolated answer/journal caps, rejects a greater-than-16MiB body before any store write", { timeout: 180000 }, async () => {
  const f = await questionWorkerFixture();
  await f.invoke("research_reader.question.answer", { mutationId: "answer.init", expectedRevision: 1, answer: f.answer });
  const loaded = await f.loaded(); if (loaded.document.kind !== "question") throw new Error("test.kind");
  const body = structuredClone(loaded.document), answer = body.target.answer!;
  const template = answer.answerBlocks.find(value => value.kind === "text")!;
  if (template.kind !== "text") throw new Error("test.kind");
  fillArrayBudget(answer.answerBlocks, bytes(answer), 8 * 1024 * 1024, 20000, (padding, index) => ({ ...template, id: `budget.body.${index}`, text: "B".repeat(padding) }));
  assert.ok(bytes(answer) <= 8 * 1024 * 1024);
  const mutations = body.target.mutations;
  fillArrayBudget(mutations, bytes(mutations), 4 * 1024 * 1024, 100000, (padding, index) => ({ mutationId: `budget.mutation.${index}`, revision: index + 2,
    body: canonicalReadingJson({ operation: "metadata", mutationId: `budget.mutation.${index}`, expectedRevision: index + 1,
      patch: { assumptions: Array.from({ length: Math.ceil(padding / 1000) }, (_, number) => "M".repeat(Math.min(1000, padding - number * 1000))) } }) }));
  body.target.revision = mutations.length + 1;
  const attempts: ReaderTaskAttempt[] = [];
  fillArrayBudget(attempts, bytes(attempts), 4 * 1024 * 1024, 190000, (padding, index) => ({ executionId: "bounded.synthetic.engine", attemptRef: `bounded.attempt.${index}`, generation: 1,
    idempotencyKey: `bounded.key.${index}`, requestSha256: "a".repeat(64), controllerRequestSha256: "b".repeat(64), hostOperation: "research_reader.question.schema", argumentsSha256: "c".repeat(64),
    phase: "committed" as const, beforeRevision: 1, afterRevision: 1, result: { format: "reader-private-attempt", version: 1, identity_sha256: "d".repeat(64), public_execution_ref: "bounded.synthetic.execution",
      outcome: { base: { status: "succeeded", disposition: "applied", retryable: false, retry_after_unix_ms: null, error: null }, payload: { kind: "inline", value: { synthetic: "J".repeat(padding) } } } } }));
  body.attempts = attempts;
  assert.ok(bytes(mutations) <= 4 * 1024 * 1024); assert.ok(bytes(attempts) <= 4 * 1024 * 1024);
  assert.ok(serializeReaderTaskDocument(body).byteLength > MAX_READER_TASK_DOCUMENT_BYTES);
  const writes = f.documentStorage(f.entry.targetNamespace).writes.length;
  await assert.rejects(f.registry.save(f.entry, loaded, body), /too_large/);
  assert.equal(f.documentStorage(f.entry.targetNamespace).writes.length, writes); assert.equal((await f.loaded()).storeRevision, loaded.storeRevision);
  await f.controller.dispose();
});

test("a later current package revision rejects an old confirmation instead of merging or overwriting it", async () => {
  const f = await questionWorkerFixture(); await completeWorkerCorrection(f); const record = f.controller.getSnapshot().questions[0]!, ref = record.correctionReference!;
  f.setImport(JSON.stringify({ ...f.pkg, meta: { ...f.pkg.meta, revision: 3 } })); await f.controller.importPackage();
  const before = (await f.host.store.load()).revision;
  await f.controller.adoptQuestionCorrection(record.id, { requestRef: record.id, baselinePackageId: record.context.packageId, baselineRevision: 1, candidateRevision: 2, packageSha256: ref.packageSha256 });
  assert.equal(f.controller.getSnapshot().package.meta.revision, 3); assert.match(f.controller.getSnapshot().error!, /已变化/); assert.equal((await f.host.store.load()).revision, before);
  await f.controller.dispose();
});
