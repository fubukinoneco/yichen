import { canonicalReadingJson } from "./domain/json.js";
import { validateSchema } from "./domain/validation.js";
import { validateQuestionRecords, type QuestionRecord } from "./question-state.js";
import { emptyReaderTaskOwner, isReaderTaskSettled, readerOwnerWithEntries, readerTaskHistoryReferenceSchema,
  type ManagedReaderTaskEntry, type ReaderTaskHistoryReference, type ReaderTaskOwnerState } from "./task-owner-state.js";
import type { ReaderTaskDocumentRegistry } from "./task-documents.js";
import type { ReaderDocumentHost } from "./host-ports.js";
import { validateReaderCorrectionReference } from "./question-correction-reference.js";

export const READER_TASK_HISTORY_VERSION = 1;
export const MAX_READER_HISTORY_PAGE_BYTES = 8 * 1024 * 1024;
export const MAX_READER_HISTORY_PAGE_ENTRIES = 64;
export interface ReaderTaskHistoryRecord {
  entry: ManagedReaderTaskEntry;
  question: QuestionRecord | null;
  outcome: "business_confirmed" | "unused" | "interrupted_unconfirmed";
}
export interface ReaderTaskHistoryPage {
  format: "reading-task-history";
  version: typeof READER_TASK_HISTORY_VERSION;
  ownerInstanceId: string;
  pageId: string;
  sequence: number;
  previous: ReaderTaskHistoryReference | null;
  records: ReaderTaskHistoryRecord[];
}
export interface ReaderTaskHistoryPlan { reference: ReaderTaskHistoryReference; page: ReaderTaskHistoryPage; bytes: Uint8Array }

const encode = (value: unknown) => new TextEncoder().encode(canonicalReadingJson(value));
const same = (left: unknown, right: unknown) => canonicalReadingJson(left) === canonicalReadingJson(right);
const record = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === "object" && !Array.isArray(value);
const uuid = (value: unknown): value is string => typeof value === "string" && /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/u.test(value);
export const readerHistoryOutcome = (entry: ManagedReaderTaskEntry): ReaderTaskHistoryRecord["outcome"] | null => entry.businessDelivery ? "business_confirmed"
  : entry.releaseKind === "unused" && isReaderTaskSettled(entry) ? "unused" : entry.interruption !== null ? "interrupted_unconfirmed" : null;

export function validateReaderHistoryReference(value: unknown, ownerInstanceId: string): ReaderTaskHistoryReference {
  if (validateSchema(value, readerTaskHistoryReferenceSchema).length) throw new Error("reader.history.invalid_reference");
  const reference = value as ReaderTaskHistoryReference;
  if (reference.ownerInstanceId !== ownerInstanceId || !uuid(reference.pageId) || reference.namespace !== `reading-history-${reference.pageId}`
    || reference.sizeBytes > MAX_READER_HISTORY_PAGE_BYTES) throw new Error("reader.history.invalid_reference");
  return structuredClone(reference);
}

export function parseReaderTaskHistoryPage(value: unknown, reference: ReaderTaskHistoryReference): ReaderTaskHistoryPage {
  validateReaderHistoryReference(reference, reference.ownerInstanceId);
  if (!record(value) || Object.keys(value).sort().join(",") !== "format,ownerInstanceId,pageId,previous,records,sequence,version"
    || value.format !== "reading-task-history" || value.version !== READER_TASK_HISTORY_VERSION || value.ownerInstanceId !== reference.ownerInstanceId
    || value.pageId !== reference.pageId || value.sequence !== reference.sequence || !Array.isArray(value.records)
    || value.records.length < 1 || value.records.length > MAX_READER_HISTORY_PAGE_ENTRIES || value.records.length !== reference.entryCount
    || encode(value).byteLength > MAX_READER_HISTORY_PAGE_BYTES) throw new Error("reader.history.invalid_page");
  if (value.previous !== null) {
    const previous = validateReaderHistoryReference(value.previous, reference.ownerInstanceId);
    if (previous.sequence !== reference.sequence - 1 || previous.pageId === reference.pageId || previous.namespace === reference.namespace) throw new Error("reader.history.invalid_chain");
  } else if (reference.sequence !== 1) throw new Error("reader.history.invalid_chain");
  const requests = new Set<string>();
  for (const item of value.records) {
    if (!record(item) || Object.keys(item).sort().join(",") !== "entry,outcome,question") throw new Error("reader.history.invalid_record");
    const owner = readerOwnerWithEntries(emptyReaderTaskOwner(reference.ownerInstanceId), [item.entry as ManagedReaderTaskEntry]);
    const entry = owner.entries[0]!;
    if (requests.has(entry.requestRef) || readerHistoryOutcome(entry) !== item.outcome || item.outcome === null) throw new Error("reader.history.invalid_record");
    requests.add(entry.requestRef);
    if (item.question !== null) {
      const question = validateQuestionRecords([item.question], null)[0]!;
      if (entry.kind !== "question" || question.id !== entry.requestRef || question.context.targetRef !== entry.targetRef) throw new Error("reader.history.invalid_question");
      if (question.correctionReference) validateReaderCorrectionReference(question.correctionReference, question.context, question.answer, entry);
    }
  }
  return structuredClone(value) as unknown as ReaderTaskHistoryPage;
}

/** Immutable pages are confirmed before the original owner shrinks its active index. */
export async function prepareReaderHistoryPage(owner: ReaderTaskOwnerState, pageId: string, records: ReaderTaskHistoryRecord[], documents: ReaderDocumentHost): Promise<ReaderTaskHistoryPlan> {
  if (!uuid(pageId) || records.length < 1 || records.length > MAX_READER_HISTORY_PAGE_ENTRIES) throw new Error("reader.history.invalid_page");
  const page: ReaderTaskHistoryPage = { format: "reading-task-history", version: READER_TASK_HISTORY_VERSION, ownerInstanceId: owner.ownerInstanceId,
    pageId, sequence: (owner.history?.sequence ?? 0) + 1, previous: owner.history, records: structuredClone(records) };
  const bytes = encode(page);
  if (bytes.byteLength > MAX_READER_HISTORY_PAGE_BYTES) throw new Error("reader.history.page_too_large");
  const reference: ReaderTaskHistoryReference = { namespace: `reading-history-${pageId}`, pageId, ownerInstanceId: owner.ownerInstanceId,
    sequence: page.sequence, sha256: await documents.digest(bytes), sizeBytes: bytes.byteLength, entryCount: records.length };
  parseReaderTaskHistoryPage(page, reference);
  return { reference, page, bytes };
}

export async function persistReaderHistoryPage(plan: ReaderTaskHistoryPlan, registry: ReaderTaskDocumentRegistry, documents: ReaderDocumentHost): Promise<void> {
  await registry.operation(plan.reference.namespace, async store => {
    const current = await store.load();
    if (current.recovered) throw new Error("reader.history.page_unconfirmed");
    if (current.bytes !== null && (current.bytes.byteLength !== plan.bytes.byteLength || current.bytes.some((byte, index) => byte !== plan.bytes.at(index)))) throw new Error("reader.history.immutable_conflict");
    // save also reconciles an earlier unknown publication of these exact bytes.
    const saved = await store.save(0, plan.bytes), actual = await store.load();
    if (saved.revision !== actual.revision || actual.bytes === null || actual.recovered || actual.bytes.byteLength !== plan.reference.sizeBytes
      || await documents.digest(actual.bytes) !== plan.reference.sha256 || actual.bytes.some((byte, index) => byte !== plan.bytes.at(index))) throw new Error("reader.history.page_unconfirmed");
  });
}

export async function loadReaderHistoryPage(reference: ReaderTaskHistoryReference, registry: ReaderTaskDocumentRegistry, documents: ReaderDocumentHost): Promise<ReaderTaskHistoryPage> {
  validateReaderHistoryReference(reference, reference.ownerInstanceId);
  const loaded = await registry.operation(reference.namespace, store => store.load());
  if (loaded.bytes === null || loaded.recovered || loaded.bytes.byteLength !== reference.sizeBytes || await documents.digest(loaded.bytes) !== reference.sha256) throw new Error("reader.history.page_unconfirmed");
  const text = new TextDecoder("utf-8", { fatal: true }).decode(loaded.bytes), value: unknown = JSON.parse(text);
  if (canonicalReadingJson(value) !== text) throw new Error("reader.history.noncanonical_page");
  return parseReaderTaskHistoryPage(value, reference);
}

export function sameReaderHistoryReference(left: ReaderTaskHistoryReference | null, right: ReaderTaskHistoryReference | null): boolean { return same(left, right); }
