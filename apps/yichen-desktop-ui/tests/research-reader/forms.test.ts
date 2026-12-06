import assert from "node:assert/strict";
import test from "node:test";
import { createDemoPackage, createReadingFormDraft, describeReadingForms, readReadingFormRows, writeReadingFormRows, sealReadingFormDraft, checkReadingFormDraft, type ReadingFormMutation } from "../../../../components/system/yichen.research_reader/frontend/domain/index.js";

test("each mode exposes exactly the shared eight, its own one, and the five presentation forms", () => {
  for (const mode of ["academic", "textbook", "novel"] as const) {
    const forms = describeReadingForms(createDemoPackage(mode));
    assert.equal(forms.length, 14); assert.equal(new Set(forms.map(form => form.id)).size, 14);
    assert.deepEqual(forms.slice(0, 8).map(form => form.id), ["C01", "C02", "C03", "C04", "C05", "C06", "C07", "C08"]);
    assert.equal(forms[8]!.id, mode === "academic" ? "A01" : mode === "textbook" ? "T01" : "N01");
    assert.deepEqual(forms.slice(9).map(form => form.id), ["V01", "V02", "V03", "P01", "P02"]);
    assert.deepEqual(forms.find(form => form.id === "C01")!.recordKinds, ["Overview", "Unit"]);
  }
});

test("form reads are bounded, revision-pinned copies and schema descriptions cannot mutate the validator", () => {
  const draft = createReadingFormDraft(createDemoPackage());
  const first = readReadingFormRows(draft, "C03", { expectedRevision: 1, offset: 0, limit: 2 });
  assert.equal(first.rows.length, 2); assert.equal(first.nextOffset, 2);
  first.rows[0]!.value = null;
  assert.notEqual(readReadingFormRows(draft, "C03", { expectedRevision: 1, offset: 0, limit: 1 }).rows[0]!.value, null);
  assert.throws(() => readReadingFormRows(draft, "C03", { expectedRevision: 2, offset: 0, limit: 1 }), /revision_conflict/);
  assert.throws(() => readReadingFormRows(draft, "C03", { expectedRevision: 1, offset: 0, limit: 101 }), /invalid_page/);
  const descriptions = describeReadingForms(draft.package); descriptions[0]!.schema.$defs = {};
  assert.equal(checkReadingFormDraft(draft).valid, true);
});

test("form mutation replay is exact, stale or conflicting mutations do not change the prior draft", () => {
  const original = createDemoPackage(); const draft = createReadingFormDraft(original);
  const value = { ...original.knowledge[0]!, label: "A changed label" };
  const mutation: ReadingFormMutation = { mutationId: "mutation-one", expectedRevision: 1, formId: "C03", upserts: [{ recordKind: "Knowledge", value }], removeRowIds: [] };
  const result = writeReadingFormRows(draft, mutation);
  assert.equal(result.draft.revision, 2); assert.equal(result.draft.package.knowledge[0]!.label, "A changed label");
  assert.equal(draft.package.knowledge[0]!.label, original.knowledge[0]!.label);
  assert.equal(writeReadingFormRows(result.draft, mutation).duplicate, true);
  assert.throws(() => writeReadingFormRows(result.draft, { ...mutation, upserts: [{ recordKind: "Knowledge", value: original.knowledge[0]! }] }), /mutation_conflict/);
  assert.throws(() => writeReadingFormRows(result.draft, { ...mutation, mutationId: "new-mutation" }), /revision_conflict/);
  assert.throws(() => writeReadingFormRows(draft, { ...mutation, formId: "C02" }), /invalid_row/);
  assert.equal(result.draft.revision, 2);
});

test("draft forward references are allowed, but seal performs full checks without a prior check call", () => {
  const original = createDemoPackage(); const draft = createReadingFormDraft(original);
  const mutation: ReadingFormMutation = { mutationId: "forward-ref", expectedRevision: 1, formId: "C04", upserts: [{ recordKind: "Relation", value: { ...original.relations[0]!, toRef: "not-yet-created" } }], removeRowIds: [] };
  const pending = writeReadingFormRows(draft, mutation).draft;
  assert.equal(checkReadingFormDraft(pending).valid, false);
  assert.throws(() => sealReadingFormDraft(pending), /seal_rejected/);
  const sealed = sealReadingFormDraft(draft);
  assert.deepEqual(sealed.seal, { draftRevision: 1, packageId: original.meta.id, packageRevision: 1 });
  assert.throws(() => writeReadingFormRows(sealed, mutation), /sealed/);
  assert.throws(() => { sealed.package.knowledge[0]!.label = "Illegal in-memory edit"; }, TypeError);
  assert.equal(sealed.package.knowledge[0]!.label, original.knowledge[0]!.label);
});

test("mode form writes are strict and do not accept arbitrary metadata, scripts or wrong mode rows", () => {
  const original = createDemoPackage(); const draft = createReadingFormDraft(original);
  const base: ReadingFormMutation = { mutationId: "strict-row", expectedRevision: 1, formId: "A01", upserts: [{ recordKind: "ModeDetail", value: original.modeDetails[0]! }], removeRowIds: [] };
  assert.throws(() => writeReadingFormRows(draft, { ...base, upserts: [{ recordKind: "ModeDetail", value: createDemoPackage("novel").modeDetails[0]! }] }), /mode_mismatch/);
  assert.throws(() => writeReadingFormRows(draft, { ...base, upserts: [{ recordKind: "ModeDetail", value: { ...original.modeDetails[0]!, script: "execute" } }] }), /invalid_row/);
  assert.throws(() => writeReadingFormRows(draft, { ...base, formId: "T01" }), /mode_mismatch/);
  assert.throws(() => writeReadingFormRows(draft, { ...base, owner: "forged" } as ReadingFormMutation), /invalid_mutation/);
});
