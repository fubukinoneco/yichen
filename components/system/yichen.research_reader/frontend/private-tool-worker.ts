import type { ComponentWorkbenchJsonValue, PrivateToolDomainOutcome, PrivateToolWorkerContext, PrivateToolWorkerDocumentSnapshot, PrivateToolWorkerTool } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/llm-workbench.js";
import { userDataDocumentSha256 } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/component-user-data.js";
import { canonicalReadingJson } from "./domain/json.js";
import { isPlainObject } from "./domain/records.js";
import type { ReadingPackage } from "./domain/types.js";
import { decideQuestionPrivateTool, decideReadingPrivateTool } from "./private-tool-operations.js";
import { READER_BASELINE_RESOURCE_PREFIX, READER_PRIVATE_COMMIT_ROUNDS, READER_PRIVATE_PACKAGE_ID, READER_PRIVATE_PACKAGE_VERSION, READER_PRIVATE_TOOL_RESULT_BYTES, READER_TARGET_RESOURCE_PREFIX } from "./private-tools.js";
import { decodeReaderExecutionTarget, MAX_READER_TASK_DOCUMENT_BYTES, parseReaderTaskBaseline, readReaderExecutionBinding, serializeReaderTaskDocument, validateReaderExecutionTarget,
  type ReaderTaskAttempt, type ReaderTaskDocument } from "./task-documents.js";

const MAX_ATTEMPT_BYTES = 4 * 1024 * 1024;
const digest = (value: unknown): value is string => typeof value === "string" && /^[0-9a-f]{64}$/u.test(value);
const encode = (value: unknown) => new TextEncoder().encode(canonicalReadingJson(value));
const hash = (value: unknown) => userDataDocumentSha256(encode(value));
const json = (value: unknown) => JSON.parse(canonicalReadingJson(value)) as ComponentWorkbenchJsonValue;
const same = (left: unknown, right: unknown) => canonicalReadingJson(left) === canonicalReadingJson(right);
const businessRevision = (value: ReaderTaskDocument) => value.kind === "reading" ? value.target.draft.revision : value.target.revision;

type Payload = { kind: "inline"; value: ComponentWorkbenchJsonValue } | { kind: "immutable"; sha256: string }
  | { kind: "span"; sha256: string; sourceRef: string; spanId: string; revision: number; disposition: string };
interface OutcomeFact { base: Omit<PrivateToolDomainOutcome, "result">; payload: Payload }
interface AttemptFact {
  format: "reader-private-attempt"; version: 1; identity_sha256: string; public_execution_ref: string; outcome: OutcomeFact | null;
}
interface LoadedTarget { resourceRef: string; bindingSha256: string; snapshot: PrivateToolWorkerDocumentSnapshot; body: ReaderTaskDocument; baseline: ReadingPackage | null }

class ReaderWorkerFault extends Error {}
const fault = (code: string) => new ReaderWorkerFault(code);
const unknown = (): PrivateToolDomainOutcome => ({ status: "outcome_unknown", disposition: "unknown", retryable: false, retry_after_unix_ms: null,
  result: { accepted: false, reconciliation_required: true }, error: { code: "reader.private_tool.outcome_unknown", message: "The original attempt needs verified readback.", retryable: false, details: {}, cause_ref: null } });
function failed(code: string, disposition = "validation_failed", retryable = false, businessDisposition = disposition): PrivateToolDomainOutcome {
  const safe = /^[a-zA-Z0-9_.:-]{1,192}$/u.test(code) ? code : "reader.private_tool.validation_failed";
  return { status: "failed", disposition, retryable, retry_after_unix_ms: null, result: { accepted: false, disposition: businessDisposition, reason: safe },
    error: { code: safe, message: "The bound target rejected this operation.", retryable, details: {}, cause_ref: null } };
}
const conflict = (cause: unknown) => cause instanceof Error && cause.message === "user_data.document.revision_conflict";

async function loadTarget(context: PrivateToolWorkerContext): Promise<LoadedTarget> {
  const targets = context.resources.filter(value => value.representation === "document" && value.resource_ref.startsWith(READER_TARGET_RESOURCE_PREFIX));
  const selected = targets[0];
  if (targets.length !== 1 || !selected || !selected.operations.includes("read")) throw fault("reader.private_tool.target_resource_missing");
  const bindingSha256 = selected.resource_ref.slice(READER_TARGET_RESOURCE_PREFIX.length);
  if (!digest(bindingSha256)) throw fault("reader.private_tool.target_resource_invalid");
  const snapshot = await context.loadDocument(selected.resource_ref);
  if (!snapshot.bytes || snapshot.recovered) throw fault("reader.private_tool.target_readonly");
  const raw: unknown = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(snapshot.bytes));
  const documents = { digest: userDataDocumentSha256 };
  const binding = await readReaderExecutionBinding(raw, bindingSha256, documents);
  let baseline: ReadingPackage | null = null;
  if (binding.baseline) {
    const ref = READER_BASELINE_RESOURCE_PREFIX + binding.baseline.sha256;
    const resource = context.resources.find(value => value.resource_ref === ref && value.representation === "document");
    if (!resource?.operations.includes("read") || resource.operations.includes("atomic_replace")) throw fault("reader.private_tool.baseline_resource_invalid");
    const saved = await context.loadDocument(ref);
    if (!saved.bytes || saved.recovered || await userDataDocumentSha256(saved.bytes) !== binding.baseline.sha256) throw fault("reader.private_tool.baseline_unconfirmed");
    baseline = parseReaderTaskBaseline(JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(saved.bytes)), binding.baseline, binding.ownerInstanceId);
  }
  if (context.resources.some(value => value.resource_ref !== selected.resource_ref && value.resource_ref !== (binding.baseline ? READER_BASELINE_RESOURCE_PREFIX + binding.baseline.sha256 : null))) throw fault("reader.private_tool.unexpected_resource");
  const body = await decodeReaderExecutionTarget(raw, binding, bindingSha256, documents, baseline);
  for (const attempt of body.attempts) if (readFact(attempt).public_execution_ref !== context.identity.public_execution_ref) throw fault("reader.private_tool.execution_mismatch");
  return { resourceRef: selected.resource_ref, bindingSha256, snapshot, body, baseline };
}

function readFact(attempt: ReaderTaskAttempt): AttemptFact {
  const value = attempt.result;
  if (!isPlainObject(value) || Object.keys(value).sort().join(",") !== "format,identity_sha256,outcome,public_execution_ref,version"
    || value.format !== "reader-private-attempt" || value.version !== 1 || !digest(value.identity_sha256)
    || typeof value.public_execution_ref !== "string" || !value.public_execution_ref
    || value.outcome !== null && (!isPlainObject(value.outcome) || Object.keys(value.outcome).sort().join(",") !== "base,payload"
      || !isPlainObject(value.outcome.base) || !isPlainObject(value.outcome.payload))) throw fault("reader.private_tool.attempt_fact_invalid");
  return value as unknown as AttemptFact;
}

function decide(body: ReaderTaskDocument, baseline: ReadingPackage | null, operation: string, args: unknown) {
  if (body.kind === "reading") {
    const next = decideReadingPrivateTool(body.target, operation, args);
    return { body: { ...body, target: next.target } as ReaderTaskDocument, value: next.value, changed: next.changed, duplicate: next.duplicate };
  }
  if (!baseline) throw fault("reader.private_tool.baseline_missing");
  const next = decideQuestionPrivateTool(body.target, baseline, body.priorAnswers, operation, args);
  return { body: { ...body, target: next.target } as ReaderTaskDocument, value: next.value, changed: next.changed, duplicate: next.duplicate };
}

async function outcomeFact(body: ReaderTaskDocument, operation: string, outcome: PrivateToolDomainOutcome): Promise<OutcomeFact> {
  const { result, ...base } = outcome;
  if (outcome.status === "succeeded" && ["research_reader.source.read", "research_reader.source.list", "research_reader.target.profile"].includes(operation))
    return { base, payload: { kind: "immutable", sha256: await hash(result) } };
  if (outcome.status === "succeeded" && operation === "research_reader.source.span" && body.kind === "reading") {
    const value = result as unknown as { disposition: string; revision: number; span: { id: string; sourceRef: string } };
    return { base, payload: { kind: "span", sha256: await hash(result), spanId: value.span.id, sourceRef: value.span.sourceRef, revision: value.revision, disposition: value.disposition } };
  }
  return { base, payload: { kind: "inline", value: result } };
}

async function readOutcome(loaded: LoadedTarget, attempt: ReaderTaskAttempt, context: PrivateToolWorkerContext, identitySha256: string, argumentsSha256: string): Promise<PrivateToolDomainOutcome> {
  const fact = readFact(attempt);
  if (fact.identity_sha256 !== identitySha256 || attempt.argumentsSha256 !== argumentsSha256) throw fault("reader.private_tool.attempt_conflict");
  if (attempt.phase !== "committed" || !fact.outcome) return unknown();
  const { base, payload } = fact.outcome;
  if (payload.kind === "inline") return { ...base, result: json(payload.value) };
  let value: unknown;
  if (payload.kind === "immutable") {
    if (!["research_reader.source.read", "research_reader.source.list", "research_reader.target.profile"].includes(context.identity.host_operation)) return unknown();
    const decision = decide(loaded.body, loaded.baseline, context.identity.host_operation, context.arguments);
    if (decision.changed) return unknown();
    value = decision.value;
  } else if (payload.kind === "span" && loaded.body.kind === "reading") {
    const span = loaded.body.target.draft.package.sources.find(source => source.id === payload.sourceRef)?.spans.find(row => row.id === payload.spanId);
    if (!span) return unknown();
    value = { accepted: true, disposition: payload.disposition, revision: payload.revision, span };
  } else return unknown();
  return await hash(value) === payload.sha256 ? { ...base, result: json(value) } : unknown();
}

function replaceAttempt(body: ReaderTaskDocument, attempt: ReaderTaskAttempt): ReaderTaskDocument {
  const exists = body.attempts.some(value => value.executionId === attempt.executionId && value.attemptRef === attempt.attemptRef);
  const attempts = exists ? body.attempts.map(value => value.executionId === attempt.executionId && value.attemptRef === attempt.attemptRef ? attempt : value) : [...body.attempts, attempt];
  if (attempts.length > 512 || encode(attempts).byteLength > MAX_ATTEMPT_BYTES) throw fault("reader.private_tool.journal_capacity");
  return { ...body, attempts };
}

async function saveConfirmed(context: PrivateToolWorkerContext, loaded: LoadedTarget, body: ReaderTaskDocument): Promise<LoadedTarget> {
  await validateReaderExecutionTarget(body, body.binding, loaded.bindingSha256, { digest: userDataDocumentSha256 }, loaded.baseline);
  const bytes = serializeReaderTaskDocument(body);
  const saved = await context.saveDocument(loaded.resourceRef, loaded.snapshot.revision, bytes);
  const actual = await context.loadDocument(loaded.resourceRef);
  if (saved.recovered || actual.recovered || saved.revision !== actual.revision || !actual.bytes
    || actual.bytes.byteLength !== bytes.byteLength || actual.bytes.some((value, index) => value !== bytes.at(index))) throw new Error("reader.private_tool.save_unconfirmed");
  return { ...loaded, body, snapshot: actual };
}

/** One isolated invocation. Identity and resource refs are host projections, never model fields. */
export const invokeResearchReaderTool: PrivateToolWorkerTool = async context => {
  if (context.identity.package_id !== READER_PRIVATE_PACKAGE_ID || context.identity.package_version !== READER_PRIVATE_PACKAGE_VERSION
    || context.identity.handler_ref !== context.identity.host_operation) return failed("reader.private_tool.binding_mismatch");
  let startedHere = false;
  try {
    const identitySha256 = await hash(context.identity), argumentsSha256 = await hash(context.arguments);
    for (let round = 0; round < READER_PRIVATE_COMMIT_ROUNDS; round++) {
      let loaded = await loadTarget(context);
      let attempt = loaded.body.attempts.find(value => value.executionId === context.identity.execution_id && value.attemptRef === context.identity.attempt_ref);
      if (attempt) {
        const fact = readFact(attempt);
        if (fact.identity_sha256 !== identitySha256 || attempt.argumentsSha256 !== argumentsSha256) throw fault("reader.private_tool.attempt_conflict");
        if (attempt.phase === "committed") return await readOutcome(loaded, attempt, context, identitySha256, argumentsSha256);
        if (context.operation === "reconcile" || !startedHere) return unknown();
      } else {
        if (context.operation === "reconcile" || startedHere) return unknown();
        attempt = { executionId: context.identity.execution_id, attemptRef: context.identity.attempt_ref, generation: context.identity.generation,
          idempotencyKey: context.identity.idempotency_key, requestSha256: context.identity.request_sha256,
          controllerRequestSha256: context.identity.controller_request_sha256, hostOperation: context.identity.host_operation, argumentsSha256,
          phase: "pending", beforeRevision: businessRevision(loaded.body), afterRevision: null,
          result: { format: "reader-private-attempt", version: 1, identity_sha256: identitySha256, public_execution_ref: context.identity.public_execution_ref, outcome: null } satisfies AttemptFact };
        try { loaded = await saveConfirmed(context, loaded, replaceAttempt(loaded.body, attempt)); startedHere = true; }
        catch (cause) { if (conflict(cause)) continue; throw cause; }
      }
      let next = loaded.body, outcome: PrivateToolDomainOutcome;
      try {
        const decision = decide(loaded.body, loaded.baseline, context.identity.host_operation, context.arguments);
        // Reserve the bounded domain outcome plus attempt metadata; the native HostResult remains outside this document.
        if (decision.body.kind === "question" && serializeReaderTaskDocument(decision.body).byteLength > MAX_READER_TASK_DOCUMENT_BYTES - READER_PRIVATE_TOOL_RESULT_BYTES - 16 * 1024) throw fault("reader.private_tool.target_capacity_reached");
        next = decision.body;
        outcome = { status: "succeeded", disposition: decision.duplicate ? "replayed" : "applied", retryable: false, retry_after_unix_ms: null, result: json(decision.value), error: null };
      } catch (cause) {
        const code = cause instanceof Error ? cause.message : "reader.private_tool.validation_failed";
        outcome = failed(code, "rejected", false, code.endsWith("revision_conflict") ? "revision_conflict" : "validation_failed");
      }
      const prior = readFact(attempt);
      const completed: ReaderTaskAttempt = { ...attempt, phase: "committed", afterRevision: businessRevision(next),
        result: { ...prior, outcome: await outcomeFact(next, context.identity.host_operation, outcome) } satisfies AttemptFact };
      try { await saveConfirmed(context, loaded, replaceAttempt(next, completed)); return outcome; }
      catch (cause) { if (conflict(cause)) continue; throw cause; }
    }
    return failed("reader.private_tool.concurrent_revision_conflict", startedHere ? "rejected" : "revision_conflict", true, "revision_conflict");
  } catch (cause) { return cause instanceof ReaderWorkerFault ? failed(cause.message, startedHere ? "rejected" : "validation_failed", false, "validation_failed") : unknown(); }
};
