import { describeReadingForms, readReadingFormRows, writeReadingFormRows, type ReadingFormDraft, type ReadingFormId, type ReadingFormMutation } from "./forms.js";
import { applyQuestionTaskAnswerMutation, type QuestionTaskTarget } from "./question-target.js";
import { projectReadingQuestionContext, questionCorrectionNewIdPrefix, questionCorrectionWritableIds, validateQuestionCorrectionScope, validateReadingCorrectionCandidate } from "./questions.js";
import { getRecordIndex, isPlainObject } from "./records.js";
import { readingAnswerSchema, type JsonSchema } from "./schema.js";
import { getSemanticDependents, referencedIds } from "./selectors.js";
import { canonicalReadingJson } from "./json.js";
import type { ReadingAnswer, ReadingPackage } from "./types.js";
import type { ReadingTargetMutationIdentity } from "./task-target.js";
import { validateSchema } from "./validation.js";

type Candidate = NonNullable<ReadingAnswer["correctionCandidate"]>;
const blocked = () => new Error("question_correction.scope_blocked");
function candidateFor(target: QuestionTaskTarget, baseline: ReadingPackage): Candidate {
  const candidate = target.answer?.correctionCandidate;
  if (!target.question.outputTargets.includes("correction") || baseline.meta.id !== target.question.packageId || baseline.meta.revision !== target.question.packageRevision) throw blocked();
  if (!candidate) throw new Error("question_correction.candidate_required");
  if (validateQuestionCorrectionScope(candidate, target.question, baseline).length) throw blocked();
  return candidate;
}
const draftFor = (target: QuestionTaskTarget, candidate: Candidate): ReadingFormDraft => ({ revision: target.revision, package: candidate.package, mutations: [], seal: null });
function visibleRows(target: QuestionTaskTarget, baseline: ReadingPackage, candidate: Candidate): Set<string> {
  const allowed = questionCorrectionWritableIds(baseline, target.question), original = getRecordIndex(baseline), prefix = questionCorrectionNewIdPrefix(target.question);
  for (const id of getRecordIndex(candidate.package).keys()) if (id.startsWith(prefix) && !original.has(id)) allowed.add(id);
  return allowed;
}

export function beginQuestionCorrection(target: QuestionTaskTarget, mutation: ReadingTargetMutationIdentity, baseline: ReadingPackage) {
  if (!isPlainObject(mutation) || Object.keys(mutation).sort().join(",") !== "expectedRevision,mutationId") throw new Error("question_correction.invalid_mutation");
  if (!target.question.outputTargets.includes("correction") || baseline.meta.id !== target.question.packageId || baseline.meta.revision !== target.question.packageRevision) throw blocked();
  return applyQuestionTaskAnswerMutation(target, "correction_begin", mutation, answer => {
    if (answer.correctionCandidate) throw new Error("question_correction.already_started");
    const pkg = { ...structuredClone(baseline), meta: { ...structuredClone(baseline.meta), revision: baseline.meta.revision + 1 } };
    return { ...answer, correctionCandidate: { baselineRevision: baseline.meta.revision, changedRefs: [], updatedRefs: [], unchangedProofs: [], package: pkg } };
  });
}

export function describeQuestionCorrectionForm(target: QuestionTaskTarget, baseline: ReadingPackage, formId: ReadingFormId) {
  const candidate = candidateFor(target, baseline), draft = draftFor(target, candidate);
  const description = describeReadingForms(candidate.package).find(form => form.id === formId);
  if (!description) throw new Error("reading_form.mode_mismatch");
  const page = readReadingFormRows(draft, formId, { expectedRevision: target.revision, offset: 0, limit: 1 }, visibleRows(target, baseline, candidate));
  return { ...description, rowCount: page.total, revision: target.revision, newIdPrefix: questionCorrectionNewIdPrefix(target.question) };
}

export function readQuestionCorrectionForm(target: QuestionTaskTarget, baseline: ReadingPackage, request: { formId: ReadingFormId; expectedRevision: number; offset: number; limit: number }) {
  const candidate = candidateFor(target, baseline);
  return readReadingFormRows(draftFor(target, candidate), request.formId, request, visibleRows(target, baseline, candidate));
}

function inputIds(value: unknown): string[] {
  if (Array.isArray(value)) return value.flatMap(inputIds);
  if (!isPlainObject(value)) return [];
  return [...(typeof value.id === "string" ? [value.id] : []), ...Object.values(value).flatMap(inputIds)];
}

export function writeQuestionCorrectionForm(target: QuestionTaskTarget, mutation: ReadingFormMutation, baseline: ReadingPackage) {
  return applyQuestionTaskAnswerMutation(target, "correction_form", mutation, answer => {
    const candidate = candidateFor(target, baseline), allowed = questionCorrectionWritableIds(baseline, target.question), original = getRecordIndex(baseline);
    const prefix = questionCorrectionNewIdPrefix(target.question), visible = new Set(getRecordIndex(projectReadingQuestionContext(baseline, target.question)).keys());
    const owned = (id: string) => allowed.has(id) || id.startsWith(prefix) && !original.has(id);
    if (!Array.isArray(mutation.upserts) || !Array.isArray(mutation.removeRowIds) || mutation.removeRowIds.some(id => !owned(id))
      || inputIds(mutation.upserts).some(id => !owned(id)) || referencedIds(mutation.upserts).some(id => !allowed.has(id) && !(id.startsWith(prefix) && !original.has(id)) && !visible.has(id))) throw blocked();
    const next = writeReadingFormRows(draftFor(target, candidate), mutation).draft.package;
    const correctionCandidate = { ...candidate, package: next };
    if (validateQuestionCorrectionScope(correctionCandidate, target.question, baseline).length) throw blocked();
    return { ...answer, correctionCandidate };
  });
}

export function writeQuestionCorrectionMetadata(target: QuestionTaskTarget, mutation: ReadingTargetMutationIdentity & { patch: Record<string, unknown> }, baseline: ReadingPackage) {
  if (!isPlainObject(mutation) || Object.keys(mutation).sort().join(",") !== "expectedRevision,mutationId,patch" || !isPlainObject(mutation.patch) || !Object.keys(mutation.patch).length) throw new Error("question_correction.invalid_mutation");
  const candidateSchema = readingAnswerSchema.properties?.correctionCandidate?.anyOf?.find(rule => rule.type === "object");
  const schema: JsonSchema = { type: "object", properties: Object.fromEntries(Object.entries(candidateSchema?.properties ?? {}).filter(([key]) => ["changedRefs", "updatedRefs", "unchangedProofs"].includes(key))),
    additionalProperties: false, $defs: readingAnswerSchema.$defs ?? {} };
  if (validateSchema(mutation.patch, schema).length) throw new Error("question_correction.invalid_metadata");
  return applyQuestionTaskAnswerMutation(target, "correction_metadata", mutation, answer => {
    const candidate = candidateFor(target, baseline), correctionCandidate = { ...candidate, ...structuredClone(mutation.patch) };
    if (validateQuestionCorrectionScope(correctionCandidate, target.question, baseline).length) throw blocked();
    return { ...answer, correctionCandidate };
  });
}

export function checkQuestionCorrection(target: QuestionTaskTarget, baseline: ReadingPackage) {
  const candidate = candidateFor(target, baseline);
  return validateReadingCorrectionCandidate(candidate, target.question, baseline);
}

export function readQuestionCorrectionClosure(target: QuestionTaskTarget, baseline: ReadingPackage, request: { expectedRevision: number; offset: number; limit: number }) {
  const candidate = candidateFor(target, baseline);
  if (request.expectedRevision !== target.revision) throw new Error("question_target.revision_conflict");
  if (!Number.isSafeInteger(request.offset) || request.offset < 0 || !Number.isSafeInteger(request.limit) || request.limit < 1 || request.limit > 100) throw new Error("question_target.invalid_page");
  const original = getRecordIndex(baseline), next = getRecordIndex(candidate.package);
  const changed = [...new Set([...original.keys(), ...next.keys()])].filter(id => canonicalReadingJson(original.get(id)?.value ?? null) !== canonicalReadingJson(next.get(id)?.value ?? null));
  const all = [...changed.map(id => ({ id, role: "changed" })), ...getSemanticDependents(baseline, changed).map(id => ({ id, role: "dependent" }))];
  if (request.offset > all.length) throw new Error("question_target.invalid_page");
  const end = Math.min(all.length, request.offset + request.limit);
  return { revision: target.revision, rows: all.slice(request.offset, end), nextOffset: end < all.length ? end : null, total: all.length };
}
