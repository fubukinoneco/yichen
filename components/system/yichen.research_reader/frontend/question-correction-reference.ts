import { canonicalReadingJson } from "./domain/json.js";
import { readingAnswerSchema, type JsonSchema } from "./domain/schema.js";
import { validateSchema } from "./domain/validation.js";
import type { FrozenQuestionContext, ReadingAnswer } from "./domain/types.js";
import type { QuestionTaskTarget } from "./domain/question-target.js";
import type { ReaderDocumentHost } from "./host-ports.js";
import type { ReaderTaskDocumentRegistry } from "./task-documents.js";
import type { ManagedReaderTaskEntry } from "./task-owner-state.js";

export interface ReaderCorrectionReference {
  format: "reading-correction-reference";
  version: 1;
  requestRef: string;
  targetRef: string;
  targetNamespace: string;
  targetBindingSha256: string;
  sealedRevision: number;
  answerId: string;
  answerRevision: number;
  packageId: string;
  packageRevision: number;
  packageSha256: string;
  candidate: Omit<NonNullable<ReadingAnswer["correctionCandidate"]>, "package">;
}
export interface ReaderCorrectionConfirmation {
  requestRef: string; baselinePackageId: string; baselineRevision: number; candidateRevision: number; packageSha256: string;
}
const text = (maxLength: number): JsonSchema => ({ type: "string", minLength: 1, maxLength });
const positive: JsonSchema = { type: "integer", minimum: 1, maximum: Number.MAX_SAFE_INTEGER };
const sha: JsonSchema = { type: "string", pattern: "^[0-9a-f]{64}$", minLength: 64, maxLength: 64 };
const object = (properties: Record<string, JsonSchema>): JsonSchema => ({ type: "object", properties, required: Object.keys(properties), additionalProperties: false });
const candidateShape = readingAnswerSchema.properties?.correctionCandidate?.anyOf?.find(rule => rule.type === "object");
const candidateSchema: JsonSchema = { ...object(Object.fromEntries(Object.entries(candidateShape?.properties ?? {}).filter(([key]) => key !== "package"))), $defs: readingAnswerSchema.$defs ?? {} };
const referenceSchema = object({ format: { type: "string", enum: ["reading-correction-reference"] }, version: { type: "integer", enum: [1] },
  requestRef: text(256), targetRef: text(256), targetNamespace: { type: "string", pattern: "^reading-task-[0-9a-f-]{36}$", maxLength: 64 }, targetBindingSha256: sha,
  sealedRevision: positive, answerId: text(128), answerRevision: positive, packageId: text(128), packageRevision: positive, packageSha256: sha, candidate: candidateSchema });
const same = (left: unknown, right: unknown) => canonicalReadingJson(left) === canonicalReadingJson(right);
const metadata = (candidate: NonNullable<ReadingAnswer["correctionCandidate"]>) => ({ baselineRevision: candidate.baselineRevision,
  changedRefs: candidate.changedRefs, updatedRefs: candidate.updatedRefs, unchangedProofs: candidate.unchangedProofs });

export function validateReaderCorrectionReference(value: unknown, context: FrozenQuestionContext, answer: ReadingAnswer | null, entry?: ManagedReaderTaskEntry): ReaderCorrectionReference {
  if (validateSchema(value, referenceSchema).length || !answer) throw new Error("reader.correction.invalid_reference");
  const reference = value as ReaderCorrectionReference;
  if (reference.requestRef !== context.requestRef || reference.targetRef !== context.targetRef || reference.answerId !== answer.id || reference.answerRevision !== answer.revision
    || reference.packageId !== context.packageId || reference.packageRevision <= context.packageRevision || reference.candidate.baselineRevision !== context.packageRevision
    || answer.correctionCandidate && (!same(reference.candidate, metadata(answer.correctionCandidate)) || reference.packageId !== answer.correctionCandidate.package.meta.id || reference.packageRevision !== answer.correctionCandidate.package.meta.revision)
    || entry && (entry.kind !== "question" || entry.consumption !== "accepted" || entry.requestRef !== reference.requestRef || entry.targetRef !== reference.targetRef
      || entry.targetNamespace !== reference.targetNamespace || entry.targetBindingSha256 !== reference.targetBindingSha256)) throw new Error("reader.correction.reference_binding_mismatch");
  return structuredClone(reference);
}

export async function createReaderCorrectionReference(entry: ManagedReaderTaskEntry, target: QuestionTaskTarget, documents: Pick<ReaderDocumentHost, "digest">): Promise<ReaderCorrectionReference | null> {
  const candidate = target.answer?.correctionCandidate;
  if (!candidate) return null;
  if (!target.seal || target.seal.revision !== target.revision || target.seal.answerId !== target.answer!.id || target.seal.answerRevision !== target.answer!.revision
    || entry.kind !== "question" || entry.requestRef !== target.question.requestRef || entry.targetRef !== target.question.targetRef) throw new Error("reader.correction.sealed_target_required");
  const reference: ReaderCorrectionReference = { format: "reading-correction-reference", version: 1, requestRef: entry.requestRef, targetRef: entry.targetRef,
    targetNamespace: entry.targetNamespace, targetBindingSha256: entry.targetBindingSha256, sealedRevision: target.seal.revision,
    answerId: target.answer!.id, answerRevision: target.answer!.revision, packageId: candidate.package.meta.id, packageRevision: candidate.package.meta.revision,
    packageSha256: await documents.digest(new TextEncoder().encode(canonicalReadingJson(candidate.package))), candidate: structuredClone(metadata(candidate)) };
  return validateReaderCorrectionReference(reference, target.question, target.answer);
}

export async function loadReaderCorrectionCandidate(reference: ReaderCorrectionReference, context: FrozenQuestionContext, answer: ReadingAnswer,
  entry: ManagedReaderTaskEntry, registry: ReaderTaskDocumentRegistry, documents: Pick<ReaderDocumentHost, "digest">): Promise<NonNullable<ReadingAnswer["correctionCandidate"]>> {
  validateReaderCorrectionReference(reference, context, answer, entry);
  const loaded = await registry.load(entry), target = loaded.document.kind === "question" ? loaded.document.target : null;
  if (!target?.answer || !target.seal || target.seal.revision !== reference.sealedRevision || target.revision !== reference.sealedRevision
    || !same(target.question, context) || !same({ ...target.answer, correctionCandidate: null }, { ...answer, correctionCandidate: null })) throw new Error("reader.correction.target_mismatch");
  const candidate = target.answer.correctionCandidate;
  if (!candidate || !same(metadata(candidate), reference.candidate) || candidate.package.meta.id !== reference.packageId || candidate.package.meta.revision !== reference.packageRevision
    || await documents.digest(new TextEncoder().encode(canonicalReadingJson(candidate.package))) !== reference.packageSha256) throw new Error("reader.correction.candidate_digest_mismatch");
  return structuredClone(candidate);
}
