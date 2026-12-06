import type { UserDataDocumentOperationPort, UserDataDocumentSnapshot, UserDataDocumentStore } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/component-user-data.js";
import { MAX_FORM_DRAFT_BYTES, MAX_FORM_MUTATION_BYTES, MAX_FORM_RECEIPT_BODY_BYTES } from "./domain/forms.js";
import { canonicalReadingJson } from "./domain/json.js";
import { createQuestionTaskTarget, checkQuestionTaskTarget, validateQuestionPriorAnswerInputs, type QuestionPriorAnswerInput, type QuestionTaskTarget } from "./domain/question-target.js";
import { isPlainObject } from "./domain/records.js";
import { readingAnswerSchema, readingQuestionSchema, type JsonSchema } from "./domain/schema.js";
import { createReadingTaskTarget, checkReadingTaskTarget, type ReadingTaskTarget } from "./domain/task-target.js";
import { validatePackage, validateSchema } from "./domain/validation.js";
import type { ReadingPackage, TaskIdentity } from "./domain/types.js";
import type { ReaderDocumentHost } from "./host-ports.js";
import type { ManagedReaderTaskEntry, TaskBaselineReference } from "./task-owner-state.js";
import { projectQuestionAnswerWire, questionAnswerWireBytes, questionCorrectionSourceProjection, restoreQuestionAnswerWire } from "./domain/question-correction-wire.js";

export const READER_TASK_DOCUMENT_VERSION = 1;
export const READER_TASK_BASELINE_VERSION = 1;
export const MAX_READER_TASK_DOCUMENT_BYTES = 16 * 1024 * 1024;

export interface ReaderTaskBinding {
  ownerInstanceId: string;
  kind: "reading" | "question";
  identity: TaskIdentity;
  inputSha256: string;
  baseline: TaskBaselineReference | null;
}
export interface ReaderTaskAttempt {
  executionId: string; attemptRef: string; generation: number; idempotencyKey: string;
  requestSha256: string; controllerRequestSha256: string; hostOperation: string; argumentsSha256: string;
  phase: "pending" | "committed" | "unknown" | "no_effect";
  beforeRevision: number; afterRevision: number | null;
  result: unknown;
}
export type ReaderTaskDocument = {
  format: "reading-task-target";
  version: typeof READER_TASK_DOCUMENT_VERSION;
  binding: ReaderTaskBinding;
  attempts: ReaderTaskAttempt[];
} & ({ kind: "reading"; target: ReadingTaskTarget; priorAnswers: [] } | { kind: "question"; target: QuestionTaskTarget; priorAnswers: QuestionPriorAnswerInput[] });
export interface ReaderTaskBaselineDocument {
  format: "reading-task-baseline";
  version: typeof READER_TASK_BASELINE_VERSION;
  ownerInstanceId: string;
  package: ReadingPackage;
}
export interface ReaderTaskDocumentReceipt { document: ReaderTaskDocument; storeRevision: number; sha256: string; bindingSha256: string }
export type ReaderTaskDocumentExpectation = Pick<ManagedReaderTaskEntry, "kind" | "requestRef" | "idempotencyKey" | "targetRef" | "targetRevision"
  | "scopeRef" | "publicationIntentRef" | "expectedHeadRevision" | "inputSha256" | "targetBindingSha256" | "baseline" | "sourceVersions">;

const text = (maxLength: number): JsonSchema => ({ type: "string", minLength: 1, maxLength });
const integer: JsonSchema = { type: "integer", minimum: 1, maximum: Number.MAX_SAFE_INTEGER };
const object = (properties: Record<string, JsonSchema>): JsonSchema => ({ type: "object", properties, required: Object.keys(properties), additionalProperties: false });
const array = (items: JsonSchema, maxItems: number): JsonSchema => ({ type: "array", items, maxItems });
const enumeration = (...values: string[]): JsonSchema => ({ type: "string", enum: values });
const identitySchema = object({ requestRef: text(256), idempotencyKey: text(200), targetRef: text(256), targetRevision: integer,
  scopeRef: text(256), publicationIntentRef: text(256), expectedHeadRevision: { anyOf: [integer, { type: "null" }] } });
const inputSchema = object({ identity: identitySchema, mode: enumeration("academic", "textbook", "novel"),
  sourceVersions: array(object({ sourceRef: text(128), version: text(128) }), 10000),
  overviewBlockIds: array(text(128), 10000), detailBlockIds: array(text(128), 10000), allowedGapBlockIds: array(text(128), 10000),
  profile: object({ level: text(1000), priorKnowledge: array({ type: "string", maxLength: 1000 }, 1000), mathLevel: text(1000), language: text(1000), goal: text(20000) }),
  externalResearch: enumeration("disabled", "host_granted"), adaptation: { type: "boolean" }, revealBoundary: { type: "integer", minimum: 0, maximum: 1000000 } });
const baselineReferenceSchema = object({ namespace: { type: "string", pattern: "^reading-base-[0-9a-f-]{36}$", maxLength: 64 },
  packageId: text(128), packageRevision: integer, sha256: { type: "string", pattern: "^[0-9a-f]{64}$", minLength: 64, maxLength: 64 } });
const bindingSchema = object({ ownerInstanceId: text(512), kind: enumeration("reading", "question"), identity: identitySchema,
  inputSha256: { type: "string", pattern: "^[0-9a-f]{64}$", minLength: 64, maxLength: 64 }, baseline: { anyOf: [baselineReferenceSchema, { type: "null" }] } });
const keys = (value: Record<string, unknown>, expected: string) => Object.keys(value).sort().join(",") === expected;
const sha = (value: unknown): value is string => typeof value === "string" && /^[0-9a-f]{64}$/u.test(value);
const identifier = (value: unknown): value is string => typeof value === "string" && value.length > 0 && value.length <= 256;
const positive = (value: unknown): value is number => Number.isSafeInteger(value) && (value as number) > 0;
const same = (left: unknown, right: unknown) => canonicalReadingJson(left) === canonicalReadingJson(right);
const encode = (value: unknown) => new TextEncoder().encode(canonicalReadingJson(value));

/** Stable source-first bytes keep read-only attempt appends from rechunking the frozen text. */
export function serializeReaderTaskDocument(targetRecord: ReaderTaskDocument): Uint8Array {
  let target: unknown;
  if (targetRecord.kind === "reading") {
    const { sources, ...remaining } = targetRecord.target.draft.package;
    target = { draft: { package: { sources, ...remaining }, revision: targetRecord.target.draft.revision,
      seal: targetRecord.target.draft.seal, mutations: targetRecord.target.draft.mutations }, input: targetRecord.target.input };
  } else target = { ...targetRecord.target, answer: projectQuestionAnswerWire(targetRecord.target.answer),
    correctionSources: questionCorrectionSourceProjection(targetRecord.target.answer, targetRecord.binding.baseline) };
  return new TextEncoder().encode(JSON.stringify({ target, priorAnswers: targetRecord.priorAnswers, binding: targetRecord.binding,
    format: targetRecord.format, version: targetRecord.version, kind: targetRecord.kind, attempts: targetRecord.attempts }));
}

function immutable<T>(value: T): T {
  if (value !== null && typeof value === "object") {
    for (const child of Object.values(value)) immutable(child);
    Object.freeze(value);
  }
  return value;
}

function checkHistory(value: unknown, revision: unknown): asserts value is { mutationId: string; body: string; revision: number }[] {
  if (!positive(revision) || !Array.isArray(value) || value.length > 512 || revision !== value.length + 1 || encode(value).byteLength > MAX_FORM_RECEIPT_BODY_BYTES) throw new Error("reader.task_document.invalid_history");
  const ids = new Set<string>();
  for (const [index, row] of value.entries()) {
    if (!isPlainObject(row) || !keys(row, "body,mutationId,revision") || typeof row.mutationId !== "string" || !/^[a-zA-Z][a-zA-Z0-9_.:-]{0,127}$/u.test(row.mutationId) || ids.has(row.mutationId)
      || typeof row.body !== "string" || new TextEncoder().encode(row.body).byteLength > MAX_FORM_MUTATION_BYTES || row.revision !== index + 2
      || canonicalReadingJson(JSON.parse(row.body)) !== row.body) throw new Error("reader.task_document.invalid_history");
    ids.add(row.mutationId);
  }
}

function parseReadingTarget(value: unknown): ReadingTaskTarget {
  if (!isPlainObject(value) || !keys(value, "draft,input") || validateSchema(value.input, inputSchema).length || !isPlainObject(value.draft)
    || !keys(value.draft, "mutations,package,revision,seal") || validateSchema(value.draft.package).length || encode(value.draft.package).byteLength > MAX_FORM_DRAFT_BYTES) throw new Error("reader.task_document.invalid_reading_target");
  checkHistory(value.draft.mutations, value.draft.revision);
  const target = value as unknown as ReadingTaskTarget;
  createReadingTaskTarget({ ...target.input, assetBindings: [] }, target.draft.package.sources,
    { packageId: target.draft.package.meta.id, packageRevision: target.draft.package.meta.revision });
  for (const source of target.draft.package.sources) for (const span of source.spans) {
    const block = source.blocks.find(row => row.id === span.blockId);
    const points = block ? Array.from(block.text) : [];
    if (!block || span.sourceRef !== source.id || span.sourceVersion !== source.version || span.end <= span.start || span.end > points.length
      || points.slice(span.start, span.end).join("") !== span.exactQuote || !points.slice(0, span.start).join("").endsWith(span.prefix)
      || !points.slice(span.end).join("").startsWith(span.suffix)) throw new Error("reader.task_document.invalid_source_span");
  }
  if (target.draft.seal === null) {
    if (target.draft.package.meta.completionLevel !== "incomplete") throw new Error("reader.task_document.unsealed_completion");
  } else if (!isPlainObject(target.draft.seal) || !keys(target.draft.seal, "draftRevision,packageId,packageRevision")
    || target.draft.seal.draftRevision !== target.draft.revision || target.draft.seal.packageId !== target.draft.package.meta.id
    || target.draft.seal.packageRevision !== target.draft.package.meta.revision || target.draft.package.meta.completionLevel === "incomplete"
    || !checkReadingTaskTarget(target).valid) throw new Error("reader.task_document.invalid_reading_seal");
  return target;
}

function parseQuestionTarget(value: unknown, baseline: ReadingPackage, priorInputs: QuestionPriorAnswerInput[]): QuestionTaskTarget {
  if (!isPlainObject(value) || !keys(value, "answer,mutations,question,revision,seal")) throw new Error("reader.task_document.invalid_question_target");
  checkHistory(value.mutations, value.revision);
  const target = value as unknown as QuestionTaskTarget;
  const priorAnswers = priorInputs.map(prior => prior.answer);
  createQuestionTaskTarget(target.question, baseline, priorAnswers);
  if (new Set(priorAnswers.map(answer => answer.id)).size !== priorAnswers.length || priorAnswers.length !== target.question.selectedPriorAnswerRefs.length
    || priorAnswers.some(answer => !target.question.selectedPriorAnswerRefs.includes(answer.id))) throw new Error("reader.task_document.prior_answer_scope_mismatch");
  if (target.answer !== null) {
    if (validateSchema(target.answer, readingAnswerSchema).length || questionAnswerWireBytes(target.answer) > MAX_FORM_DRAFT_BYTES
      || target.answer.questionRef !== target.question.requestRef || target.answer.targetRef !== target.question.targetRef || target.answer.worldId !== target.question.worldId
      || target.answer.packageId !== target.question.packageId || target.answer.packageRevision !== target.question.packageRevision) throw new Error("reader.task_document.invalid_question_answer");
    if (target.answer.correctionCandidate && !same(target.answer.correctionCandidate.package.sources, baseline.sources)) throw new Error("reader.task_document.correction_source_mismatch");
  } else if (target.revision !== 1 || target.seal !== null) throw new Error("reader.task_document.missing_question_answer");
  if (target.seal !== null && (!target.answer || !isPlainObject(target.seal) || !keys(target.seal, "answerId,answerRevision,revision")
    || target.seal.revision !== target.revision || target.seal.answerId !== target.answer.id || target.seal.answerRevision !== target.answer.revision
    || target.answer.completionLevel === "incomplete" || checkQuestionTaskTarget(target, baseline, priorAnswers).length)) throw new Error("reader.task_document.invalid_question_seal");
  return target;
}

function frozenInput(targetRecord: ReaderTaskDocument): unknown {
  if (targetRecord.kind === "question") return { question: targetRecord.target.question, priorAnswers: targetRecord.priorAnswers, baseline: targetRecord.binding.baseline };
  const pkg = targetRecord.target.draft.package;
  return { input: targetRecord.target.input,
    sources: pkg.sources.map(source => ({ id: source.id, version: source.version, title: source.title, mediaType: source.mediaType, parserVersion: source.parserVersion, synthetic: source.synthetic, blocks: source.blocks })),
    package: { id: pkg.meta.id, revision: pkg.meta.revision, schemaVersion: pkg.meta.schemaVersion, mode: pkg.meta.mode, synthetic: pkg.meta.synthetic,
      sourceVersions: pkg.meta.sourceVersions, overviewBlockIds: pkg.meta.overviewBlockIds, detailBlockIds: pkg.meta.detailBlockIds, allowedGapBlockIds: pkg.meta.allowedGapBlockIds,
      worlds: pkg.meta.worlds.map(world => ({ id: world.id, kind: world.kind, title: world.title })),
      // Task-produced PNG declarations are output, not an expansion of input authority.
      assets: pkg.meta.assets.filter(asset => asset.artifactSha256 === undefined) } };
}

function parseAttempts(value: unknown): ReaderTaskAttempt[] {
  if (!Array.isArray(value) || value.length > 512 || encode(value).byteLength > MAX_FORM_RECEIPT_BODY_BYTES) throw new Error("reader.task_document.invalid_attempts");
  const unique = new Set<string>();
  for (const row of value) {
    if (!isPlainObject(row) || !keys(row, "afterRevision,argumentsSha256,attemptRef,beforeRevision,controllerRequestSha256,executionId,generation,hostOperation,idempotencyKey,phase,requestSha256,result")
      || !identifier(row.executionId) || !identifier(row.attemptRef) || !positive(row.generation) || !identifier(row.idempotencyKey) || !identifier(row.hostOperation)
      || !sha(row.requestSha256) || !sha(row.controllerRequestSha256) || !positive(row.beforeRevision)
      || !sha(row.argumentsSha256)
      || !["pending", "committed", "unknown", "no_effect"].includes(String(row.phase))
      || row.afterRevision !== null && (!positive(row.afterRevision) || row.afterRevision < row.beforeRevision)
      || row.phase === "committed" && row.afterRevision === null) throw new Error("reader.task_document.invalid_attempts");
    const key = `${row.executionId}:${row.attemptRef}`;
    if (unique.has(key)) throw new Error("reader.task_document.duplicate_attempt");
    unique.add(key);
  }
  return value as ReaderTaskAttempt[];
}

export async function validateReaderTaskDocument(value: unknown, expected: ReaderTaskDocumentExpectation, ownerInstanceId: string,
  documents: Pick<ReaderDocumentHost, "digest">, baseline: ReadingPackage | null): Promise<ReaderTaskDocument> {
  if (!isPlainObject(value) || !keys(value, "attempts,binding,format,kind,priorAnswers,target,version") || value.format !== "reading-task-target"
    || value.version !== READER_TASK_DOCUMENT_VERSION || value.kind !== expected.kind || !isPlainObject(value.binding)
    || !keys(value.binding, "baseline,identity,inputSha256,kind,ownerInstanceId") || value.binding.ownerInstanceId !== ownerInstanceId
    || value.binding.kind !== expected.kind || validateSchema(value.binding.identity, identitySchema).length || !sha(value.binding.inputSha256)
    || !Array.isArray(value.priorAnswers) || value.priorAnswers.length > 32) throw new Error("reader.task_document.invalid_document");
  const binding = value.binding as unknown as ReaderTaskBinding;
  if (binding.identity.requestRef !== expected.requestRef || binding.identity.idempotencyKey !== expected.idempotencyKey || binding.identity.targetRef !== expected.targetRef
    || binding.identity.scopeRef !== expected.scopeRef || binding.identity.targetRevision !== expected.targetRevision || binding.identity.publicationIntentRef !== expected.publicationIntentRef
    || binding.identity.expectedHeadRevision !== expected.expectedHeadRevision || binding.inputSha256 !== expected.inputSha256 || !same(binding.baseline, expected.baseline)
    || await documents.digest(encode(binding)) !== expected.targetBindingSha256) throw new Error("reader.task_document.binding_mismatch");
  let parsed: ReaderTaskDocument;
  if (value.kind === "reading") {
    if (value.priorAnswers.length || binding.baseline !== null) throw new Error("reader.task_document.invalid_reading_input");
    const target = parseReadingTarget(value.target);
    if (!same(target.input.identity, binding.identity) || !same(target.input.sourceVersions, expected.sourceVersions)) throw new Error("reader.task_document.source_binding_mismatch");
    parsed = { format: "reading-task-target", version: READER_TASK_DOCUMENT_VERSION, kind: "reading", binding,
      target, priorAnswers: [], attempts: parseAttempts(value.attempts) };
  } else {
    if (!baseline || binding.baseline === null || baseline.meta.id !== binding.baseline.packageId || baseline.meta.revision !== binding.baseline.packageRevision) throw new Error("reader.task_document.baseline_required");
    if (!isPlainObject(value.target)) throw new Error("reader.task_document.invalid_question_target");
    const priorAnswers = validateQuestionPriorAnswerInputs((value.target as unknown as QuestionTaskTarget).question, baseline, value.priorAnswers);
    const target = parseQuestionTarget(value.target, baseline, priorAnswers);
    if (target.question.requestRef !== binding.identity.requestRef || target.question.targetRef !== binding.identity.targetRef || target.question.targetRevision !== binding.identity.targetRevision
      || !same(target.question.sourceVersions, expected.sourceVersions)) throw new Error("reader.task_document.question_binding_mismatch");
    parsed = { format: "reading-task-target", version: READER_TASK_DOCUMENT_VERSION, kind: "question", binding,
      target, priorAnswers, attempts: parseAttempts(value.attempts) };
  }
  if (await documents.digest(encode(frozenInput(parsed))) !== expected.inputSha256) throw new Error("reader.task_document.input_digest_mismatch");
  if (serializeReaderTaskDocument(parsed).byteLength > MAX_READER_TASK_DOCUMENT_BYTES) throw new Error("reader.task_document.too_large");
  return immutable(structuredClone(parsed));
}

/** Only the explicit current wire projection may borrow frozen sources from this exact verified baseline. */
export function restoreReaderTaskDocumentWire(value: unknown, baseline: ReadingPackage | null): unknown {
  if (!isPlainObject(value) || value.kind !== "question") return value;
  if (!isPlainObject(value.target) || !keys(value.target, "answer,correctionSources,mutations,question,revision,seal") || !isPlainObject(value.binding)) throw new Error("reader.task_document.invalid_question_wire");
  const { correctionSources, ...target } = value.target;
  return { ...value, target: { ...target, answer: restoreQuestionAnswerWire(target.answer, correctionSources, value.binding.baseline as TaskBaselineReference | null, baseline) } };
}

/** The resource ref binds this hash before code enters the Worker; it is never taken from model arguments. */
export async function readReaderExecutionBinding(value: unknown, bindingSha256: string, documents: Pick<ReaderDocumentHost, "digest">): Promise<ReaderTaskBinding> {
  if (!isPlainObject(value) || validateSchema(value.binding, bindingSchema).length || !sha(bindingSha256)
    || await documents.digest(encode(value.binding)) !== bindingSha256) throw new Error("reader.task_document.binding_mismatch");
  return immutable(structuredClone(value.binding as unknown as ReaderTaskBinding));
}

export function parseReaderTaskBaseline(value: unknown, reference: TaskBaselineReference, ownerInstanceId: string): ReadingPackage {
  if (!isPlainObject(value) || !keys(value, "format,ownerInstanceId,package,version") || value.format !== "reading-task-baseline"
    || value.version !== READER_TASK_BASELINE_VERSION || value.ownerInstanceId !== ownerInstanceId || !validatePackage(value.package).valid) throw new Error("reader.task_document.invalid_baseline");
  const pkg = value.package as ReadingPackage;
  if (pkg.meta.id !== reference.packageId || pkg.meta.revision !== reference.packageRevision) throw new Error("reader.task_document.baseline_binding_mismatch");
  return immutable(structuredClone(pkg));
}

export async function validateReaderExecutionTarget(value: unknown, binding: ReaderTaskBinding, bindingSha256: string,
  documents: Pick<ReaderDocumentHost, "digest">, baseline: ReadingPackage | null): Promise<ReaderTaskDocument> {
  if (!isPlainObject(value) || !isPlainObject(value.target)) throw new Error("reader.task_document.invalid_document");
  let sourceVersions: ReaderTaskDocumentExpectation["sourceVersions"];
  if (binding.kind === "reading") {
    if (validateSchema(value.target.input, inputSchema).length) throw new Error("reader.task_document.invalid_reading_target");
    sourceVersions = (value.target.input as unknown as ReadingTaskTarget["input"]).sourceVersions;
  } else {
    if (validateSchema(value.target.question, readingQuestionSchema).length) throw new Error("reader.task_document.invalid_question_target");
    sourceVersions = (value.target.question as unknown as QuestionTaskTarget["question"]).sourceVersions;
  }
  return validateReaderTaskDocument(value, { kind: binding.kind, ...binding.identity, inputSha256: binding.inputSha256,
    targetBindingSha256: bindingSha256, baseline: binding.baseline, sourceVersions }, binding.ownerInstanceId, documents, baseline);
}

export function decodeReaderExecutionTarget(value: unknown, binding: ReaderTaskBinding, bindingSha256: string,
  documents: Pick<ReaderDocumentHost, "digest">, baseline: ReadingPackage | null): Promise<ReaderTaskDocument> {
  return validateReaderExecutionTarget(restoreReaderTaskDocumentWire(value, baseline), binding, bindingSha256, documents, baseline);
}

/** Registry belongs to the original controller, not to individual tool calls. */
export class ReaderTaskDocumentRegistry {
  private readonly stores = new Map<string, UserDataDocumentStore>();
  constructor(private readonly documents: ReaderDocumentHost, private readonly ownerInstanceId: string) {}

  store(namespace: string): UserDataDocumentStore {
    let store = this.stores.get(namespace);
    if (!store) { store = this.documents.store(namespace); this.stores.set(namespace, store); }
    return store;
  }

  operation<T>(namespace: string, work: (store: UserDataDocumentStore) => Promise<T>, grantedPort?: UserDataDocumentOperationPort): Promise<T> {
    const store = this.store(namespace);
    return grantedPort === undefined ? work(store) : this.documents.withGrantedPort(namespace, grantedPort, work);
  }

  async createBaseline(namespace: string, pkg: ReadingPackage): Promise<TaskBaselineReference> {
    if (!/^reading-base-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/u.test(namespace)
      || !validatePackage(pkg).valid || encode(pkg).byteLength > MAX_FORM_DRAFT_BYTES) throw new Error("reader.task_document.invalid_baseline");
    const baselineRecord: ReaderTaskBaselineDocument = { format: "reading-task-baseline", version: READER_TASK_BASELINE_VERSION, ownerInstanceId: this.ownerInstanceId, package: structuredClone(pkg) };
    const bytes = encode(baselineRecord);
    await this.createOnly(namespace, bytes);
    return { namespace, packageId: pkg.meta.id, packageRevision: pkg.meta.revision, sha256: await this.documents.digest(bytes) };
  }

  async readBaseline(reference: TaskBaselineReference, grantedPort?: UserDataDocumentOperationPort): Promise<ReadingPackage> {
    const snapshot = await this.operation(reference.namespace, store => store.load(), grantedPort);
    if (snapshot.bytes === null || snapshot.recovered || await this.documents.digest(snapshot.bytes) !== reference.sha256) throw new Error("reader.task_document.baseline_unconfirmed");
    const value: unknown = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(snapshot.bytes));
    return parseReaderTaskBaseline(value, reference, this.ownerInstanceId);
  }

  async createTarget(namespace: string, identity: TaskIdentity, target: ReadingTaskTarget | QuestionTaskTarget,
    baseline: TaskBaselineReference | null = null, priorAnswers: readonly QuestionPriorAnswerInput[] = []): Promise<{ binding: ReaderTaskBinding; bindingSha256: string }> {
    if (!/^reading-task-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/u.test(namespace)) throw new Error("reader.task_document.invalid_namespace");
    const kind = "draft" in target ? "reading" : "question";
    if (kind === "reading" && (!same((target as ReadingTaskTarget).input.identity, identity) || baseline !== null || priorAnswers.length)
      || kind === "question" && (baseline === null || (target as QuestionTaskTarget).question.requestRef !== identity.requestRef || (target as QuestionTaskTarget).question.targetRef !== identity.targetRef)) throw new Error("reader.task_document.binding_mismatch");
    if (validateSchema(identity, identitySchema).length) throw new Error("reader.task_document.binding_mismatch");
    if (kind === "reading") {
      const reading = parseReadingTarget(target);
      if (reading.draft.revision !== 1 || reading.draft.seal !== null) throw new Error("reader.task_document.initial_draft_required");
      if (reading.draft.package.meta.assets.some(asset => asset.artifactSha256 !== undefined)) throw new Error("reader.task_document.initial_output_declaration");
    } else {
      const pkg = await this.readBaseline(baseline!);
      const selected = validateQuestionPriorAnswerInputs((target as QuestionTaskTarget).question, pkg, priorAnswers);
      const question = parseQuestionTarget(target, pkg, selected);
      if (question.revision !== 1 || question.answer !== null) throw new Error("reader.task_document.initial_draft_required");
    }
    const binding: ReaderTaskBinding = { ownerInstanceId: this.ownerInstanceId, kind, identity: structuredClone(identity), inputSha256: "", baseline: baseline ? structuredClone(baseline) : null };
    const common: Pick<ReaderTaskDocument, "format" | "version" | "binding" | "attempts"> = {
      format: "reading-task-target", version: READER_TASK_DOCUMENT_VERSION, binding, attempts: [],
    };
    const targetRecord: ReaderTaskDocument = kind === "reading"
      ? { ...common, kind, target: structuredClone(target as ReadingTaskTarget), priorAnswers: [] }
      : { ...common, kind, target: structuredClone(target as QuestionTaskTarget), priorAnswers: structuredClone([...priorAnswers]) };
    binding.inputSha256 = await this.documents.digest(encode(frozenInput(targetRecord)));
    const bytes = serializeReaderTaskDocument(targetRecord);
    if (bytes.byteLength > MAX_READER_TASK_DOCUMENT_BYTES) throw new Error("reader.task_document.too_large");
    await this.createOnly(namespace, bytes);
    return { binding: immutable(binding), bindingSha256: await this.documents.digest(encode(binding)) };
  }

  async load(expected: ManagedReaderTaskEntry, grantedPort?: UserDataDocumentOperationPort, baselineGrantedPort?: UserDataDocumentOperationPort): Promise<ReaderTaskDocumentReceipt> {
    const baseline = expected.baseline ? await this.readBaseline(expected.baseline, baselineGrantedPort ?? grantedPort) : null;
    return this.operation(expected.targetNamespace, async store => {
      const snapshot = await store.load();
      if (snapshot.bytes === null || snapshot.recovered) throw new Error("reader.task_document.target_unconfirmed");
      const value: unknown = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(snapshot.bytes));
      const targetRecord = await validateReaderTaskDocument(restoreReaderTaskDocumentWire(value, baseline), expected, this.ownerInstanceId, this.documents, baseline);
      return { document: targetRecord, storeRevision: snapshot.revision, sha256: await this.documents.digest(snapshot.bytes), bindingSha256: expected.targetBindingSha256 };
    }, grantedPort);
  }

  async save(expected: ManagedReaderTaskEntry, previous: ReaderTaskDocumentReceipt, targetRecord: ReaderTaskDocument,
    grantedPort?: UserDataDocumentOperationPort): Promise<ReaderTaskDocumentReceipt> {
    const baseline = expected.baseline ? await this.readBaseline(expected.baseline, grantedPort) : null;
    const validated = await validateReaderTaskDocument(targetRecord, expected, this.ownerInstanceId, this.documents, baseline);
    const bytes = serializeReaderTaskDocument(validated);
    return this.operation(expected.targetNamespace, async store => {
      const saved = await store.save(previous.storeRevision, bytes);
      const actual = await store.load();
      this.verifySaved(bytes, saved, actual);
      return { document: validated, storeRevision: actual.revision, sha256: await this.documents.digest(bytes), bindingSha256: expected.targetBindingSha256 };
    }, grantedPort);
  }

  private async createOnly(namespace: string, bytes: Uint8Array): Promise<void> {
    await this.operation(namespace, async store => {
      const current = await store.load();
      if (current.recovered) throw new Error("reader.task_document.recovered_readonly");
      if (current.bytes !== null) {
        if (current.bytes.byteLength !== bytes.byteLength || current.bytes.some((value, index) => value !== bytes.at(index))) throw new Error("reader.task_document.create_conflict");
        return;
      }
      const saved = await store.save(0, bytes);
      this.verifySaved(bytes, saved, await store.load());
    });
  }

  private verifySaved(bytes: Uint8Array, saved: UserDataDocumentSnapshot, actual: UserDataDocumentSnapshot): void {
    if (saved.bytes === null || actual.bytes === null || saved.recovered || actual.recovered || saved.revision !== actual.revision
      || actual.bytes.byteLength !== bytes.byteLength || actual.bytes.some((value, index) => value !== bytes.at(index))) throw new Error("reader.task_document.save_unconfirmed");
  }
}
