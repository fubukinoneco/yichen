import { canonicalReadingJson } from "./domain/json.js";
import { checkQuestionTaskTarget, type QuestionTaskTarget } from "./domain/question-target.js";
import { consumeTerminalDelivery, markDeliveryAcked } from "./domain/workbench.js";
import type { ReadingPackage, TerminalDelivery } from "./domain/types.js";
import { receiveQuestionAnswer, type QuestionRecord } from "./question-state.js";
import { readerOwnerWithEntries, updateReaderTask, type ManagedReaderTaskEntry, type ReaderNativeAckRequest, type ReaderTaskDeliveryRecord, type ReaderTaskOwnerState, type TaskTerminalBinding } from "./task-owner-state.js";
import type { ComponentWorkbenchTerminalReportAckResponse, PrivateToolOwnerConsumptionReceipt, PrivateToolOwnerStatus } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/llm-workbench.js";
import type { ReaderCorrectionReference } from "./question-correction-reference.js";

export interface ReaderConsumptionDecision {
  owner: ReaderTaskOwnerState;
  activated: boolean;
  duplicate: boolean;
  reason: string | null;
}
export interface ReaderQuestionConsumptionDecision extends ReaderConsumptionDecision { questions: QuestionRecord[] }
const same = (left: unknown, right: unknown) => canonicalReadingJson(left) === canonicalReadingJson(right);

function handoffBinding(entry: ManagedReaderTaskEntry): ManagedReaderTaskEntry["handoffBinding"] {
  const terminal = entry.terminalBinding;
  return terminal && entry.handoffTargetSha256 && entry.consumption !== "pending" ? {
    schema_version: "1.0", execution_ref: terminal.executionRef, task_port_ref: terminal.taskPortRef, report_ref: terminal.reportRef,
    report_sha256: terminal.reportSha256, final_record_sha256: terminal.finalRecordSha256, target_ref: entry.targetRef,
    target_sha256: entry.handoffTargetSha256, disposition: entry.consumption === "accepted" ? "accepted" : "dropped",
  } : null;
}

export function recordReaderHandoffTarget(owner: ReaderTaskOwnerState, requestRef: string, target: NonNullable<PrivateToolOwnerStatus["target"]>): ReaderTaskOwnerState {
  return updateReaderTask(owner, requestRef, entry => {
    if (target.target_ref !== entry.targetRef || entry.handoffTargetSha256 !== null && entry.handoffTargetSha256 !== target.target_sha256) throw new Error("reader.task_consume.handoff_target_conflict");
    const next = { ...entry, handoffTargetSha256: target.target_sha256 };
    return { ...next, handoffBinding: handoffBinding(next) };
  });
}

function boundTerminal(owner: ReaderTaskOwnerState, requestRef: string, binding: TaskTerminalBinding): { owner: ReaderTaskOwnerState; entry: ManagedReaderTaskEntry } {
  const entry = owner.entries.find(value => value.requestRef === requestRef);
  if (!entry || entry.executionRef === null || binding.executionRef !== entry.executionRef) throw new Error("reader.task_consume.execution_mismatch");
  if (entry.interruption !== null) throw new Error("reader.task_consume.interrupted");
  if (entry.terminalBinding !== null) {
    if (!same(entry.terminalBinding, binding)) throw new Error("reader.task_consume.terminal_conflict");
    return { owner, entry };
  }
  const bound = updateReaderTask(owner, requestRef, value => ({ ...value, terminalBinding: structuredClone(binding) }));
  return { owner: bound, entry: bound.entries.find(value => value.requestRef === requestRef)! };
}

export function quarantineReaderTerminal(owner: ReaderTaskOwnerState, requestRef: string, binding: TaskTerminalBinding, reason: string): ReaderTaskOwnerState {
  const bound = boundTerminal(owner, requestRef, binding);
  if (bound.entry.consumption !== "pending") return bound.owner;
  return updateReaderTask(bound.owner, requestRef, entry => {
    const next: ManagedReaderTaskEntry = { ...entry, reportRef: binding.reportRef, consumption: "quarantined", ack: "ready", activatedRevision: null, reason };
    return { ...next, handoffBinding: handoffBinding(next) };
  });
}

/** These are owner decisions only. Native observation, receipt verification and ACK remain outside this pure layer. */
export function consumeReaderReadingTerminal(owner: ReaderTaskOwnerState, requestRef: string, binding: TaskTerminalBinding,
  delivery: TerminalDelivery, active: ReadingPackage | null): ReaderConsumptionDecision {
  const bound = boundTerminal(owner, requestRef, binding);
  if (bound.entry.kind !== "reading" || binding.reportRef !== delivery.reportRef || binding.executionRef !== delivery.executionRef || binding.status !== delivery.status) throw new Error("reader.task_consume.terminal_mismatch");
  const decision = consumeTerminalDelivery({ entries: bound.owner.entries,
    activeHead: active ? { packageId: active.meta.id, revision: active.meta.revision } : null }, delivery, active ?? undefined);
  const validated = readerOwnerWithEntries(bound.owner, decision.ledger.entries.map(value => ({ ...bound.owner.entries.find(original => original.requestRef === value.requestRef)!, ...value })));
  return { owner: updateReaderTask(validated, requestRef, entry => ({ ...entry, handoffBinding: handoffBinding(entry) })), activated: decision.activated, duplicate: decision.duplicate, reason: decision.reason };
}

export function consumeReaderQuestionTerminal(owner: ReaderTaskOwnerState, requestRef: string, binding: TaskTerminalBinding,
  target: QuestionTaskTarget, active: ReadingPackage | null, questions: readonly QuestionRecord[], correctionReference: ReaderCorrectionReference | null = null): ReaderQuestionConsumptionDecision {
  const bound = boundTerminal(owner, requestRef, binding), entry = bound.entry;
  if (entry.kind !== "question") throw new Error("reader.task_consume.kind_mismatch");
  if (entry.consumption !== "pending") return { owner: bound.owner, activated: false, duplicate: true, reason: entry.reason, questions: questions.slice() };
  const context = target.question, answer = target.answer;
  let reason: string | null = null;
  let nextQuestions = questions.slice();
  if (context.requestRef !== entry.requestRef || context.targetRef !== entry.targetRef || context.targetRevision !== entry.targetRevision) reason = "target_mismatch";
  else if (binding.status !== "completed") reason = `task_${binding.status}`;
  else if (entry.cancelRequested || !entry.intentValid) reason = "publication_intent_invalid";
  else if (!target.seal || !answer || target.seal.revision !== target.revision || target.seal.answerId !== answer.id || target.seal.answerRevision !== answer.revision) reason = "sealed_answer_required";
  else if (!active || !entry.baseline || active.meta.id !== entry.baseline.packageId || active.meta.revision !== entry.baseline.packageRevision
    || entry.expectedHeadRevision !== active.meta.revision || context.packageId !== active.meta.id || context.packageRevision !== active.meta.revision) reason = "question_baseline_changed";
  else if (!same(context.sourceVersions, entry.sourceVersions)) reason = "source_version_mismatch";
  else if (checkQuestionTaskTarget(target, active, questions.flatMap(value => value.answer ? [value.answer] : [])).length) reason = "answer_invalid";
  else if (answer.correctionCandidate && correctionReference === null) reason = "correction_reference_unconfirmed";
  else {
    try { nextQuestions = receiveQuestionAnswer(questions, context, answer, active, correctionReference); }
    catch { reason = "answer_delivery_conflict"; }
  }
  const activated = reason === null && answer !== null;
  const next = updateReaderTask(bound.owner, requestRef, value => {
    const consumed: ManagedReaderTaskEntry = { ...value, reportRef: binding.reportRef, consumption: activated ? "accepted" : "quarantined", ack: "ready", activatedRevision: activated ? answer.revision : null, reason };
    return { ...consumed, handoffBinding: handoffBinding(consumed) };
  });
  return { owner: next, questions: activated ? nextQuestions : questions.slice(), activated, duplicate: false, reason };
}

export function recordReaderOwnerReceipt(owner: ReaderTaskOwnerState, requestRef: string, binding: TaskTerminalBinding, receipt: PrivateToolOwnerConsumptionReceipt): ReaderTaskOwnerState {
  const bound = boundTerminal(owner, requestRef, binding);
  return updateReaderTask(bound.owner, requestRef, entry => {
    if (entry.consumption === "pending" || entry.reportRef !== binding.reportRef || entry.ack === "pending") throw new Error("reader.task_consume.receipt_before_consume");
    if (entry.nativeConsumptionReceipt && !same(entry.nativeConsumptionReceipt, receipt)) throw new Error("reader.task_consume.receipt_conflict");
    return { ...entry, nativeConsumptionReceipt: structuredClone(receipt), ownerReceipt: { receiptRef: receipt.receipt_ref,
      receiptSha256: receipt.receipt_sha256, ownerStateRevision: receipt.revision } };
  });
}

export function readerAcknowledgementRequest(entry: ManagedReaderTaskEntry): ReaderNativeAckRequest {
  if (!entry.reportRef || !entry.ownerReceipt || entry.consumption === "pending") throw new Error("reader.task_consume.ack_before_receipt");
  return { schema_version: "2.0", operation: "llm.task.terminal-report.ack", caller_idempotency_key: entry.ackIdempotencyKey,
    report_ref: entry.reportRef, disposition: entry.consumption === "accepted" ? "accepted" : "dropped", reason: entry.consumption === "accepted" ? null : entry.reason };
}
export function markReaderAckUnknown(owner: ReaderTaskOwnerState, requestRef: string): ReaderTaskOwnerState {
  return updateReaderTask(owner, requestRef, entry => {
    if (!entry.ownerReceipt || !entry.ackIdempotencyKey || entry.consumption === "pending" || entry.ack === "pending") throw new Error("reader.task_consume.ack_before_receipt");
    if (entry.interruption !== null) throw new Error("reader.task_consume.interrupted");
    const request = readerAcknowledgementRequest(entry);
    if (entry.nativeAcknowledgement && !same(entry.nativeAcknowledgement.request, request)) throw new Error("reader.task_consume.ack_request_conflict");
    return entry.ack === "acked" ? entry : { ...entry, ackAttempt: "unknown", nativeAcknowledgement: { request, response: null } };
  });
}

export function recordReaderDelivery(owner: ReaderTaskOwnerState, requestRef: string, response: ComponentWorkbenchTerminalReportAckResponse): ReaderTaskOwnerState {
  const original = owner.entries.find(entry => entry.requestRef === requestRef);
  if (!original?.ownerReceipt || !original.nativeAcknowledgement) throw new Error("reader.task_consume.ack_before_receipt");
  if (original.interruption !== null) throw new Error("reader.task_consume.interrupted");
  const ledger = markDeliveryAcked({ activeHead: null, entries: owner.entries }, requestRef, response.report_ref);
  const nextEntries = ledger.entries.map(value => {
    const entry = owner.entries.find(item => item.requestRef === value.requestRef)!;
    if (entry.requestRef !== requestRef) return entry;
    const disposition = entry.consumption === "accepted" ? "accepted" : "dropped";
    if (!response.acknowledged || response.error || response.caller_idempotency_key !== entry.ackIdempotencyKey || response.disposition !== disposition
      || response.acknowledged_at_unix_ms === null || !Number.isSafeInteger(response.acknowledged_at_unix_ms) || response.acknowledged_at_unix_ms < 0) throw new Error("reader.task_consume.ack_response_mismatch");
    const deliveryRecord: ReaderTaskDeliveryRecord = { schema_version: "1.0", consumption_receipt_ref: entry.ownerReceipt!.receiptRef,
      consumption_receipt_sha256: entry.ownerReceipt!.receiptSha256, ack_key: entry.ackIdempotencyKey!, report_ref: entry.reportRef!, disposition,
      acknowledged_at_unix_ms: response.acknowledged_at_unix_ms };
    if (entry.deliveryRecord && !same(entry.deliveryRecord, deliveryRecord)) throw new Error("reader.task_consume.delivery_conflict");
    if (entry.nativeAcknowledgement!.response && !same(entry.nativeAcknowledgement!.response, response)) throw new Error("reader.task_consume.ack_response_conflict");
    return { ...entry, ...value, ackAttempt: "confirmed" as const, deliveryRecord,
      nativeAcknowledgement: { request: entry.nativeAcknowledgement!.request, response: structuredClone(response) } };
  });
  return readerOwnerWithEntries(owner, nextEntries);
}

/** Captures an actual preceding delivery save/readback, not a self-signed native receipt. */
export function recordReaderBusinessDelivery(owner: ReaderTaskOwnerState, requestRef: string, commit: { stateRevision: number; bodySha256: string }): ReaderTaskOwnerState {
  return updateReaderTask(owner, requestRef, entry => {
    if (!entry.deliveryRecord || !entry.nativeAcknowledgement?.response || !entry.nativeConsumptionReceipt || entry.interruption !== null) throw new Error("reader.task_consume.delivery_unconfirmed");
    return entry.businessDelivery ? entry : { ...entry, businessDelivery: { stateRevision: commit.stateRevision, bodySha256: commit.bodySha256 } };
  });
}
