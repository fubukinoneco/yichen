import { MAX_FORM_DRAFT_BYTES, MAX_FORM_MUTATION_BYTES, MAX_FORM_PAGE_BYTES, MAX_FORM_RECEIPT_BODY_BYTES } from "./forms.js";
import { canonicalReadingJson } from "./json.js";
import { projectReadingQuestionContext, validateReadingAnswer, validateReadingQuestion } from "./questions.js";
import { isPlainObject } from "./records.js";
import { readingAnswerSchema, readingQuestionSchema, type JsonSchema } from "./schema.js";
import { readScopedTaskSource, type ReadingTargetMutationIdentity } from "./task-target.js";
import type { FrozenQuestionContext, ReadingAnswer, ReadingPackage } from "./types.js";
import { validateSchema } from "./validation.js";
import { questionAnswerWireBytes } from "./question-correction-wire.js";

export type QuestionAnswerSection = "answerBlocks" | "newEvidenceRows" | "optionalSceneRows" | "optionalChoiceRows" | "optionalSlideRows" | "optionalPresenterRows" | "optionalReferenceRows";
export interface QuestionTaskTarget {
  question: FrozenQuestionContext;
  revision: number;
  answer: ReadingAnswer | null;
  mutations: { mutationId: string; body: string; revision: number }[];
  seal: { revision: number; answerId: string; answerRevision: number } | null;
}
export interface QuestionAnswerMutation extends ReadingTargetMutationIdentity { answer: ReadingAnswer }
export interface QuestionAnswerRowsMutation extends ReadingTargetMutationIdentity { section: QuestionAnswerSection; upserts: unknown[]; removeRowIds: string[] }
export interface QuestionAnswerSealMutation extends ReadingTargetMutationIdentity { completionLevel: "complete" | "usable_with_gaps" }
export type QuestionMetadataListField = "semanticDependencies" | "knowledgeRefs" | "assumptions" | "unresolvedPoints" | "relatedUnitIds" | "suggestedNextActions" | "correctionChanges" | "correctionChangedRefs" | "correctionUpdatedRefs" | "correctionUnchangedProofs";
export type QuestionMetadataField = QuestionMetadataListField | "visibility" | "sourceCheckLevel" | "completionLevel" | "sceneEntryId" | "slideEntryId";
export interface QuestionMetadataMutation extends ReadingTargetMutationIdentity { patch: Record<string, unknown> }
export interface QuestionMetadataListMutation extends ReadingTargetMutationIdentity { field: QuestionMetadataListField; start: number; deleteCount: number; items: unknown[] }
export interface QuestionPriorAnswerInput { question: FrozenQuestionContext; answer: ReadingAnswer }
export type QuestionPriorAnswerSection = "summary" | "answerBlocks" | "newEvidenceRows" | "assumptions" | "unresolvedPoints" | "suggestedNextActions";

const id = (value: unknown): value is string => typeof value === "string" && /^[a-zA-Z][a-zA-Z0-9_.:-]{0,127}$/u.test(value);
const size = (value: unknown) => new TextEncoder().encode(canonicalReadingJson(value)).byteLength;
function immutable<T>(value: T): T {
  if (value !== null && typeof value === "object") {
    for (const child of Object.values(value)) immutable(child);
    Object.freeze(value);
  }
  return value;
}

/** This is one Q01-bound business draft, not a file grant or an accepted answer. */
export function createQuestionTaskTarget(question: FrozenQuestionContext, baseline: ReadingPackage, priorAnswers: readonly ReadingAnswer[] = []): QuestionTaskTarget {
  const issues = validateReadingQuestion(question, baseline, priorAnswers);
  if (issues.length) throw new Error(`question_target.invalid_context:${issues[0]!.code}`);
  return immutable({ question: structuredClone(question), revision: 1, answer: null, mutations: [], seal: null });
}

function priorAnswerInScope(question: FrozenQuestionContext, prior: QuestionPriorAnswerInput): boolean {
  const context = prior.question, answer = prior.answer;
  const allowed = new Set(question.authorisedBlockIds);
  return question.selectedPriorAnswerRefs.includes(answer.id) && context.packageId === question.packageId && context.packageRevision === question.packageRevision
    && context.worldId === question.worldId && context.routeId === question.routeId && context.revealBoundary <= question.revealBoundary
    && context.authorisedBlockIds.every(blockId => allowed.has(blockId))
    && answer.questionRef === context.requestRef && answer.targetRef === context.targetRef && answer.packageId === context.packageId
    && answer.packageRevision === context.packageRevision && answer.worldId === context.worldId && answer.visibility.minReveal <= question.revealBoundary
    && (!answer.visibility.routes.length || answer.visibility.routes.includes(question.routeId));
}

/** Freeze the selected answers with their original disclosure authority, not just a low answer visibility number. */
export function validateQuestionPriorAnswerInputs(question: FrozenQuestionContext, baseline: ReadingPackage, input: unknown): QuestionPriorAnswerInput[] {
  if (validateSchema(question, readingQuestionSchema).length || !Array.isArray(input) || input.length > 32) throw new Error("question_target.invalid_prior_answers");
  const selected: QuestionPriorAnswerInput[] = [];
  for (const value of input) {
    if (!isPlainObject(value) || Object.keys(value).sort().join(",") !== "answer,question"
      || validateSchema(value.question, readingQuestionSchema).length || validateSchema(value.answer, readingAnswerSchema).length) throw new Error("question_target.invalid_prior_answer");
    const prior = value as unknown as QuestionPriorAnswerInput;
    if (!priorAnswerInScope(question, prior)) throw new Error("question_target.prior_answer_out_of_scope");
    // Older selected-answer chains are not implicitly fetched. All other original Q01/Q02 rules still apply.
    const targets = prior.question.outputTargets.filter(output => output !== "correction");
    const context: FrozenQuestionContext = { ...prior.question, selectedPriorAnswerRefs: [], outputTargets: targets.length ? targets : ["explanation"] };
    const answer = { ...prior.answer, correctionCandidate: null };
    if (validateReadingAnswer(answer, context, baseline).length) throw new Error("question_target.invalid_prior_answer");
    selected.push({ question: structuredClone(prior.question), answer: structuredClone(answer) });
  }
  if (size(selected) > MAX_FORM_RECEIPT_BODY_BYTES || new Set(selected.map(value => value.answer.id)).size !== selected.length || selected.length !== question.selectedPriorAnswerRefs.length) throw new Error("question_target.prior_answer_scope_mismatch");
  return immutable(selected);
}

export function readQuestionPriorAnswer(question: FrozenQuestionContext, priorAnswers: readonly QuestionPriorAnswerInput[], request: {
  answerId: string; section: QuestionPriorAnswerSection; offset: number; limit: number;
}) {
  const prior = priorAnswers.find(value => value.answer.id === request.answerId);
  if (!prior || !priorAnswerInScope(question, prior)) throw new Error("question_target.prior_answer_out_of_scope");
  if (!Number.isSafeInteger(request.offset) || request.offset < 0 || !Number.isSafeInteger(request.limit) || request.limit < 1 || request.limit > 100) throw new Error("question_target.invalid_page");
  const answer = prior.answer;
  if (request.section === "summary") return { id: answer.id, revision: answer.revision, questionText: prior.question.questionText, completionLevel: answer.completionLevel,
    sourceCheckLevel: answer.sourceCheckLevel, bodyCount: answer.answerBlocks.length, evidenceCount: answer.newEvidenceRows.length,
    assumptionCount: answer.assumptions.length, unresolvedCount: answer.unresolvedPoints.length, nextActionCount: answer.suggestedNextActions.length,
    hasCorrectionProposal: answer.correctionProposal !== null, hasCorrectionCandidate: answer.correctionCandidate !== null };
  const all = request.section === "answerBlocks" ? answer.answerBlocks : request.section === "newEvidenceRows" ? answer.newEvidenceRows
    : request.section === "assumptions" ? answer.assumptions : request.section === "unresolvedPoints" ? answer.unresolvedPoints
      : request.section === "suggestedNextActions" ? answer.suggestedNextActions : null;
  if (!all) throw new Error("question_target.invalid_section");
  if (request.offset > all.length) throw new Error("question_target.invalid_page");
  const rows: unknown[] = [];
  for (const value of all.slice(request.offset, request.offset + request.limit)) {
    if (size([...rows, value]) > MAX_FORM_PAGE_BYTES) { if (!rows.length) throw new Error("question_target.row_too_large"); break; }
    rows.push(value);
  }
  const next = request.offset + rows.length;
  return { answerId: answer.id, section: request.section, rows: structuredClone(rows), nextOffset: next < all.length ? next : null, total: all.length };
}

function mutationBody(target: QuestionTaskTarget, operation: string, mutation: ReadingTargetMutationIdentity): string | null {
  if (!isPlainObject(mutation) || !id(mutation.mutationId) || !Number.isSafeInteger(mutation.expectedRevision) || mutation.expectedRevision < 1) throw new Error("question_target.invalid_mutation");
  const body = canonicalReadingJson({ operation, ...mutation });
  if (new TextEncoder().encode(body).byteLength > MAX_FORM_MUTATION_BYTES) throw new Error("question_target.mutation_too_large");
  const prior = target.mutations.find(value => value.mutationId === mutation.mutationId);
  if (prior) {
    if (prior.body !== body) throw new Error("question_target.mutation_conflict");
    return null;
  }
  if (target.seal) throw new Error("question_target.sealed");
  if (target.revision !== mutation.expectedRevision) throw new Error("question_target.revision_conflict");
  return body;
}

function nextAnswer(target: QuestionTaskTarget, answer: ReadingAnswer, mutationId: string, body: string): QuestionTaskTarget {
  if (validateSchema(answer, readingAnswerSchema).length || questionAnswerWireBytes(answer) > MAX_FORM_DRAFT_BYTES) throw new Error("question_target.invalid_shape");
  const question = target.question;
  if (answer.questionRef !== question.requestRef || answer.targetRef !== question.targetRef || answer.packageId !== question.packageId
    || answer.packageRevision !== question.packageRevision || answer.worldId !== question.worldId) throw new Error("question_target.binding_mismatch");
  if (target.answer && (answer.id !== target.answer.id || answer.revision !== target.answer.revision)) throw new Error("question_target.answer_identity_changed");
  const revision = target.revision + 1;
  const mutations = [...target.mutations, { mutationId, body, revision }];
  if (mutations.length > 512 || size(mutations) > MAX_FORM_RECEIPT_BODY_BYTES) throw new Error("question_target.mutation_history_limit");
  return immutable({ question: target.question, revision, answer: structuredClone(answer), mutations, seal: null });
}

/** All bounded field and correction tools share the original Q02 revision and idempotency journal. */
export function applyQuestionTaskAnswerMutation(target: QuestionTaskTarget, operation: string, mutation: ReadingTargetMutationIdentity,
  transform: (answer: ReadingAnswer) => ReadingAnswer): { target: QuestionTaskTarget; duplicate: boolean } {
  const body = mutationBody(target, operation, mutation);
  if (body === null) return { target, duplicate: true };
  if (!target.answer) throw new Error("question_target.answer_required");
  return { target: nextAnswer(target, transform(target.answer), mutation.mutationId, body), duplicate: false };
}

const metadataFields = ["visibility", "semanticDependencies", "knowledgeRefs", "sourceCheckLevel", "completionLevel", "assumptions", "unresolvedPoints",
  "relatedUnitIds", "suggestedNextActions", "sceneEntryId", "slideEntryId", "correctionProposal"] as const;

export function writeQuestionTaskMetadata(target: QuestionTaskTarget, mutation: QuestionMetadataMutation) {
  if (!isPlainObject(mutation) || Object.keys(mutation).sort().join(",") !== "expectedRevision,mutationId,patch" || !isPlainObject(mutation.patch)
    || Object.keys(mutation.patch).length < 1) throw new Error("question_target.invalid_metadata");
  const schema: JsonSchema = { type: "object", properties: Object.fromEntries(Object.entries(readingAnswerSchema.properties ?? {}).filter(([key]) => metadataFields.some(field => field === key))),
    additionalProperties: false, $defs: readingAnswerSchema.$defs ?? {} };
  if (validateSchema(mutation.patch, schema).length) throw new Error("question_target.invalid_metadata");
  return applyQuestionTaskAnswerMutation(target, "metadata", mutation, answer => ({ ...answer, ...structuredClone(mutation.patch) }));
}

function metadataValue(answer: ReadingAnswer, field: QuestionMetadataField): unknown {
  if (field === "correctionChanges") return answer.correctionProposal?.changes ?? [];
  if (field === "correctionChangedRefs") return answer.correctionCandidate?.changedRefs ?? [];
  if (field === "correctionUpdatedRefs") return answer.correctionCandidate?.updatedRefs ?? [];
  if (field === "correctionUnchangedProofs") return answer.correctionCandidate?.unchangedProofs ?? [];
  return new Map(Object.entries(answer)).get(field);
}

export function readQuestionTaskMetadata(target: QuestionTaskTarget, request: { field: QuestionMetadataField; expectedRevision: number; offset: number; limit: number }) {
  if (!target.answer) throw new Error("question_target.answer_required");
  if (request.expectedRevision !== target.revision) throw new Error("question_target.revision_conflict");
  if (!metadataFields.some(field => field === request.field) && !["correctionChanges", "correctionChangedRefs", "correctionUpdatedRefs", "correctionUnchangedProofs"].includes(request.field)
    || !Number.isSafeInteger(request.offset) || request.offset < 0 || !Number.isSafeInteger(request.limit) || request.limit < 1 || request.limit > 100) throw new Error("question_target.invalid_page");
  const value = metadataValue(target.answer, request.field);
  if (!Array.isArray(value)) {
    if (request.offset !== 0 || value === undefined || size(value) > MAX_FORM_PAGE_BYTES) throw new Error("question_target.invalid_page");
    return { revision: target.revision, field: request.field, value: structuredClone(value), rows: [], nextOffset: null, total: 1 };
  }
  if (request.offset > value.length) throw new Error("question_target.invalid_page");
  const rows: unknown[] = [];
  for (const item of value.slice(request.offset, request.offset + request.limit)) {
    if (size([...rows, item]) > MAX_FORM_PAGE_BYTES) { if (!rows.length) throw new Error("question_target.row_too_large"); break; }
    rows.push(item);
  }
  const next = request.offset + rows.length;
  return { revision: target.revision, field: request.field, value: null, rows: structuredClone(rows), nextOffset: next < value.length ? next : null, total: value.length };
}

export function writeQuestionTaskMetadataList(target: QuestionTaskTarget, mutation: QuestionMetadataListMutation) {
  if (!isPlainObject(mutation) || Object.keys(mutation).sort().join(",") !== "deleteCount,expectedRevision,field,items,mutationId,start"
    || !["semanticDependencies", "knowledgeRefs", "assumptions", "unresolvedPoints", "relatedUnitIds", "suggestedNextActions", "correctionChanges", "correctionChangedRefs", "correctionUpdatedRefs", "correctionUnchangedProofs"].includes(mutation.field)
    || !Number.isSafeInteger(mutation.start) || mutation.start < 0 || !Number.isSafeInteger(mutation.deleteCount) || mutation.deleteCount < 0 || mutation.deleteCount > 100
    || !Array.isArray(mutation.items) || mutation.items.length > 100 || mutation.items.length + mutation.deleteCount < 1) throw new Error("question_target.invalid_metadata");
  return applyQuestionTaskAnswerMutation(target, "metadata_list", mutation, answer => {
    const current = metadataValue(answer, mutation.field);
    if (!Array.isArray(current) || mutation.start > current.length || mutation.start + mutation.deleteCount > current.length) throw new Error("question_target.invalid_page");
    const values = [...current.slice(0, mutation.start), ...structuredClone(mutation.items), ...current.slice(mutation.start + mutation.deleteCount)];
    if (mutation.field === "correctionChanges") return { ...answer, correctionProposal: { changes: values as NonNullable<ReadingAnswer["correctionProposal"]>["changes"] } };
    if (["correctionChangedRefs", "correctionUpdatedRefs", "correctionUnchangedProofs"].includes(mutation.field)) {
      if (!answer.correctionCandidate) throw new Error("question_correction.candidate_required");
      const field = mutation.field === "correctionChangedRefs" ? "changedRefs" : mutation.field === "correctionUpdatedRefs" ? "updatedRefs" : "unchangedProofs";
      return { ...answer, correctionCandidate: { ...answer.correctionCandidate, ...Object.fromEntries([[field, values]]) } };
    }
    return { ...answer, ...Object.fromEntries([[mutation.field, values]]) };
  });
}

export function writeQuestionTaskAnswer(target: QuestionTaskTarget, mutation: QuestionAnswerMutation): { target: QuestionTaskTarget; duplicate: boolean } {
  if (!isPlainObject(mutation) || Object.keys(mutation).sort().join(",") !== "answer,expectedRevision,mutationId") throw new Error("question_target.invalid_mutation");
  const body = mutationBody(target, "answer", mutation);
  if (body === null) return { target, duplicate: true };
  if (mutation.answer.correctionCandidate !== null) throw new Error("question_correction.use_bound_tools");
  const answer = target.answer?.correctionCandidate ? { ...mutation.answer, correctionCandidate: target.answer.correctionCandidate } : mutation.answer;
  return { target: nextAnswer(target, answer, mutation.mutationId, body), duplicate: false };
}

function sectionRows(answer: ReadingAnswer, section: QuestionAnswerSection): unknown[] {
  switch (section) {
    case "answerBlocks": return answer.answerBlocks;
    case "newEvidenceRows": return answer.newEvidenceRows;
    case "optionalSceneRows": return answer.optionalSceneRows;
    case "optionalChoiceRows": return answer.optionalChoiceRows;
    case "optionalSlideRows": return answer.optionalSlideRows;
    case "optionalPresenterRows": return answer.optionalPresenterRows;
    case "optionalReferenceRows": return answer.optionalReferenceRows;
  }
}

function sectionSchema(section: QuestionAnswerSection): JsonSchema {
  const properties = readingAnswerSchema.properties;
  const selected = section === "answerBlocks" ? properties?.answerBlocks : section === "newEvidenceRows" ? properties?.newEvidenceRows
    : section === "optionalSceneRows" ? properties?.optionalSceneRows : section === "optionalChoiceRows" ? properties?.optionalChoiceRows
      : section === "optionalSlideRows" ? properties?.optionalSlideRows : section === "optionalPresenterRows" ? properties?.optionalPresenterRows
        : section === "optionalReferenceRows" ? properties?.optionalReferenceRows : undefined;
  if (!selected?.items) throw new Error("question_target.invalid_section");
  return { ...selected.items, $defs: readingAnswerSchema.$defs ?? {} };
}

const rowId = (value: unknown) => {
  if (!isPlainObject(value) || !id(value.id)) throw new Error("question_target.row_id_required");
  return value.id;
};

export function readQuestionTaskRows(target: QuestionTaskTarget, request: { section: QuestionAnswerSection; expectedRevision: number; offset: number; limit: number }) {
  sectionSchema(request.section);
  if (request.expectedRevision !== target.revision) throw new Error("question_target.revision_conflict");
  if (!target.answer) throw new Error("question_target.answer_required");
  if (!Number.isSafeInteger(request.offset) || request.offset < 0 || !Number.isSafeInteger(request.limit) || request.limit < 1 || request.limit > 100) throw new Error("question_target.invalid_page");
  const all = sectionRows(target.answer, request.section);
  if (request.offset > all.length) throw new Error("question_target.invalid_page");
  const rows: unknown[] = [];
  for (const value of all.slice(request.offset, request.offset + request.limit)) {
    if (size([...rows, value]) > MAX_FORM_PAGE_BYTES) { if (!rows.length) throw new Error("question_target.row_too_large"); break; }
    rows.push(value);
  }
  const next = request.offset + rows.length;
  return { revision: target.revision, rows: structuredClone(rows), nextOffset: next < all.length ? next : null, total: all.length };
}

export function writeQuestionTaskRows(target: QuestionTaskTarget, mutation: QuestionAnswerRowsMutation): { target: QuestionTaskTarget; duplicate: boolean } {
  if (!isPlainObject(mutation) || Object.keys(mutation).sort().join(",") !== "expectedRevision,mutationId,removeRowIds,section,upserts"
    || !Array.isArray(mutation.upserts) || !Array.isArray(mutation.removeRowIds) || mutation.removeRowIds.some(value => !id(value))
    || mutation.upserts.length + mutation.removeRowIds.length < 1 || mutation.upserts.length + mutation.removeRowIds.length > 100) throw new Error("question_target.invalid_mutation");
  const schema = sectionSchema(mutation.section);
  for (const value of mutation.upserts) if (validateSchema(value, schema).length) throw new Error("question_target.invalid_row");
  const body = mutationBody(target, "rows", mutation);
  if (body === null) return { target, duplicate: true };
  if (!target.answer) throw new Error("question_target.answer_required");
  const ids = mutation.upserts.map(rowId);
  if (new Set(ids).size !== ids.length || new Set(mutation.removeRowIds).size !== mutation.removeRowIds.length || mutation.removeRowIds.some(value => ids.includes(value))) throw new Error("question_target.duplicate_row");
  const previous = sectionRows(target.answer, mutation.section);
  if (mutation.removeRowIds.some(value => !previous.some(row => rowId(row) === value))) throw new Error("question_target.row_missing");
  const rows = new Map(previous.filter(value => !mutation.removeRowIds.includes(rowId(value))).map(value => [rowId(value), value]));
  for (const value of mutation.upserts) rows.set(rowId(value), value);
  const answer = structuredClone(target.answer);
  const values = [...rows.values()];
  switch (mutation.section) {
    case "answerBlocks": answer.answerBlocks = values as ReadingAnswer["answerBlocks"]; break;
    case "newEvidenceRows": answer.newEvidenceRows = values as ReadingAnswer["newEvidenceRows"]; break;
    case "optionalSceneRows": answer.optionalSceneRows = values as ReadingAnswer["optionalSceneRows"]; break;
    case "optionalChoiceRows": answer.optionalChoiceRows = values as ReadingAnswer["optionalChoiceRows"]; break;
    case "optionalSlideRows": answer.optionalSlideRows = values as ReadingAnswer["optionalSlideRows"]; break;
    case "optionalPresenterRows": answer.optionalPresenterRows = values as ReadingAnswer["optionalPresenterRows"]; break;
    case "optionalReferenceRows": answer.optionalReferenceRows = values as ReadingAnswer["optionalReferenceRows"]; break;
  }
  return { target: nextAnswer(target, answer, mutation.mutationId, body), duplicate: false };
}

export function readQuestionTaskSource(target: QuestionTaskTarget, baseline: ReadingPackage, request: { sourceRef: string; blockId: string; offset: number; limit: number }) {
  if (baseline.meta.id !== target.question.packageId || baseline.meta.revision !== target.question.packageRevision) throw new Error("question_target.baseline_mismatch");
  return readScopedTaskSource(projectReadingQuestionContext(baseline, target.question).sources, request);
}

export function checkQuestionTaskTarget(target: QuestionTaskTarget, baseline: ReadingPackage, priorAnswers: readonly ReadingAnswer[] = []) {
  return target.answer ? validateReadingAnswer(target.answer, target.question, baseline, priorAnswers) : [{ code: "question_target.answer_required", fieldRef: "answer", message: "Answer draft has not been written." }];
}

export function sealQuestionTaskTarget(target: QuestionTaskTarget, mutation: QuestionAnswerSealMutation, baseline: ReadingPackage, priorAnswers: readonly ReadingAnswer[] = []): { target: QuestionTaskTarget; duplicate: boolean } {
  if (!isPlainObject(mutation) || Object.keys(mutation).sort().join(",") !== "completionLevel,expectedRevision,mutationId"
    || !["complete", "usable_with_gaps"].includes(mutation.completionLevel)) throw new Error("question_target.invalid_seal");
  const body = mutationBody(target, "seal", mutation);
  if (body === null) return { target, duplicate: true };
  if (!target.answer) throw new Error("question_target.answer_required");
  const next = nextAnswer(target, { ...target.answer, completionLevel: mutation.completionLevel }, mutation.mutationId, body);
  const issues = checkQuestionTaskTarget(next, baseline, priorAnswers);
  if (issues.length) throw new Error(`question_target.seal_rejected:${issues[0]!.code}`);
  return { target: immutable({ ...next, seal: { revision: next.revision, answerId: next.answer!.id, answerRevision: next.answer!.revision } }), duplicate: false };
}
