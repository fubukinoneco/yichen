import assert from "node:assert/strict";
import test from "node:test";
import { createDemoPackage } from "../../../../components/system/yichen.research_reader/frontend/domain/fixture.js";
import { canonicalReadingJson } from "../../../../components/system/yichen.research_reader/frontend/domain/json.js";
import { createQuestionTaskTarget } from "../../../../components/system/yichen.research_reader/frontend/domain/question-target.js";
import { createReadingTaskTarget, writeReadingTaskForm, writeReadingTaskBatch } from "../../../../components/system/yichen.research_reader/frontend/domain/task-target.js";
import { buildQuestionTask, buildReadingTask } from "../../../../components/system/yichen.research_reader/frontend/domain/workbench.js";
import { createSession } from "../../../../components/system/yichen.research_reader/frontend/domain/player.js";
import { appendPreparedReaderTask, createPreparedReaderTask } from "../../../../components/system/yichen.research_reader/frontend/task-owner-state.js";
import type { ReadingTaskInput, TaskIdentity } from "../../../../components/system/yichen.research_reader/frontend/domain/types.js";
import { questionFixture } from "./question-fixture.js";
import { controllerFixture } from "./test-ports.js";

const uuid = (index: number) => `00000000-0000-4000-8000-${index.toString(16).padStart(12, "0")}`;
const encode = (value: unknown) => new TextEncoder().encode(canonicalReadingJson(value));

async function readingFixture(index = 1, inputAsset = false) {
  const f = controllerFixture(); await f.controller.initialize();
  const pkg = createDemoPackage();
  const identity: TaskIdentity = { requestRef: `reading.request:${uuid(index)}`, idempotencyKey: `reading.submit:${uuid(index)}`,
    targetRef: `reading.target:${uuid(index)}`, targetRevision: 1, scopeRef: `reading.scope:${uuid(index)}`, publicationIntentRef: `reading.intent:${uuid(index)}`, expectedHeadRevision: null };
  const input: ReadingTaskInput = { identity, assetBindings: [], mode: pkg.meta.mode, sourceVersions: pkg.meta.sourceVersions,
    overviewBlockIds: pkg.meta.overviewBlockIds, detailBlockIds: pkg.meta.detailBlockIds, allowedGapBlockIds: [],
    profile: { level: "beginner", priorKnowledge: [], mathLevel: "basic", language: "zh", goal: "Study the supplied material" },
    externalResearch: "disabled", adaptation: false, revealBoundary: 0 };
  const namespace = `reading-task-${uuid(index)}`;
  const target = structuredClone(createReadingTaskTarget(input, pkg.sources, { packageId: pkg.meta.id, packageRevision: pkg.meta.revision }));
  if (inputAsset) target.draft.package.meta.assets.push({ id: "input.figure", purpose: "figure", mediaType: "image/png",
    license: "Original input asset", available: true, required: false, sourceSpanRef: "span1" });
  const registry = f.controller.taskDocumentRegistry();
  const created = await registry.createTarget(namespace, identity, target);
  const entry = createPreparedReaderTask({ identity, kind: "reading", targetNamespace: namespace, sourceVersions: input.sourceVersions, request: buildReadingTask(input),
    inputSha256: created.binding.inputSha256, targetBindingSha256: created.bindingSha256, baseline: null, cancelIdempotencyKey: `reading.cancel:${uuid(index)}` });
  return { ...f, pkg, identity, input, namespace, target, registry, entry };
}

test("an original input asset cannot be reclassified as generated output to hide it from its input digest", async () => {
  const f = await readingFixture(20, true), loaded = await f.registry.load(f.entry);
  if (loaded.document.kind !== "reading") throw new Error("test.kind");
  const originalTarget = loaded.document.target;
  const declaration = { ...originalTarget.draft.package.meta.assets[0]!, artifactSha256: "a".repeat(64) };
  assert.throws(() => writeReadingTaskBatch(originalTarget, { mutationId: "reclassify", expectedRevision: 1,
    forms: [], images: [declaration] }), /image_id_conflict/);
  const forged = structuredClone(loaded.document);
  forged.target.draft.package.meta.assets[0]!.artifactSha256 = "a".repeat(64);
  await assert.rejects(f.registry.save(f.entry, loaded, forged), /input_digest_mismatch/);
  const actual = await f.registry.load(f.entry);
  if (actual.document.kind !== "reading") throw new Error("test.kind");
  assert.equal(actual.document.target.draft.package.meta.assets[0]!.artifactSha256, undefined);
  await f.controller.dispose();
});

test("one controller registers each task document once and confirms bytes before its main ledger reference", async () => {
  const f = await readingFixture();
  assert.equal(f.controller.taskDocumentRegistry(), f.registry);
  assert.equal(f.registry.store(f.namespace), f.registry.store(f.namespace));
  const loaded = await f.registry.load(f.entry);
  assert.equal(loaded.document.kind, "reading");
  assert.equal(loaded.storeRevision, 1);
  assert.equal(loaded.document.binding.ownerInstanceId, f.runtime.instanceId);
  assert.equal(f.controller.getSnapshot().taskOwner.entries.length, 0);
  await f.controller.commitTaskOwner(owner => appendPreparedReaderTask(owner, f.entry));
  const main = JSON.parse(new TextDecoder().decode((await f.host.store.load()).bytes!));
  assert.equal(main.version, 3); assert.equal(main.taskOwner.entries[0].targetNamespace, f.namespace);
  assert.equal(f.taskCalls(), 0);
  await f.controller.dispose();
});

test("staging mutation uses the original revision writer and cannot overwrite a concurrent different body", async () => {
  const f = await readingFixture();
  const loaded = await f.registry.load(f.entry);
  assert.equal(loaded.document.kind, "reading");
  if (loaded.document.kind !== "reading") throw new Error("test.kind");
  const a = writeReadingTaskForm(loaded.document.target, { mutationId: "write.one", expectedRevision: 1, formId: "C03",
    upserts: [{ recordKind: "Knowledge", value: f.pkg.knowledge[0]! }], removeRowIds: [] }).target;
  const b = writeReadingTaskForm(loaded.document.target, { mutationId: "write.two", expectedRevision: 1, formId: "C03",
    upserts: [{ recordKind: "Knowledge", value: f.pkg.knowledge[1]! }], removeRowIds: [] }).target;
  const saved = await f.registry.save(f.entry, loaded, { ...loaded.document, target: a });
  assert.equal(saved.storeRevision, 2);
  await assert.rejects(f.registry.save(f.entry, loaded, { ...loaded.document, target: b }), /revision_conflict/);
  const actual = await f.registry.load(f.entry);
  if (actual.document.kind !== "reading") throw new Error("test.kind");
  assert.equal(actual.document.target.draft.package.knowledge[0]!.id, f.pkg.knowledge[0]!.id);
  assert.equal(actual.document.target.draft.package.knowledge.length, 1);
  assert.equal(f.controller.getSnapshot().loaded, false);
  await f.controller.dispose();
});

test("frozen source text and target identity cannot be changed even in a structurally valid archive", async () => {
  const f = await readingFixture();
  const loaded = await f.registry.load(f.entry);
  const changed = structuredClone(loaded.document);
  if (changed.kind !== "reading") throw new Error("test.kind");
  changed.target.draft.package.sources[0]!.blocks[0]!.text += " changed";
  await assert.rejects(f.registry.save(f.entry, loaded, changed), /invalid_source_span|input_digest_mismatch/);
  const foreign = { ...f.entry, targetRef: "another.target" };
  await assert.rejects(f.registry.load(foreign), /binding_mismatch/);
  assert.equal((await f.registry.load(f.entry)).storeRevision, 1);
  await f.controller.dispose();
});

test("unknown task document versions reject without rewriting their exact stored bytes", async () => {
  const f = await readingFixture();
  const current = await f.registry.store(f.namespace).load();
  const future = JSON.parse(new TextDecoder().decode(current.bytes!)); future.version = 2;
  const bytes = encode(future); await f.registry.store(f.namespace).save(current.revision, bytes);
  const writes = f.documentStorage(f.namespace).writes.length;
  await assert.rejects(f.registry.load(f.entry), /invalid_document/);
  assert.equal(f.documentStorage(f.namespace).writes.length, writes);
  assert.deepEqual((await f.registry.store(f.namespace).load()).bytes, bytes);
  await f.controller.dispose();
});

test("immutable question baselines are owner-bound and different bytes cannot replace the same namespace", async () => {
  const f = controllerFixture(); await f.controller.initialize();
  const q = questionFixture();
  const registry = f.controller.taskDocumentRegistry();
  const baseline = await registry.createBaseline(`reading-base-${uuid(1)}`, q.pkg);
  const same = await registry.createBaseline(baseline.namespace, q.pkg);
  assert.deepEqual(same, baseline);
  await assert.rejects(registry.createBaseline(baseline.namespace, { ...q.pkg, meta: { ...q.pkg.meta, title: "Another valid title" } }), /create_conflict/);
  assert.deepEqual(await registry.readBaseline(baseline), q.pkg);
  const identity: TaskIdentity = { requestRef: q.context.requestRef, idempotencyKey: "fixture-submit", targetRef: q.context.targetRef,
    targetRevision: q.context.targetRevision, scopeRef: "fixture-scope", publicationIntentRef: "fixture-intent", expectedHeadRevision: q.pkg.meta.revision };
  const built = buildQuestionTask({ identity, assetBindings: [], package: q.pkg, session: createSession(q.pkg), question: q.context.questionText,
    selectedSpanRefs: q.context.selectedSpanRefs, includeCurrentContext: true, profile: q.context.profile, outputTargets: q.context.outputTargets });
  const target = createQuestionTaskTarget(built.snapshot, q.pkg);
  const namespace = `reading-task-${uuid(1)}`;
  const created = await registry.createTarget(namespace, identity, target, baseline);
  const entry = createPreparedReaderTask({ identity, kind: "question", targetNamespace: namespace, request: built.request,
    sourceVersions: built.snapshot.sourceVersions, inputSha256: created.binding.inputSha256, targetBindingSha256: created.bindingSha256, baseline, cancelIdempotencyKey: "fixture-cancel" });
  const loaded = await registry.load(entry);
  assert.equal(loaded.document.kind, "question");
  assert.equal(Object.hasOwn(loaded.document, "package"), false);
  assert.equal(f.taskCalls(), 0);
  await f.controller.dispose();
});

test("question task bytes freeze selected answers with their original Q01 and reject a scope substitution", async () => {
  const f = controllerFixture(); await f.controller.initialize();
  const q = questionFixture();
  const registry = f.controller.taskDocumentRegistry();
  const baseline = await registry.createBaseline(`reading-base-${uuid(2)}`, q.pkg);
  const identity: TaskIdentity = { requestRef: "question.followup", idempotencyKey: "submit.followup", targetRef: "answer.followup", targetRevision: 1,
    scopeRef: "scope.followup", publicationIntentRef: "intent.followup", expectedHeadRevision: q.pkg.meta.revision };
  const built = buildQuestionTask({ identity, assetBindings: [], package: q.pkg, session: createSession(q.pkg), question: "Explain the selected answer",
    selectedSpanRefs: q.context.selectedSpanRefs, includeCurrentContext: true, profile: q.context.profile, outputTargets: ["explanation"], selectedPriorAnswerRefs: [q.answer.id] });
  const target = createQuestionTaskTarget(built.snapshot, q.pkg, [q.answer]);
  const namespace = `reading-task-${uuid(2)}`;
  const created = await registry.createTarget(namespace, identity, target, baseline, [{ question: q.context, answer: q.answer }]);
  const entry = createPreparedReaderTask({ identity, kind: "question", targetNamespace: namespace, request: built.request,
    sourceVersions: built.snapshot.sourceVersions, inputSha256: created.binding.inputSha256, targetBindingSha256: created.bindingSha256, baseline, cancelIdempotencyKey: "cancel.followup" });
  const loaded = await registry.load(entry);
  if (loaded.document.kind !== "question") throw new Error("test.kind");
  assert.deepEqual(loaded.document.priorAnswers[0], { question: q.context, answer: q.answer });
  const altered = structuredClone(loaded.document);
  altered.priorAnswers[0]!.question.revealBoundary += 1;
  await assert.rejects(registry.save(entry, loaded, altered), /out_of_scope|input_digest_mismatch/);
  assert.equal((await registry.load(entry)).storeRevision, 1);
  await f.controller.dispose();
});

test("a target left before failed main-ledger persistence is not scanned into a new Task on cold load", async () => {
  const f = await readingFixture();
  f.setImport(JSON.stringify(f.pkg)); await f.controller.importPackage();
  const oldMain = await f.host.store.load();
  f.storage.beforeWrite(async name => { if (name.startsWith("head-")) throw new Error("test.main_ledger_commit_failed"); });
  await assert.rejects(f.controller.commitTaskOwner(owner => appendPreparedReaderTask(owner, f.entry)));
  assert.deepEqual((await f.host.store.load()).bytes, oldMain.bytes);
  assert.equal((await f.registry.load(f.entry)).storeRevision, 1);
  const cold = controllerFixture(f.storage);
  cold.host.documents!.store = () => { throw new Error("test.must_not_scan_task_namespaces"); };
  await cold.controller.initialize();
  assert.equal(cold.controller.getSnapshot().taskOwner.entries.length, 0);
  assert.equal(cold.taskCalls(), 0);
  f.storage.beforeWrite(null); await f.controller.retrySave();
  await cold.controller.dispose(); await f.controller.dispose();
});
