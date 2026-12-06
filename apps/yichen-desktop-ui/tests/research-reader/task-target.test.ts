import assert from "node:assert/strict";
import test from "node:test";
import { createDemoPackage } from "../../../../components/system/yichen.research_reader/frontend/domain/fixture.js";
import { createReadingFormDraft, describeReadingForms, readReadingFormRows } from "../../../../components/system/yichen.research_reader/frontend/domain/forms.js";
import {
  addReadingTaskSourceSpan, checkReadingTaskTarget, configureReadingTaskTarget, createReadingTaskTarget,
  describeReadingTaskTarget, listReadingTaskSourceBlocks, readReadingTaskForm, readReadingTaskSource,
  sealReadingTaskTarget, writeReadingTaskForm, writeReadingTaskBatch,
} from "../../../../components/system/yichen.research_reader/frontend/domain/task-target.js";
import type { ReadingMode, ReadingTaskInput } from "../../../../components/system/yichen.research_reader/frontend/domain/types.js";

function fixture(mode: ReadingMode = "academic") {
  const pkg = createDemoPackage(mode);
  const input: ReadingTaskInput = { identity: { requestRef: "request.one", idempotencyKey: "submit.one", targetRef: "target.one",
    targetRevision: 1, scopeRef: "scope.one", publicationIntentRef: "intent.one", expectedHeadRevision: null },
    mode, sourceVersions: pkg.meta.sourceVersions, overviewBlockIds: pkg.meta.overviewBlockIds, detailBlockIds: pkg.meta.detailBlockIds,
    allowedGapBlockIds: [], profile: { level: "beginner", priorKnowledge: [], mathLevel: "basic", language: "zh-CN", goal: "Read the supplied material" },
    externalResearch: "disabled", adaptation: false, revealBoundary: 0, assetBindings: [] };
  return { pkg, input, target: createReadingTaskTarget(input, pkg.sources, { packageId: pkg.meta.id, packageRevision: pkg.meta.revision }) };
}

test("batch image declarations bind only real PNG SHA and authorised source spans, never paths or bytes", () => {
  const { target } = fixture();
  const image = { id: "image.one", purpose: "figure" as const, mediaType: "image/png", license: "Derived synthetic chart", available: true,
    required: true, sourceSpanRef: "span1", artifactSha256: "a".repeat(64) };
  const mutation = { mutationId: "image.batch", expectedRevision: 1, forms: [], images: [image] };
  const next = writeReadingTaskBatch(target, mutation);
  assert.deepEqual(next.target.draft.package.meta.assets, [image]);
  assert.deepEqual(next.target.draft.package.sources, target.draft.package.sources);
  assert.equal(writeReadingTaskBatch(next.target, mutation).duplicate, true);
  for (const invalid of [{ ...image, path: "C:/chart.png" }, { ...image, url: "https://example.test/chart.png" },
    { ...image, bytes: [137, 80, 78, 71] }, { ...image, artifactSha256: "artifact:internal-ref" }, { ...image, available: false }])
    assert.throws(() => writeReadingTaskBatch(target, { ...mutation, images: [invalid] }), /invalid_batch/);
  assert.throws(() => writeReadingTaskBatch(target, { ...mutation, images: [{ ...image, sourceSpanRef: "foreign.span" }] }), /image_source_invalid/);
});

test("batch writes existing forms atomically at one revision and preserves source authority", () => {
  const { target, pkg } = fixture();
  const mutation = { mutationId: "batch.one", expectedRevision: 1, forms: [
    { formId: "C03" as const, upserts: [{ recordKind: "Knowledge", value: pkg.knowledge[0]! }], removeRowIds: [] },
    { formId: "C01" as const, upserts: [{ recordKind: "Unit", value: pkg.units[0]! }], removeRowIds: [] },
  ] };
  const result = writeReadingTaskBatch(target, mutation);
  assert.equal(result.target.draft.revision, 2);
  assert.equal(result.target.draft.mutations.length, 1);
  assert.equal(result.target.draft.package.knowledge.length, 1);
  assert.equal(result.target.draft.package.units.length, 1);
  assert.deepEqual(result.target.draft.package.sources, target.draft.package.sources);
  assert.equal(writeReadingTaskBatch(result.target, mutation).duplicate, true);
  assert.throws(() => writeReadingTaskBatch(target, { ...mutation, forms: [...mutation.forms, { formId: "C03", upserts: [{ recordKind: "Knowledge", value: { bad: true } }], removeRowIds: [] }] }), /invalid_row/);
  assert.equal(target.draft.package.knowledge.length, 0);
  assert.throws(() => writeReadingTaskBatch(target, { ...mutation, forms: [{ formId: "C03", upserts: Array.from({ length: 101 }, () => mutation.forms[0]!.upserts[0]!), removeRowIds: [] }] }), /invalid_batch/);
});

test("task target starts as a truthful empty draft with all fourteen existing forms", () => {
  for (const mode of ["academic", "textbook", "novel"] as const) {
    const { pkg, input, target } = fixture(mode);
    assert.equal(target.draft.package.meta.completionLevel, "incomplete");
    assert.equal(target.draft.package.knowledge.length, 0);
    assert.equal(target.draft.package.studies.length, 0);
    assert.equal(target.draft.seal, null);
    assert.equal(checkReadingTaskTarget(target).valid, false);
    assert.equal(describeReadingTaskTarget(target).forms.length, 14);
    assert.equal(target.draft.package.meta.mode, mode);
    assert.equal(target.draft.package.meta.id, pkg.meta.id);
    assert.notEqual(target.draft.package.meta.id, input.identity.targetRef);
    assert.deepEqual(target.draft.package.sources, pkg.sources);
    assert.equal(Object.hasOwn(target.input, "assetBindings"), false);
    assert.equal(target.draft.package.meta.synthetic, true);
    input.profile.goal = "Changed after creation";
    assert.notEqual(target.input.profile.goal, input.profile.goal);
    assert.throws(() => { target.draft.package.meta.title = "Illegal edit"; }, TypeError);
  }
});

test("source reads expose only frozen scope and retain code-point whitespace and provenance", () => {
  const { input, pkg } = fixture();
  const source = structuredClone(pkg.sources[0]!);
  source.blocks[0]!.text = "A\u{1f600} B C";
  source.spans = [];
  const scoped = { ...input, overviewBlockIds: ["p1"], detailBlockIds: ["p1"] };
  const target = createReadingTaskTarget(scoped, [source], { packageId: pkg.meta.id, packageRevision: pkg.meta.revision });
  assert.equal(listReadingTaskSourceBlocks(target, { offset: 0, limit: 100 }).rows.length, 1);
  assert.throws(() => readReadingTaskSource(target, { sourceRef: source.id, blockId: "p2", offset: 0, limit: 100 }), /block_not_authorised/);
  const first = readReadingTaskSource(target, { sourceRef: source.id, blockId: "p1", offset: 1, limit: 2 });
  assert.equal(first.text, "\u{1f600} ");
  assert.equal(first.nextOffset, 3);
  assert.equal(first.sourceVersion, source.version);
  assert.throws(() => readReadingTaskSource(target, { sourceRef: source.id, blockId: "p1", offset: 0, limit: 8193 }), /invalid_page/);
  const mutation = { mutationId: "span.one", expectedRevision: 1, sourceRef: source.id, blockId: "p1", spanId: "span.new", start: 1, end: 2 };
  const next = addReadingTaskSourceSpan(target, mutation);
  assert.equal(next.span.exactQuote, "\u{1f600}");
  assert.equal(next.span.prefix, "A");
  assert.equal(next.span.suffix, " B C");
  assert.equal(next.target.draft.revision, 2);
  assert.equal(addReadingTaskSourceSpan(next.target, mutation).duplicate, true);
  assert.throws(() => addReadingTaskSourceSpan(next.target, { ...mutation, end: 3 }), /mutation_conflict/);
  assert.equal(target.draft.package.sources[0]!.spans.length, 0);
});

test("bad source bindings, absent selected blocks and required gap grants fail without widening scope", () => {
  const { input, pkg } = fixture();
  const candidate = { packageId: pkg.meta.id, packageRevision: pkg.meta.revision };
  assert.throws(() => createReadingTaskTarget({ ...input, sourceVersions: [{ sourceRef: pkg.sources[0]!.id, version: "wrong" }] }, pkg.sources, candidate), /source_invalid/);
  assert.throws(() => createReadingTaskTarget({ ...input, detailBlockIds: ["missing"] }, pkg.sources, candidate), /block_not_authorised/);
  assert.throws(() => createReadingTaskTarget({ ...input, overviewBlockIds: ["p1", "p1"] }, pkg.sources, candidate), /scope_invalid/);
  assert.throws(() => createReadingTaskTarget({ ...input, allowedGapBlockIds: ["p1"] }, pkg.sources, candidate), /required_gap/);
  assert.throws(() => createReadingTaskTarget({ ...input, allowedGapBlockIds: ["unselected"] }, pkg.sources, candidate), /scope_invalid/);
  assert.throws(() => createReadingTaskTarget(input, pkg.sources, { ...candidate, packageRevision: 0 }), /candidate_identity_invalid/);
});

test("details keep host world identities and form writes reuse the existing immutable revision authority", () => {
  const { pkg, target } = fixture();
  const details = { mutationId: "details.one", expectedRevision: 1, title: "A real title", description: "Description", worldEntries: [{ worldId: "source", entrySceneId: "intro" }] };
  const configured = configureReadingTaskTarget(target, details);
  assert.equal(configured.target.draft.revision, 2);
  assert.equal(configureReadingTaskTarget(configured.target, details).duplicate, true);
  assert.throws(() => configureReadingTaskTarget(target, { ...details, worldEntries: [{ worldId: "invented", entrySceneId: "intro" }] }), /invalid_details/);
  const mutation = { mutationId: "row.one", expectedRevision: 2, formId: "C03" as const, upserts: [{ recordKind: "Knowledge", value: pkg.knowledge[0]! }], removeRowIds: [] };
  const result = writeReadingTaskForm(configured.target, mutation);
  assert.equal(result.target.draft.revision, 3);
  assert.equal(writeReadingTaskForm(result.target, mutation).duplicate, true);
  assert.equal(readReadingTaskForm(result.target, "C03", { expectedRevision: 3, offset: 0, limit: 1 }).rows.length, 1);
  assert.throws(() => configureReadingTaskTarget(result.target, { ...details, mutationId: "row.one", expectedRevision: 3 }), /mutation_conflict/);
  assert.equal(target.draft.package.knowledge.length, 0);
});

test("seal performs the original full validation and freezes one final target revision", () => {
  const { pkg, target } = fixture();
  assert.throws(() => sealReadingTaskTarget(target, { mutationId: "seal.early", expectedRevision: 1, completionLevel: "complete" }), /seal_rejected/);
  let next = target;
  const original = createReadingFormDraft(pkg);
  for (const form of describeReadingForms(pkg)) {
    const rows = readReadingFormRows(original, form.id, { expectedRevision: 1, offset: 0, limit: 100 }).rows;
    if (!rows.length) continue;
    next = writeReadingTaskForm(next, { mutationId: `write.${form.id}`, expectedRevision: next.draft.revision,
      formId: form.id, upserts: rows, removeRowIds: [] }).target;
  }
  assert.equal(checkReadingTaskTarget(next).valid, true);
  const command = { mutationId: "seal.final", expectedRevision: next.draft.revision, completionLevel: "complete" as const };
  const sealed = sealReadingTaskTarget(next, command);
  assert.equal(sealed.target.draft.seal?.packageId, pkg.meta.id);
  assert.equal(sealed.target.draft.seal?.draftRevision, next.draft.revision + 1);
  assert.equal(sealReadingTaskTarget(sealed.target, command).duplicate, true);
  assert.throws(() => writeReadingTaskForm(sealed.target, { mutationId: "late", expectedRevision: sealed.target.draft.revision,
    formId: "C03", upserts: [{ recordKind: "Knowledge", value: pkg.knowledge[0]! }], removeRowIds: [] }), /sealed/);
  assert.throws(() => addReadingTaskSourceSpan(sealed.target, { mutationId: "late.span", expectedRevision: sealed.target.draft.revision,
    sourceRef: pkg.sources[0]!.id, blockId: "p1", spanId: "late.span.ref", start: 0, end: 1 }), /sealed/);
});
