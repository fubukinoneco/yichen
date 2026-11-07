import { canonicalReadingJson } from "./domain/json.js";
import { bindExecution, markSubmissionUnknown, requestCancellation } from "./domain/workbench.js";
import { validateSchema } from "./domain/validation.js";
import type { JsonSchema } from "./domain/schema.js";
import type { DeliveryEntry, DeliveryLedger, TaskIdentity, WorkbenchTaskRequest } from "./domain/types.js";
import type { ComponentWorkbenchTerminalReportAckResponse, PrivateToolOwnerBusinessFinalization, PrivateToolOwnerConsumptionBinding, PrivateToolOwnerConsumptionReceipt, PrivateToolOwnerFinishReceipt, PrivateToolOwnerNativeAcknowledgementRequest } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/llm-workbench.js";

export const READER_TASK_OWNER_VERSION = 3;
export const MAX_UNSETTLED_READER_TASKS = 8;
export const MAX_READER_TASK_DESCRIPTORS = 64;
export const MAX_READER_TASK_LEDGER_BYTES = 2 * 1024 * 1024;

export interface TaskBaselineReference { namespace: string; packageId: string; packageRevision: number; sha256: string }
export interface TaskTerminalBinding {
  reportRef: string; executionRef: string; taskPortRef: string; reportSha256: string; finalRecordSha256: string;
  status: "completed" | "failed" | "blocked" | "cancelled";
}
export interface TaskOwnerReceipt {
  receiptRef: string; receiptSha256: string; ownerStateRevision: number;
}
export interface ReaderTaskDeliveryRecord {
  schema_version: "1.0"; consumption_receipt_ref: string; consumption_receipt_sha256: string;
  ack_key: string; report_ref: string; disposition: "accepted" | "dropped"; acknowledged_at_unix_ms: number;
}
export type ReaderNativeAckRequest = PrivateToolOwnerNativeAcknowledgementRequest;
export interface ReaderNativeAcknowledgement { request: ReaderNativeAckRequest; response: ComponentWorkbenchTerminalReportAckResponse | null }
export interface ReaderBusinessDelivery { stateRevision: number; bodySha256: string }
export interface ReaderTaskHistoryReference {
  namespace: string; pageId: string; ownerInstanceId: string; sequence: number; sha256: string; sizeBytes: number; entryCount: number;
}
export interface ReaderNativeHandoff {
  handoffBinding: PrivateToolOwnerConsumptionBinding | null;
  deliveryRecord: ReaderTaskDeliveryRecord | null;
}
export interface ManagedReaderTaskEntry extends DeliveryEntry {
  kind: "reading" | "question";
  targetNamespace: string;
  targetRevision: number;
  scopeRef: string;
  inputSha256: string;
  targetBindingSha256: string;
  baseline: TaskBaselineReference | null;
  cancelIdempotencyKey: string;
  terminalBinding: TaskTerminalBinding | null;
  ownerReceipt: TaskOwnerReceipt | null;
  ackAttempt: "not_sent" | "unknown" | "confirmed";
  releaseKind: "unused" | "handoff" | null;
  releaseReceiptRef: string | null;
  ackIdempotencyKey: string;
  handoffTargetSha256: string | null;
  handoffBinding: PrivateToolOwnerConsumptionBinding | null;
  deliveryRecord: ReaderTaskDeliveryRecord | null;
  nativeConsumptionReceipt: PrivateToolOwnerConsumptionReceipt | null;
  nativeAcknowledgement: ReaderNativeAcknowledgement | null;
  nativeFinish: PrivateToolOwnerFinishReceipt | null;
  nativeBusinessFinalization: PrivateToolOwnerBusinessFinalization | null;
  businessDelivery: ReaderBusinessDelivery | null;
  interruption: "application_restart" | "workbench_restart" | null;
}
export interface ReaderTaskOwnerState {
  format: "reading-task-owner";
  version: typeof READER_TASK_OWNER_VERSION;
  ownerInstanceId: string;
  entries: ManagedReaderTaskEntry[];
  nativeHandoffs: Record<string, ReaderNativeHandoff>;
  history: ReaderTaskHistoryReference | null;
}

const text = (maxLength: number): JsonSchema => ({ type: "string", minLength: 1, maxLength });
const positive: JsonSchema = { type: "integer", minimum: 1, maximum: Number.MAX_SAFE_INTEGER };
const sha: JsonSchema = { type: "string", pattern: "^[0-9a-f]{64}$", minLength: 64, maxLength: 64 };
const namespace: JsonSchema = { type: "string", pattern: "^[a-z][a-z0-9-]{0,63}$", maxLength: 64 };
const object = (properties: Record<string, JsonSchema>): JsonSchema => ({ type: "object", properties, required: Object.keys(properties), additionalProperties: false });
const nullable = (schema: JsonSchema): JsonSchema => ({ anyOf: [schema, { type: "null" }] });
const enumeration = (...values: string[]): JsonSchema => ({ type: "string", enum: values });
const array = (items: JsonSchema, maxItems: number): JsonSchema => ({ type: "array", items, maxItems });
const natural: JsonSchema = { type: "integer", minimum: 0, maximum: Number.MAX_SAFE_INTEGER };
const pairSchema: JsonSchema = { ...array(nullable(sha), 2), minItems: 2 };
const handoffSchema = object({ schema_version: enumeration("1.0"), execution_ref: text(256), task_port_ref: text(256), report_ref: text(256),
  report_sha256: sha, final_record_sha256: sha, target_ref: text(256), target_sha256: sha, disposition: enumeration("accepted", "dropped") });
const deliverySchema = object({ schema_version: enumeration("1.0"), consumption_receipt_ref: text(256), consumption_receipt_sha256: sha,
  ack_key: text(256), report_ref: text(256), disposition: enumeration("accepted", "dropped"), acknowledged_at_unix_ms: natural });
const finalizationLocatorSchema = object({ schema_version: enumeration("1.0"), finalization_id: sha, relative_path: text(4096),
  identity: object({ person_id: text(512), workspace_id: text(512), principal_id: text(512), device_id: text(512), component_id: text(512), instance_id: text(512), epoch_sha256: sha }),
  task: object({ loan_id: text(256), declaration_sha256: sha, task_port_ref: text(256), caller_idempotency_key: text(256), external_task_ref: nullable(text(256)), execution_ref: text(256) }) });
const consumptionReceiptSchema = object({ schema_version: enumeration("1.0"), receipt_ref: text(256), receipt_sha256: sha, loan_id: text(256),
  binding: handoffSchema, resource_ref: text(256), store_relative_path: text(2048), revision: positive, body_sha256: sha, head_sha256: sha,
  head_pair_sha256: pairSchema, size_bytes: positive, write_generation: positive, binding_pointer: text(2048), finalization: finalizationLocatorSchema });
const acknowledgementRequestSchema = object({ schema_version: enumeration("2.0"), operation: enumeration("llm.task.terminal-report.ack"),
  caller_idempotency_key: text(256), report_ref: text(256), disposition: enumeration("accepted", "dropped"), reason: nullable(text(2000)) });
const acknowledgementResponseSchema = object({ schema_version: enumeration("2.0"), operation: enumeration("llm.task.terminal-report.ack.result"),
  caller_idempotency_key: text(256), report_ref: text(256), disposition: enumeration("accepted", "dropped"), acknowledged: { type: "boolean", enum: [true] },
  acknowledged_at_unix_ms: natural, error: { type: "null" } });
const businessFinalizationSchema = object({ format: enumeration("yichen-caller-handoff-finalization"), version: { type: "integer", enum: [1] },
  state: enumeration("delivery_finalized_release_pending"), finalization_id: sha, receipt_ref: text(256), receipt_sha256: sha, runtime_evidence: enumeration("original_runtime"),
  consumption_receipt: consumptionReceiptSchema, acknowledgement_request: acknowledgementRequestSchema, acknowledgement_response: acknowledgementResponseSchema,
  delivery: object({ resource_ref: text(256), store_relative_path: text(2048), revision: positive, body_sha256: sha, head_sha256: sha, head_pair_sha256: pairSchema,
    size_bytes: positive, binding_pointer: text(2048), delivery_pointer: text(2048) }), runtime_release: enumeration("unattested") });
const finishReceiptSchema = object({ schema_version: enumeration("1.0"), loan_id: text(256), resource_ref: text(256), store_relative_path: text(2048),
  revision: positive, body_sha256: sha, head_pair_sha256: pairSchema, delivery_pointer: text(2048), consumption_receipt_ref: text(256),
  acknowledged_at_unix_ms: natural, receipt_ref: text(256), receipt_sha256: sha, fully_released: { type: "boolean", enum: [true] }, business_finalization: businessFinalizationSchema });
export const readerTaskHistoryReferenceSchema = object({ namespace, pageId: text(36), ownerInstanceId: text(512), sequence: positive,
  sha256: sha, sizeBytes: positive, entryCount: { type: "integer", minimum: 1, maximum: 64 } });
const sourceVersion = object({ sourceRef: text(128), version: text(128) });
const requestSchema = object({
  caller_idempotency_key: text(200), external_task_ref: text(256), goal: text(32768),
  acceptance_contract: object({ summary: text(32768), criteria: array(text(32768), 128), forbidden_outcomes: array(text(32768), 128), output_schema_ref: text(256) }),
  context: { type: "object" }, asset_bindings: array({ type: "object" }, 0), business_input: { type: "object" },
});
const entryFields: Record<string, JsonSchema> = {
  requestRef: text(256), idempotencyKey: text(200), targetRef: text(256), sourceVersions: array(sourceVersion, 10000), requestSnapshot: requestSchema,
  expectedHeadRevision: nullable(positive), publicationIntentRef: text(256), intentValid: { type: "boolean" }, requiresConfirmation: { type: "boolean" },
  executionRef: nullable(text(256)), submission: enumeration("prepared", "unknown", "submitted"), cancelRequested: { type: "boolean" },
  reportRef: nullable(text(256)), consumption: enumeration("pending", "accepted", "quarantined"), ack: enumeration("pending", "ready", "acked"),
  activatedRevision: nullable(positive), reason: nullable(text(2000)), kind: enumeration("reading", "question"), targetNamespace: namespace,
  targetRevision: positive, scopeRef: text(256), inputSha256: sha, targetBindingSha256: sha,
  baseline: nullable(object({ namespace, packageId: text(128), packageRevision: positive, sha256: sha })), cancelIdempotencyKey: text(200),
  terminalBinding: nullable(object({ reportRef: text(256), executionRef: text(256), taskPortRef: text(256), reportSha256: sha, finalRecordSha256: sha,
    status: enumeration("completed", "failed", "blocked", "cancelled") })),
  ownerReceipt: nullable(object({ receiptRef: text(256), receiptSha256: sha, ownerStateRevision: positive })),
  ackAttempt: enumeration("not_sent", "unknown", "confirmed"), releaseKind: nullable(enumeration("unused", "handoff")), releaseReceiptRef: nullable(text(256)),
};
const entrySchema = object({ ...entryFields,
  ackIdempotencyKey: text(256), handoffTargetSha256: nullable(sha),
  handoffBinding: nullable(handoffSchema), deliveryRecord: nullable(deliverySchema),
  nativeConsumptionReceipt: nullable(consumptionReceiptSchema),
  nativeAcknowledgement: nullable(object({ request: acknowledgementRequestSchema, response: nullable(acknowledgementResponseSchema) })),
  nativeFinish: nullable(finishReceiptSchema), nativeBusinessFinalization: nullable(businessFinalizationSchema), businessDelivery: nullable(object({ stateRevision: positive, bodySha256: sha })),
  interruption: nullable(enumeration("application_restart", "workbench_restart")),
});
export const readerTaskOwnerSchema: JsonSchema = object({
  format: enumeration("reading-task-owner"), version: { type: "integer", enum: [READER_TASK_OWNER_VERSION] },
  ownerInstanceId: text(512), entries: array(entrySchema, MAX_READER_TASK_DESCRIPTORS),
  nativeHandoffs: { type: "object" }, history: nullable(readerTaskHistoryReferenceSchema),
});

function immutable<T>(value: T): T {
  if (value !== null && typeof value === "object") {
    for (const child of Object.values(value)) immutable(child);
    Object.freeze(value);
  }
  return value;
}
export const isReaderTaskSettled = (entry: ManagedReaderTaskEntry) => entry.releaseKind !== null && entry.releaseReceiptRef !== null;
export const isReaderTaskActive = (entry: ManagedReaderTaskEntry) => entry.interruption === null && entry.businessDelivery === null && !isReaderTaskSettled(entry);

export function readerNativeHandoffs(entries: readonly ManagedReaderTaskEntry[]): Record<string, ReaderNativeHandoff> {
  return Object.fromEntries(entries.filter(entry => entry.handoffBinding !== null).map(entry => [entry.requestRef,
    { handoffBinding: entry.handoffBinding, deliveryRecord: entry.deliveryRecord }]));
}
export function readerHandoffPointer(requestRef: string, field: keyof ReaderNativeHandoff): string {
  return `/taskOwner/nativeHandoffs/${requestRef.replaceAll("~", "~0").replaceAll("/", "~1")}/${field}`;
}
export function readerOwnerWithEntries(state: ReaderTaskOwnerState, entries: ManagedReaderTaskEntry[]): ReaderTaskOwnerState {
  return validateReaderTaskOwner({ ...state, entries, nativeHandoffs: readerNativeHandoffs(entries) }, state.ownerInstanceId);
}

export function emptyReaderTaskOwner(ownerInstanceId: string): ReaderTaskOwnerState {
  return validateReaderTaskOwner({ format: "reading-task-owner", version: READER_TASK_OWNER_VERSION, ownerInstanceId, entries: [], nativeHandoffs: {}, history: null }, ownerInstanceId);
}

export function validateReaderTaskOwner(value: unknown, ownerInstanceId: string): ReaderTaskOwnerState {
  const body = canonicalReadingJson(value);
  if (new TextEncoder().encode(body).byteLength > MAX_READER_TASK_LEDGER_BYTES) throw new Error("reader.task_owner.invalid_state");
  if (validateSchema(value, readerTaskOwnerSchema).length) throw new Error("reader.task_owner.invalid_state");
  const state = value as ReaderTaskOwnerState;
  if (state.ownerInstanceId !== ownerInstanceId) throw new Error("reader.task_owner.instance_mismatch");
  if (Object.keys(state.nativeHandoffs).some(key => ["__proto__", "constructor", "prototype"].includes(key))
    || canonicalReadingJson(state.nativeHandoffs) !== canonicalReadingJson(readerNativeHandoffs(state.entries))) throw new Error("reader.task_owner.invalid_projection");
  if (state.history && (state.history.ownerInstanceId !== ownerInstanceId || !/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/u.test(state.history.pageId)
    || state.history.namespace !== `reading-history-${state.history.pageId}` || state.history.sizeBytes > 8 * 1024 * 1024)) throw new Error("reader.task_owner.invalid_history");
  const requests = new Set<string>(), keys = new Set<string>(), targets = new Set<string>(), namespaces = new Set<string>(), executions = new Set<string>(), reports = new Set<string>();
  let pending = 0;
  for (const entry of state.entries) {
    if (requests.has(entry.requestRef) || keys.has(entry.idempotencyKey) || targets.has(entry.targetRef) || namespaces.has(entry.targetNamespace)
      || ["__proto__", "constructor", "prototype"].includes(entry.requestRef) || /[\u0000-\u001f\u007f]/u.test(entry.requestRef)
      || !/^reading-task-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/u.test(entry.targetNamespace)
      || entry.requestSnapshot.caller_idempotency_key !== entry.idempotencyKey || entry.requestSnapshot.external_task_ref !== entry.requestRef
      || entry.requestSnapshot.business_input.request_ref !== entry.requestRef || entry.requestSnapshot.business_input.target_ref !== entry.targetRef
      || entry.requestSnapshot.business_input.target_revision !== entry.targetRevision || entry.requestSnapshot.business_input.scope_ref !== entry.scopeRef
      || entry.requestSnapshot.business_input.publication_intent_ref !== entry.publicationIntentRef || entry.requestSnapshot.business_input.expected_head_revision !== entry.expectedHeadRevision
      || canonicalReadingJson(entry.requestSnapshot.business_input.source_versions) !== canonicalReadingJson(entry.sourceVersions.map(source => ({ source_ref: source.sourceRef, source_version: source.version })))
      || entry.requestSnapshot.acceptance_contract.output_schema_ref !== (entry.kind === "reading" ? "schema:reading-package-v1" : "schema:reading-answer-v1")
      || entry.kind === "question" && entry.baseline === null
      || entry.kind === "question" && entry.baseline && (entry.requestSnapshot.business_input.baseline_package_ref !== entry.baseline.packageId || entry.requestSnapshot.business_input.baseline_revision !== entry.baseline.packageRevision)
      || entry.baseline && !/^reading-base-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/u.test(entry.baseline.namespace)
      || new Set(entry.sourceVersions.map(source => source.sourceRef)).size !== entry.sourceVersions.length
      || entry.executionRef !== null && executions.has(entry.executionRef)
      || entry.submission === "submitted" && entry.executionRef === null
      || entry.executionRef !== null && entry.submission !== "submitted"
      || entry.cancelRequested && entry.intentValid
      || entry.terminalBinding !== null && (entry.terminalBinding.executionRef !== entry.executionRef || reports.has(entry.terminalBinding.reportRef))
      || entry.reportRef !== null && entry.reportRef !== entry.terminalBinding?.reportRef
      || entry.consumption === "pending" && (entry.reportRef !== null || entry.ack !== "pending" || entry.ownerReceipt !== null || entry.ackAttempt !== "not_sent")
      || entry.consumption !== "pending" && (entry.reportRef === null || entry.terminalBinding === null || entry.ack === "pending")
      || entry.consumption === "accepted" && (entry.activatedRevision === null || entry.reason !== null)
      || entry.consumption === "quarantined" && (entry.activatedRevision !== null || !entry.reason)
      || entry.ack === "acked" && (entry.ackAttempt !== "confirmed" || entry.ownerReceipt === null)
      || entry.ackAttempt === "confirmed" && entry.ack !== "acked"
      || (entry.releaseKind === null) !== (entry.releaseReceiptRef === null)
      || entry.releaseKind === "handoff" && (entry.ack !== "acked" || entry.ownerReceipt === null)
      || entry.releaseKind === "unused" && (entry.executionRef !== null || entry.submission === "submitted" || entry.terminalBinding !== null || entry.consumption !== "pending")
      || entry.handoffBinding !== null && (entry.terminalBinding === null || entry.reportRef === null || entry.consumption === "pending"
        || entry.handoffBinding.execution_ref !== entry.executionRef || entry.handoffBinding.task_port_ref !== entry.terminalBinding.taskPortRef
        || entry.handoffBinding.report_ref !== entry.reportRef || entry.handoffBinding.report_sha256 !== entry.terminalBinding.reportSha256
        || entry.handoffBinding.final_record_sha256 !== entry.terminalBinding.finalRecordSha256 || entry.handoffBinding.target_ref !== entry.targetRef
        || entry.handoffBinding.target_sha256 !== entry.handoffTargetSha256 || entry.handoffBinding.disposition !== (entry.consumption === "accepted" ? "accepted" : "dropped"))
      || entry.deliveryRecord !== null && (entry.ownerReceipt === null || entry.ack !== "acked" || entry.ackAttempt !== "confirmed"
        || entry.deliveryRecord.consumption_receipt_ref !== entry.ownerReceipt.receiptRef || entry.deliveryRecord.consumption_receipt_sha256 !== entry.ownerReceipt.receiptSha256
        || entry.deliveryRecord.ack_key !== entry.ackIdempotencyKey || entry.deliveryRecord.report_ref !== entry.reportRef
        || entry.deliveryRecord.disposition !== (entry.consumption === "accepted" ? "accepted" : "dropped"))
      || (entry.ownerReceipt === null) !== (entry.nativeConsumptionReceipt === null)
      || entry.nativeConsumptionReceipt !== null && (entry.handoffBinding === null || canonicalReadingJson(entry.nativeConsumptionReceipt.binding) !== canonicalReadingJson(entry.handoffBinding)
        || entry.nativeConsumptionReceipt.receipt_ref !== entry.ownerReceipt?.receiptRef || entry.nativeConsumptionReceipt.receipt_sha256 !== entry.ownerReceipt.receiptSha256
        || entry.nativeConsumptionReceipt.revision !== entry.ownerReceipt.ownerStateRevision
        || entry.nativeConsumptionReceipt.binding_pointer !== readerHandoffPointer(entry.requestRef, "handoffBinding")
        || entry.nativeConsumptionReceipt.finalization.identity.component_id !== "yichen.research_reader" || entry.nativeConsumptionReceipt.finalization.identity.instance_id !== ownerInstanceId
        || entry.nativeConsumptionReceipt.finalization.task.loan_id !== entry.nativeConsumptionReceipt.loan_id
        || entry.nativeConsumptionReceipt.finalization.task.execution_ref !== entry.executionRef
        || entry.nativeConsumptionReceipt.finalization.task.task_port_ref !== entry.terminalBinding?.taskPortRef
        || entry.nativeConsumptionReceipt.finalization.task.caller_idempotency_key !== entry.idempotencyKey
        || entry.nativeConsumptionReceipt.finalization.task.external_task_ref !== entry.requestRef
        || entry.nativeConsumptionReceipt.finalization.relative_path !== `${entry.nativeConsumptionReceipt.store_relative_path}/handoff-finalization/${entry.nativeConsumptionReceipt.finalization.finalization_id}.json`)
      || entry.nativeAcknowledgement !== null && (entry.ownerReceipt === null
        || entry.nativeAcknowledgement.request.caller_idempotency_key !== entry.ackIdempotencyKey || entry.nativeAcknowledgement.request.report_ref !== entry.reportRef
        || entry.nativeAcknowledgement.request.disposition !== (entry.consumption === "accepted" ? "accepted" : "dropped")
        || entry.nativeAcknowledgement.request.reason !== (entry.consumption === "accepted" ? null : entry.reason)
        || entry.nativeAcknowledgement.response !== null && (entry.ack !== "acked" || entry.deliveryRecord === null
          || entry.nativeAcknowledgement.response.caller_idempotency_key !== entry.ackIdempotencyKey || entry.nativeAcknowledgement.response.report_ref !== entry.reportRef
          || entry.nativeAcknowledgement.response.disposition !== entry.deliveryRecord.disposition
          || entry.nativeAcknowledgement.response.acknowledged_at_unix_ms !== entry.deliveryRecord.acknowledged_at_unix_ms))
      || entry.deliveryRecord !== null && entry.nativeAcknowledgement?.response === null
      || entry.businessDelivery !== null && (entry.deliveryRecord === null || !entry.nativeAcknowledgement?.response || entry.nativeConsumptionReceipt === null
        || entry.businessDelivery.stateRevision < entry.nativeConsumptionReceipt.revision)
      || entry.nativeBusinessFinalization !== null && (entry.businessDelivery === null || entry.nativeConsumptionReceipt === null || entry.nativeAcknowledgement === null
        || canonicalReadingJson(entry.nativeBusinessFinalization.consumption_receipt) !== canonicalReadingJson(entry.nativeConsumptionReceipt)
        || canonicalReadingJson(entry.nativeBusinessFinalization.acknowledgement_request) !== canonicalReadingJson(entry.nativeAcknowledgement.request)
        || canonicalReadingJson(entry.nativeBusinessFinalization.acknowledgement_response) !== canonicalReadingJson(entry.nativeAcknowledgement.response)
        || entry.nativeBusinessFinalization.finalization_id !== entry.nativeConsumptionReceipt.finalization.finalization_id
        || entry.nativeBusinessFinalization.receipt_ref !== `private-owner-delivery:${entry.nativeBusinessFinalization.receipt_sha256}`
        || entry.nativeBusinessFinalization.delivery.resource_ref !== entry.nativeConsumptionReceipt.resource_ref
        || entry.nativeBusinessFinalization.delivery.store_relative_path !== entry.nativeConsumptionReceipt.store_relative_path
        || entry.nativeBusinessFinalization.delivery.binding_pointer !== readerHandoffPointer(entry.requestRef, "handoffBinding")
        || entry.nativeBusinessFinalization.delivery.delivery_pointer !== readerHandoffPointer(entry.requestRef, "deliveryRecord"))
      || entry.nativeFinish !== null && (entry.businessDelivery === null || entry.releaseKind !== "handoff" || entry.nativeFinish.receipt_ref !== entry.releaseReceiptRef
        || entry.nativeFinish.loan_id !== entry.nativeConsumptionReceipt?.loan_id || entry.nativeFinish.consumption_receipt_ref !== entry.ownerReceipt?.receiptRef
        || entry.nativeFinish.delivery_pointer !== readerHandoffPointer(entry.requestRef, "deliveryRecord")
        || entry.nativeBusinessFinalization === null || canonicalReadingJson(entry.nativeFinish.business_finalization) !== canonicalReadingJson(entry.nativeBusinessFinalization))
      || entry.releaseKind === "handoff" && entry.nativeFinish === null) throw new Error("reader.task_owner.invalid_binding");
    requests.add(entry.requestRef); keys.add(entry.idempotencyKey); targets.add(entry.targetRef); namespaces.add(entry.targetNamespace);
    if (entry.executionRef !== null) executions.add(entry.executionRef);
    if (entry.terminalBinding !== null) reports.add(entry.terminalBinding.reportRef);
    if (isReaderTaskActive(entry)) pending += 1;
  }
  if (pending > MAX_UNSETTLED_READER_TASKS) throw new Error("reader.task_owner.pending_limit");
  return immutable(structuredClone(state));
}

export function appendPreparedReaderTask(state: ReaderTaskOwnerState, entry: ManagedReaderTaskEntry): ReaderTaskOwnerState {
  const existing = state.entries.find(value => value.requestRef === entry.requestRef || value.idempotencyKey === entry.idempotencyKey);
  if (existing) {
    if (canonicalReadingJson(existing) !== canonicalReadingJson(entry)) throw new Error("reader.task_owner.preparation_conflict");
    return state;
  }
  if (state.entries.length >= MAX_READER_TASK_DESCRIPTORS) throw new Error("reader.task_owner.history_limit");
  return readerOwnerWithEntries(state, [...state.entries, entry]);
}

export function updateReaderTask(state: ReaderTaskOwnerState, requestRef: string, transform: (entry: ManagedReaderTaskEntry) => ManagedReaderTaskEntry): ReaderTaskOwnerState {
  if (!state.entries.some(value => value.requestRef === requestRef)) throw new Error("reader.task_owner.unknown_request");
  return readerOwnerWithEntries(state, state.entries.map(value => value.requestRef === requestRef ? transform(structuredClone(value)) : value));
}

function applyOriginalLedger(state: ReaderTaskOwnerState, transform: (ledger: DeliveryLedger) => DeliveryLedger): ReaderTaskOwnerState {
  const next = transform({ activeHead: null, entries: state.entries });
  return readerOwnerWithEntries(state, next.entries.map(value => ({ ...state.entries.find(original => original.requestRef === value.requestRef)!, ...value })));
}
function requireActive(state: ReaderTaskOwnerState, requestRef: string): void {
  if (state.entries.find(entry => entry.requestRef === requestRef)?.interruption !== null) throw new Error("reader.task_owner.interrupted");
}
export const markReaderSubmissionUnknown = (state: ReaderTaskOwnerState, requestRef: string) => { requireActive(state, requestRef); return applyOriginalLedger(state, ledger => markSubmissionUnknown(ledger, requestRef)); };
export const bindReaderExecution = (state: ReaderTaskOwnerState, requestRef: string, executionRef: string) => { requireActive(state, requestRef); return applyOriginalLedger(state, ledger => bindExecution(ledger, requestRef, executionRef)); };
export const cancelReaderTask = (state: ReaderTaskOwnerState, requestRef: string) => { requireActive(state, requestRef); return applyOriginalLedger(state, ledger => requestCancellation(ledger, requestRef)); };
export function interruptReaderTasks(state: ReaderTaskOwnerState, reason: NonNullable<ManagedReaderTaskEntry["interruption"]>, requestRefs?: readonly string[]): ReaderTaskOwnerState {
  return readerOwnerWithEntries(state, state.entries.map(entry => entry.interruption !== null || isReaderTaskSettled(entry) || requestRefs && !requestRefs.includes(entry.requestRef)
    ? entry : { ...entry, interruption: reason, intentValid: false }));
}

export function createPreparedReaderTask(input: {
  identity: TaskIdentity; kind: ManagedReaderTaskEntry["kind"]; targetNamespace: string; sourceVersions: ManagedReaderTaskEntry["sourceVersions"];
  request: WorkbenchTaskRequest; inputSha256: string; targetBindingSha256: string; baseline: TaskBaselineReference | null; cancelIdempotencyKey: string;
}): ManagedReaderTaskEntry {
  return {
    requestRef: input.identity.requestRef, idempotencyKey: input.identity.idempotencyKey, targetRef: input.identity.targetRef,
    targetRevision: input.identity.targetRevision, scopeRef: input.identity.scopeRef, publicationIntentRef: input.identity.publicationIntentRef,
    expectedHeadRevision: input.identity.expectedHeadRevision, kind: input.kind, targetNamespace: input.targetNamespace,
    sourceVersions: structuredClone(input.sourceVersions), requestSnapshot: structuredClone(input.request), inputSha256: input.inputSha256,
    targetBindingSha256: input.targetBindingSha256, baseline: input.baseline ? structuredClone(input.baseline) : null, cancelIdempotencyKey: input.cancelIdempotencyKey,
    intentValid: true, requiresConfirmation: false, executionRef: null, submission: "prepared", cancelRequested: false,
    reportRef: null, consumption: "pending", ack: "pending", activatedRevision: null, reason: null,
    terminalBinding: null, ownerReceipt: null, ackAttempt: "not_sent", releaseKind: null, releaseReceiptRef: null,
    ackIdempotencyKey: `ack:${input.identity.idempotencyKey}`, handoffTargetSha256: null, handoffBinding: null, deliveryRecord: null,
    nativeConsumptionReceipt: null, nativeAcknowledgement: null, nativeFinish: null, nativeBusinessFinalization: null, businessDelivery: null, interruption: null,
  };
}
