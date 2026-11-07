import {
  addReadingTaskSourceSpan, checkReadingTaskTarget, configureReadingTaskTarget, describeReadingTaskForm, describeReadingTaskTarget,
  listReadingTaskSourceBlocks, listScopedTaskSourceBlocks, readReadingTaskForm, readReadingTaskSource, sealReadingTaskTarget, writeReadingTaskForm, writeReadingTaskBatch,
  type ReadingTaskTarget,
} from "./domain/task-target.js";
import { checkQuestionTaskTarget, readQuestionPriorAnswer, readQuestionTaskMetadata, readQuestionTaskRows, readQuestionTaskSource, sealQuestionTaskTarget, writeQuestionTaskAnswer, writeQuestionTaskMetadata, writeQuestionTaskMetadataList, writeQuestionTaskRows, type QuestionPriorAnswerInput, type QuestionTaskTarget } from "./domain/question-target.js";
import { canonicalReadingJson } from "./domain/json.js";
import { projectReadingQuestionContext, validateQuestionCorrectionScope } from "./domain/questions.js";
import { beginQuestionCorrection, checkQuestionCorrection, describeQuestionCorrectionForm, readQuestionCorrectionClosure, readQuestionCorrectionForm, writeQuestionCorrectionForm, writeQuestionCorrectionMetadata } from "./domain/question-correction.js";
import { readingAnswerSchema, type JsonSchema } from "./domain/schema.js";
import { validateSchema } from "./domain/validation.js";
import type { ReadingPackage, ValidationIssue } from "./domain/types.js";
import { questionPrivateToolDrafts, readingPrivateToolDrafts, READER_PRIVATE_TOOL_RESULT_BYTES } from "./private-tools.js";

export interface ReaderToolDecision<T> { target: T; changed: boolean; duplicate: boolean; value: unknown }
const MAX_BUSINESS_BYTES = READER_PRIVATE_TOOL_RESULT_BYTES - 32 * 1024;
const bytes = (value: unknown) => new TextEncoder().encode(canonicalReadingJson(value)).byteLength;

function argumentsFor(kind: "reading" | "question", operation: string, input: unknown): Record<string, unknown> {
  const tools = kind === "reading" ? readingPrivateToolDrafts() : questionPrivateToolDrafts();
  const descriptor = tools.find(value => value.host_operation === operation);
  if (!descriptor || !descriptor.argument_schema) throw new Error("reader.private_tool.unknown_operation");
  if (validateSchema(input, descriptor.argument_schema as unknown as JsonSchema).length) throw new Error("reader.private_tool.invalid_arguments");
  if (bytes(input) > 192 * 1024) throw new Error("reader.private_tool.arguments_too_large");
  return input as Record<string, unknown>;
}

function result<T>(target: T, previous: T, value: unknown, duplicate = false): ReaderToolDecision<T> {
  if (bytes(value) > MAX_BUSINESS_BYTES) throw new Error("reader.private_tool.result_too_large");
  return { target, changed: target !== previous, duplicate, value: JSON.parse(canonicalReadingJson(value)) as unknown };
}

function diagnostics(issues: ValidationIssue[]) {
  const shown: ValidationIssue[] = [];
  for (const issue of issues) { if (bytes([...shown, issue]) > 128 * 1024) break; shown.push(issue); }
  return { issues: shown, reportedIssueCount: issues.length, issuesTruncated: shown.length !== issues.length, validatorIssueLimitReached: issues.length >= 200 };
}

function boundedPage(values: readonly unknown[], offset: number, limit: number) {
  if (offset > values.length) throw new Error("reader.private_tool.invalid_page");
  const rows: unknown[] = [];
  for (const value of values.slice(offset, offset + limit)) {
    if (bytes([...rows, value]) > 192 * 1024) { if (!rows.length) throw new Error("reader.private_tool.row_too_large"); break; }
    rows.push(value);
  }
  const next = offset + rows.length;
  return { rows, nextOffset: next < values.length ? next : null, total: values.length };
}

/** Pure decisions only. The owner must durably save before returning a tool success. */
export function decideReadingPrivateTool(target: ReadingTaskTarget, operation: string, input: unknown): ReaderToolDecision<ReadingTaskTarget> {
  const args = argumentsFor("reading", operation, input);
  switch (operation) {
    case "research_reader.target.describe": {
      const description = describeReadingTaskTarget(target);
      return result(target, target, { ...description, profile: { ...description.profile, priorKnowledge: [] }, priorKnowledgeCount: description.profile.priorKnowledge.length,
        overviewBlockIds: [], detailBlockIds: [], allowedGapBlockIds: [],
        overviewBlockCount: description.overviewBlockIds.length, detailBlockCount: description.detailBlockIds.length, allowedGapBlockCount: description.allowedGapBlockIds.length,
        scopeIdsPagedBySourceList: true });
    }
    case "research_reader.target.profile": return result(target, target, boundedPage(target.input.profile.priorKnowledge, args.offset as number, args.limit as number));
    case "research_reader.source.list": return result(target, target, listReadingTaskSourceBlocks(target, args as unknown as Parameters<typeof listReadingTaskSourceBlocks>[1]));
    case "research_reader.source.read": return result(target, target, readReadingTaskSource(target, args as unknown as Parameters<typeof readReadingTaskSource>[1]));
    case "research_reader.source.span": {
      const next = addReadingTaskSourceSpan(target, args as unknown as Parameters<typeof addReadingTaskSourceSpan>[1]);
      return result(next.target, target, { accepted: true, disposition: next.duplicate ? "already_applied" : "span_created", revision: next.target.draft.revision, span: next.span }, next.duplicate);
    }
    case "research_reader.form.describe": return result(target, target, describeReadingTaskForm(target, args.formId as Parameters<typeof describeReadingTaskForm>[1]));
    case "research_reader.form.read": return result(target, target, readReadingTaskForm(target, args.formId as Parameters<typeof readReadingTaskForm>[1],
      { expectedRevision: args.expectedRevision as number, offset: args.offset as number, limit: args.limit as number }));
    case "research_reader.form.write": {
      const next = writeReadingTaskForm(target, args as unknown as Parameters<typeof writeReadingTaskForm>[1]);
      return result(next.target, target, { accepted: true, disposition: next.duplicate ? "already_applied" : "draft_written", revision: next.target.draft.revision }, next.duplicate);
    }
    case "research_reader.target.batch": {
      const next = writeReadingTaskBatch(target, args as unknown as Parameters<typeof writeReadingTaskBatch>[1]);
      return result(next.target, target, { accepted: true, disposition: next.duplicate ? "already_applied" : "draft_written", revision: next.target.draft.revision }, next.duplicate);
    }
    case "research_reader.target.configure": {
      const next = configureReadingTaskTarget(target, args as unknown as Parameters<typeof configureReadingTaskTarget>[1]);
      return result(next.target, target, { accepted: true, disposition: next.duplicate ? "already_applied" : "details_written", revision: next.target.draft.revision }, next.duplicate);
    }
    case "research_reader.target.check": {
      const check = checkReadingTaskTarget(target);
      return result(target, target, { valid: check.valid, ...diagnostics(check.issues), coverage: { ...check.coverage,
        unaccountedBlockIds: check.coverage.unaccountedBlockIds.slice(0, 100), requiredGapBlockIds: check.coverage.requiredGapBlockIds.slice(0, 100),
        unaccountedBlockCount: check.coverage.unaccountedBlockIds.length, requiredGapBlockCount: check.coverage.requiredGapBlockIds.length,
        idsTruncated: Math.max(check.coverage.unaccountedBlockIds.length, check.coverage.requiredGapBlockIds.length) > 100 } });
    }
    case "research_reader.target.seal": {
      const next = sealReadingTaskTarget(target, args as unknown as Parameters<typeof sealReadingTaskTarget>[1]);
      return result(next.target, target, { accepted: true, disposition: next.duplicate ? "already_sealed" : "sealed", targetRef: target.input.identity.targetRef,
        targetRevision: target.input.identity.targetRevision, draftRevision: next.target.draft.revision, seal: next.target.draft.seal }, next.duplicate);
    }
    default: throw new Error("reader.private_tool.unknown_operation");
  }
}

function contextSection(target: QuestionTaskTarget, args: Record<string, unknown>) {
  const question = target.question;
  if (args.section === "summary") return { schemaVersion: question.schemaVersion, requestRef: question.requestRef, targetRef: question.targetRef, targetRevision: question.targetRevision,
    questionText: question.questionText, packageId: question.packageId, packageRevision: question.packageRevision, worldId: question.worldId, routeId: question.routeId,
    revealBoundary: question.revealBoundary, presentation: question.presentation, unitId: question.unitId, sceneId: question.sceneId, beatId: question.beatId, slideId: question.slideId,
    profile: { ...question.profile, priorKnowledge: [] }, priorKnowledgeCount: question.profile.priorKnowledge.length,
    depth: question.depth, outputTargets: question.outputTargets, draftRevision: target.revision, answerWritten: target.answer !== null, sealed: target.seal !== null,
    blockCount: question.authorisedBlockIds.length, spanCount: question.selectedSpanRefs.length, priorAnswerCount: question.selectedPriorAnswerRefs.length,
    sourceVersionCount: question.sourceVersions.length, knowledgeCount: question.knowledgeIds.length, evidenceCount: question.evidenceIds.length,
    choiceCount: question.choices.length, readSceneCount: question.readSceneIds.length, attemptCount: question.attempts.length };
  const all = args.section === "prior_knowledge" ? question.profile.priorKnowledge : args.section === "source_versions" ? question.sourceVersions
    : args.section === "block_ids" ? question.authorisedBlockIds : args.section === "span_ids" ? question.selectedSpanRefs
      : args.section === "knowledge_ids" ? question.knowledgeIds : args.section === "evidence_ids" ? question.evidenceIds
    : args.section === "prior_answer_ids" ? question.selectedPriorAnswerRefs : args.section === "choices" ? question.choices : args.section === "read_scenes" ? question.readSceneIds : question.attempts;
  return { section: args.section, ...boundedPage(all, args.offset as number, args.limit as number) };
}

export function decideQuestionPrivateTool(target: QuestionTaskTarget, baseline: ReadingPackage, priorInputs: readonly QuestionPriorAnswerInput[],
  operation: string, input: unknown): ReaderToolDecision<QuestionTaskTarget> {
  const args = argumentsFor("question", operation, input);
  const priorAnswers = priorInputs.map(prior => prior.answer);
  switch (operation) {
    case "research_reader.question.context": return result(target, target, contextSection(target, args));
    case "research_reader.question.prior_answer": return result(target, target, readQuestionPriorAnswer(target.question, priorInputs,
      args as unknown as Parameters<typeof readQuestionPriorAnswer>[2]));
    case "research_reader.source.list": return result(target, target, listScopedTaskSourceBlocks(projectReadingQuestionContext(baseline, target.question).sources,
      args as unknown as Parameters<typeof listScopedTaskSourceBlocks>[1]));
    case "research_reader.source.read": return result(target, target, readQuestionTaskSource(target, baseline, args as unknown as Parameters<typeof readQuestionTaskSource>[2]));
    case "research_reader.question.schema": return result(target, target, readingAnswerSchema);
    case "research_reader.question.answer": {
      const next = writeQuestionTaskAnswer(target, args as unknown as Parameters<typeof writeQuestionTaskAnswer>[1]);
      return result(next.target, target, { accepted: true, disposition: next.duplicate ? "already_applied" : "draft_written", revision: next.target.revision }, next.duplicate);
    }
    case "research_reader.question.rows": {
      const next = writeQuestionTaskRows(target, args as unknown as Parameters<typeof writeQuestionTaskRows>[1]);
      return result(next.target, target, { accepted: true, disposition: next.duplicate ? "already_applied" : "draft_written", revision: next.target.revision }, next.duplicate);
    }
    case "research_reader.question.metadata": {
      const next = writeQuestionTaskMetadata(target, args as unknown as Parameters<typeof writeQuestionTaskMetadata>[1]);
      return result(next.target, target, { accepted: true, disposition: next.duplicate ? "already_applied" : "draft_written", revision: next.target.revision }, next.duplicate);
    }
    case "research_reader.question.metadata_list": {
      const next = writeQuestionTaskMetadataList(target, args as unknown as Parameters<typeof writeQuestionTaskMetadataList>[1]);
      if (next.target.answer?.correctionCandidate && validateQuestionCorrectionScope(next.target.answer.correctionCandidate, target.question, baseline).length) throw new Error("question_correction.scope_blocked");
      return result(next.target, target, { accepted: true, disposition: next.duplicate ? "already_applied" : "draft_written", revision: next.target.revision }, next.duplicate);
    }
    case "research_reader.question.metadata_read": return result(target, target, readQuestionTaskMetadata(target, args as unknown as Parameters<typeof readQuestionTaskMetadata>[1]));
    case "research_reader.correction.begin": {
      const next = beginQuestionCorrection(target, args as unknown as Parameters<typeof beginQuestionCorrection>[1], baseline);
      return result(next.target, target, { accepted: true, disposition: next.duplicate ? "already_applied" : "correction_started", revision: next.target.revision }, next.duplicate);
    }
    case "research_reader.correction.describe": return result(target, target, describeQuestionCorrectionForm(target, baseline, args.formId as Parameters<typeof describeQuestionCorrectionForm>[2]));
    case "research_reader.correction.read": return result(target, target, readQuestionCorrectionForm(target, baseline, args as unknown as Parameters<typeof readQuestionCorrectionForm>[2]));
    case "research_reader.correction.write": {
      const next = writeQuestionCorrectionForm(target, args as unknown as Parameters<typeof writeQuestionCorrectionForm>[1], baseline);
      return result(next.target, target, { accepted: true, disposition: next.duplicate ? "already_applied" : "draft_written", revision: next.target.revision }, next.duplicate);
    }
    case "research_reader.correction.metadata": {
      const next = writeQuestionCorrectionMetadata(target, args as unknown as Parameters<typeof writeQuestionCorrectionMetadata>[1], baseline);
      return result(next.target, target, { accepted: true, disposition: next.duplicate ? "already_applied" : "draft_written", revision: next.target.revision }, next.duplicate);
    }
    case "research_reader.correction.check": {
      const issues = checkQuestionCorrection(target, baseline);
      return result(target, target, { valid: issues.length === 0, ...diagnostics(issues) });
    }
    case "research_reader.correction.closure": return result(target, target, readQuestionCorrectionClosure(target, baseline, args as unknown as Parameters<typeof readQuestionCorrectionClosure>[2]));
    case "research_reader.question.read": return result(target, target, readQuestionTaskRows(target, args as unknown as Parameters<typeof readQuestionTaskRows>[1]));
    case "research_reader.question.check": {
      const issues = checkQuestionTaskTarget(target, baseline, priorAnswers);
      return result(target, target, { valid: issues.length === 0, ...diagnostics(issues) });
    }
    case "research_reader.question.seal": {
      const next = sealQuestionTaskTarget(target, args as unknown as Parameters<typeof sealQuestionTaskTarget>[1], baseline, priorAnswers);
      return result(next.target, target, { accepted: true, disposition: next.duplicate ? "already_sealed" : "sealed", targetRef: target.question.targetRef,
        targetRevision: target.question.targetRevision, draftRevision: next.target.revision, seal: next.target.seal }, next.duplicate);
    }
    default: throw new Error("reader.private_tool.unknown_operation");
  }
}
