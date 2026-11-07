import { createSession, parseReadingAnswer, projectReadingPackage, restoreReadingSession, validateReadingQuestion, validateSchema } from "./domain/index.js";
import { readingAnswerSchema, readingQuestionSchema } from "./domain/schema.js";
import { canonicalReadingJson } from "./domain/json.js";
import type { Explanation, FrozenQuestionContext, QuestionOutputTarget, ReadingAnswer, ReadingPackage, ReadingSession } from "./domain/types.js";
import { validateReaderCorrectionReference, type ReaderCorrectionReference } from "./question-correction-reference.js";

export interface QuestionOptions {
  includeCurrentContext: boolean;
  selectedSpanRefs: string[];
  depth: Explanation["depth"];
  outputTargets: QuestionOutputTarget[];
  selectedPriorAnswerRefs: string[];
  presentation: "visual_novel" | "courseware" | "source" | "research";
}

export interface QuestionRecord {
  id: string;
  question: string;
  status: "draft" | "blocked" | "submitted" | "answered" | "failed";
  context: FrozenQuestionContext;
  answer: ReadingAnswer | null;
  correctionReference: ReaderCorrectionReference | null;
}

export interface AnswerPresentation {
  questionId: string;
  kind: "explanation" | "visual_novel" | "courseware";
  session: ReadingSession;
}

export const QUESTION_OUTPUTS: readonly { id: QuestionOutputTarget; label: string }[] = [
  { id: "explanation", label: "直接解释" }, { id: "interactive_branch", label: "互动旁支" }, { id: "slides", label: "课件补充" },
  { id: "references", label: "资料推荐" }, { id: "correction", label: "纠错候选" },
];

export function defaultQuestionOptions(): QuestionOptions {
  return { includeCurrentContext: true, selectedSpanRefs: [], depth: "standard", outputTargets: ["explanation"], selectedPriorAnswerRefs: [], presentation: "visual_novel" };
}

function record(value: unknown): value is Record<string, unknown> { return value !== null && typeof value === "object" && !Array.isArray(value); }
function uniqueIds(value: unknown): value is string[] {
  return Array.isArray(value) && value.length <= 500 && value.every(id => typeof id === "string" && !!id.trim() && id.length <= 128) && new Set(value).size === value.length;
}

export function validateQuestionOptions(input: unknown): QuestionOptions {
  if (!record(input) || Object.keys(input).sort().join(",") !== "depth,includeCurrentContext,outputTargets,presentation,selectedPriorAnswerRefs,selectedSpanRefs" ||
    typeof input.includeCurrentContext !== "boolean" || !["intuitive", "standard", "rigorous"].includes(String(input.depth)) ||
    !["visual_novel", "courseware", "source", "research"].includes(String(input.presentation)) || !uniqueIds(input.selectedSpanRefs) || !uniqueIds(input.selectedPriorAnswerRefs) ||
    !uniqueIds(input.outputTargets) || !input.outputTargets.length || input.outputTargets.some(id => !QUESTION_OUTPUTS.some(option => option.id === id))) throw new Error("reader.store.invalid_question_options");
  return structuredClone(input) as unknown as QuestionOptions;
}

export function compatibleQuestion(record: QuestionRecord, pkg: ReadingPackage): boolean {
  return record.context.packageId === pkg.meta.id && record.context.packageRevision === pkg.meta.revision;
}

export function canDisplayQuestion(record: QuestionRecord, pkg: ReadingPackage, session: ReadingSession): boolean {
  return record.context.packageId === pkg.meta.id && record.context.worldId === session.worldId && record.context.revealBoundary <= session.revealBoundary &&
    (!record.answer?.visibility.routes.length || record.answer.visibility.routes.includes(session.routeId));
}

export function validateQuestionRecords(input: unknown, pkg: ReadingPackage | null): QuestionRecord[] {
  if (!Array.isArray(input) || input.length > 32) throw new Error("reader.store.invalid_questions");
  const records = input.map(value => {
    if (!record(value) || Object.keys(value).sort().join(",") !== "answer,context,correctionReference,id,question,status" || typeof value.id !== "string" || typeof value.question !== "string" ||
      !["draft", "blocked", "submitted", "answered", "failed"].includes(String(value.status)) || validateSchema(value.context, readingQuestionSchema).length) throw new Error("reader.store.invalid_questions");
    const context = value.context as FrozenQuestionContext;
    if (value.id !== context.requestRef || value.question !== context.questionText || value.status === "answered" && value.answer === null || value.status !== "answered" && value.answer !== null) throw new Error("reader.store.invalid_questions");
    if (value.answer !== null) {
      if (validateSchema(value.answer, readingAnswerSchema).length) throw new Error("reader.store.invalid_questions");
      const answer = value.answer as ReadingAnswer;
      if (answer.questionRef !== context.requestRef || answer.targetRef !== context.targetRef || answer.packageId !== context.packageId || answer.packageRevision !== context.packageRevision || answer.worldId !== context.worldId || answer.visibility.minReveal > context.revealBoundary) throw new Error("reader.store.invalid_questions");
    }
    if (value.correctionReference !== null) validateReaderCorrectionReference(value.correctionReference, context, value.answer as ReadingAnswer | null);
    return structuredClone(value) as unknown as QuestionRecord;
  });
  if (new TextEncoder().encode(JSON.stringify(projectStoredQuestionRecords(records))).byteLength > 4 * 1024 * 1024) throw new Error("reader.store.invalid_questions");
  if (new Set(records.map(value => value.id)).size !== records.length || new Set(records.flatMap(value => value.answer ? [value.answer.id] : [])).size !== records.filter(value => value.answer).length) throw new Error("reader.store.invalid_questions");
  const prior = records.flatMap(value => value.answer ? [value.answer] : []);
  for (const entry of records) if (pkg && compatibleQuestion(entry, pkg)) {
    if (validateReadingQuestion(entry.context, pkg, prior).length) throw new Error("reader.store.invalid_questions");
    if (entry.answer) {
      const context = entry.correctionReference && entry.answer.correctionCandidate === null
        ? { ...entry.context, outputTargets: entry.context.outputTargets.filter(target => target !== "correction") } : entry.context;
      parseReadingAnswer(entry.answer, context.outputTargets.length ? context : { ...context, outputTargets: ["explanation"] }, pkg, prior);
    }
  }
  return records;
}

export function projectStoredQuestionRecords(records: readonly QuestionRecord[]): QuestionRecord[] {
  return records.map(entry => entry.correctionReference && entry.answer ? { ...entry, answer: { ...entry.answer, correctionCandidate: null } } : entry);
}

export function receiveQuestionAnswer(records: readonly QuestionRecord[], question: FrozenQuestionContext, input: ReadingAnswer, pkg: ReadingPackage, correctionReference: ReaderCorrectionReference | null = null): QuestionRecord[] {
  const prior = records.flatMap(value => value.answer ? [value.answer] : []);
  const answer = parseReadingAnswer(input, question, pkg, prior);
  const next: QuestionRecord = { id: question.requestRef, question: question.questionText, status: "answered", context: structuredClone(question), answer,
    correctionReference: correctionReference ? validateReaderCorrectionReference(correctionReference, question, answer) : null };
  const existing = records.find(value => value.id === next.id || value.answer?.id === answer.id);
  if (existing) {
    if (canonicalReadingJson(existing) !== canonicalReadingJson(next)) throw new Error("reader.question.delivery_conflict");
    return records.slice();
  }
  return validateQuestionRecords([...records, next], pkg);
}

export function reconcileQuestionOptions(options: QuestionOptions, pkg: ReadingPackage, session: ReadingSession, records: readonly QuestionRecord[]): QuestionOptions {
  const projection = projectReadingPackage(pkg, session);
  const spans = new Set(projection.sources.flatMap(source => source.spans.map(span => span.id)));
  const answers = new Set(records.filter(entry => compatibleQuestion(entry, pkg) && canDisplayQuestion(entry, pkg, session)).flatMap(entry => entry.answer ? [entry.answer.id] : []));
  return { ...options, selectedSpanRefs: options.selectedSpanRefs.filter(id => spans.has(id)), selectedPriorAnswerRefs: options.selectedPriorAnswerRefs.filter(id => answers.has(id)) };
}

export function createAnswerPackage(pkg: ReadingPackage, entry: QuestionRecord): ReadingPackage {
  if (!compatibleQuestion(entry, pkg) || !entry.answer) throw new Error("reader.question.incompatible_answer");
  const answer = entry.answer;
  const explanation: Explanation = { id: answer.id, revision: answer.revision, worldId: answer.worldId, visibility: answer.visibility, semanticDependencies: answer.semanticDependencies,
    unitId: answer.relatedUnitIds[0] ?? entry.context.unitId ?? pkg.units[0]!.id, knowledgeIds: answer.knowledgeRefs, purpose: "recap", audienceLevel: entry.context.profile.level,
    depth: entry.context.depth, title: "问题回答", body: answer.answerBlocks, misconceptionIds: [], analogyBoundary: null, evidenceIds: answer.newEvidenceRows.map(row => row.id) };
  const allowed = new Set(entry.context.authorisedBlockIds);
  return { ...pkg, sources: pkg.sources.map(source => ({ ...source, blocks: source.blocks.filter(block => allowed.has(block.id)), spans: source.spans.filter(span => allowed.has(span.blockId)) })),
    explanations: [...pkg.explanations, explanation], evidence: [...pkg.evidence, ...answer.newEvidenceRows], scenes: [...pkg.scenes, ...answer.optionalSceneRows],
    choices: [...pkg.choices, ...answer.optionalChoiceRows], slides: [...pkg.slides, ...answer.optionalSlideRows], notes: [...pkg.notes, ...answer.optionalPresenterRows], references: [...pkg.references, ...answer.optionalReferenceRows] };
}

export function startAnswerPresentation(pkg: ReadingPackage, entry: QuestionRecord, kind: AnswerPresentation["kind"]): AnswerPresentation {
  const combined = createAnswerPackage(pkg, entry);
  const answer = entry.answer!;
  if (kind === "visual_novel" && !answer.sceneEntryId || kind === "courseware" && !answer.slideEntryId) throw new Error("reader.question.missing_presentation");
  const scene = combined.scenes.find(value => value.id === answer.sceneEntryId);
  const slide = combined.slides.find(value => value.id === answer.slideEntryId);
  const seed = { ...createSession(combined), worldId: entry.context.worldId, routeId: entry.context.routeId, revealBoundary: entry.context.revealBoundary };
  const projection = projectReadingPackage(combined, seed);
  const initialScene = scene ?? projection.scenes.find(row => row.id === entry.context.sceneId) ?? projection.scenes.find(row => row.routeId === entry.context.routeId);
  const initialSlide = slide ?? projection.slides.find(row => row.id === entry.context.slideId) ?? projection.slides[0];
  return { questionId: entry.id, kind, session: { ...seed, routeId: initialScene?.routeId ?? entry.context.routeId,
    sceneId: initialScene?.id ?? "", beatIndex: 0, slideId: initialSlide?.id ?? "", slideStep: 0,
    unitId: initialScene?.unitId ?? initialSlide?.unitId ?? entry.context.unitId ?? "",
    choices: structuredClone(entry.context.choices), readSceneIds: entry.context.readSceneIds.slice(), attempts: structuredClone(entry.context.attempts) } };
}

export function validateAnswerPresentation(input: unknown, records: readonly QuestionRecord[], pkg: ReadingPackage, session: ReadingSession): AnswerPresentation | null {
  if (input === null) return null;
  if (!record(input) || Object.keys(input).sort().join(",") !== "kind,questionId,session" || typeof input.questionId !== "string" || !["visual_novel", "courseware"].includes(String(input.kind))) throw new Error("reader.store.invalid_answer_presentation");
  const entry = records.find(row => row.id === input.questionId);
  if (!entry?.answer || !compatibleQuestion(entry, pkg) || !canDisplayQuestion(entry, pkg, session) ||
    input.kind === "visual_novel" && !entry.answer.sceneEntryId || input.kind === "courseware" && !entry.answer.slideEntryId) throw new Error("reader.store.invalid_answer_presentation");
  const restored = restoreReadingSession(createAnswerPackage(pkg, entry), input.session);
  if (restored.worldId !== entry.context.worldId || restored.revealBoundary !== entry.context.revealBoundary) throw new Error("reader.store.invalid_answer_presentation");
  return { questionId: entry.id, kind: input.kind as AnswerPresentation["kind"], session: restored };
}
