import type {
  ComponentWorkbenchJsonObject, ComponentWorkbenchPrivateTask, ComponentWorkbenchPrivateToolsPrepareRequest,
  ComponentWorkbenchTerminalReport, ComponentWorkbenchTerminalReportAckRequest, PrivateToolOwner,
  PrivateToolOwnerConsumptionReceipt, PrivateToolOwnerFinishReceipt, PrivateToolOwnerStatus,
} from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/llm-workbench.js";
import type { ReaderDocumentHost, ReaderHostPorts } from "./host-ports.js";
import type { ReaderOwnerCommit, ReaderOwnerCommitOptions, ReaderOwnerQueue, ResearchReaderController } from "./controller.js";
import { canonicalReadingJson } from "./domain/json.js";
import { bindReaderExecution, cancelReaderTask, interruptReaderTasks, markReaderSubmissionUnknown, readerHandoffPointer, updateReaderTask, type ManagedReaderTaskEntry, type TaskTerminalBinding } from "./task-owner-state.js";
import { markReaderAckUnknown, quarantineReaderTerminal, recordReaderBusinessDelivery, recordReaderDelivery, recordReaderHandoffTarget, recordReaderOwnerReceipt } from "./task-consumption.js";
import { readerPrivateToolDeclaration, READER_BASELINE_RESOURCE_PREFIX, READER_PRIVATE_WORKER_MODULE, READER_TARGET_RESOURCE_PREFIX } from "./private-tools.js";
import { receiveDeliveredReadingImages } from "./delivered-images.js";

const OWNER_RESOURCE = "reader.owner";
const ownerNamespace = "reading-session-v1";
type ObservedTerminal = Pick<ComponentWorkbenchTerminalReport, "external_task_ref" | "execution_ref" | "task_port_ref" | "report_ref" | "report_sha256" | "final_record_sha256" | "terminal_disposition"> & Partial<Pick<ComponentWorkbenchTerminalReport, "artifacts">>;
const same = (left: unknown, right: unknown) => canonicalReadingJson(left) === canonicalReadingJson(right);
const sha = (value: unknown): value is string => typeof value === "string" && /^[0-9a-f]{64}$/u.test(value);
const restarted = (cause: unknown) => cause !== null && typeof cause === "object" && "code" in cause && cause.code === "llm.workbench.task_interrupted_by_restart";
const find = (queue: ReaderOwnerQueue, requestRef: string) => {
  const entry = queue.snapshot().taskOwner.entries.find(value => value.requestRef === requestRef);
  if (!entry) throw new Error("reader.task.owner_request_missing");
  return entry;
};

/** Domain-owned lifecycle over the standard docking interface, not another Task or provider scheduler. */
export class ReaderPrivateTaskOwner {
  private readonly handles = new Map<string, ComponentWorkbenchPrivateTask>();
  private readonly subscriptions = new Map<string, () => void>();
  private readonly pending = new Map<string, Promise<void>>();
  private readonly wakeups = new Set<string>();
  private readonly observed = new Map<string, string>();
  private readonly released = new Map<string, PrivateToolOwnerFinishReceipt>();
  private readonly unusedReleases = new Map<string, string>();
  private readonly attemptedPreparations = new Set<string>();
  private readonly interrupted = new Set<string>();
  private closed = false;

  constructor(private readonly controller: ResearchReaderController, private readonly host: ReaderHostPorts, private readonly documents: ReaderDocumentHost) {}

  startPrepared(requestRef: string): Promise<void> { return this.run(requestRef, () => this.startOnce(requestRef)); }
  reconcile(requestRef: string): Promise<void> { return this.run(requestRef, () => this.reconcileOnce(requestRef)); }
  ownsTask(requestRef: string): boolean { return this.handles.has(requestRef) || this.pending.has(requestRef) || this.attemptedPreparations.has(requestRef); }

  /** Only handles/prepare attempts held by this surviving instance service may be observed again. */
  async recover(): Promise<void> {
    await this.persistReleaseFacts();
    if (!this.host.workbench.privateTools || this.closed) return;
    for (const requestRef of new Set([...this.handles.keys(), ...this.attemptedPreparations])) {
      const entry = this.controller.getSnapshot().taskOwner.entries.find(value => value.requestRef === requestRef);
      if (!entry || entry.interruption !== null || this.interrupted.has(requestRef) || entry.releaseKind === "unused") continue;
      try {
        const handle = this.handles.get(requestRef) ?? await this.host.workbench.privateTools.recoverPrepare(entry.idempotencyKey);
        if (!handle) continue; // Missing receipts are not proof of non-submission or release.
        await this.attach(requestRef, handle);
        await this.reconcile(requestRef);
      } catch (cause) { if (restarted(cause)) await this.interruptByWorkbenchRestart(); throw cause; }
    }
    await this.persistReleaseFacts();
  }

  async interruptByWorkbenchRestart(): Promise<void> {
    const requests = [...new Set([...this.handles.keys(), ...this.attemptedPreparations])];
    for (const requestRef of requests) {
      this.interrupted.add(requestRef);
      this.subscriptions.get(requestRef)?.(); this.subscriptions.delete(requestRef);
      this.handles.delete(requestRef); this.attemptedPreparations.delete(requestRef); this.wakeups.delete(requestRef);
    }
    if (requests.length) await this.controller.commitTaskOwner(owner => interruptReaderTasks(owner, "workbench_restart", requests));
    await this.persistReleaseFacts();
  }

  private requireLive(requestRef: string): void {
    if (this.interrupted.has(requestRef) || this.controller.getSnapshot().taskOwner.entries.find(value => value.requestRef === requestRef)?.interruption !== null) throw new Error("reader.task_owner.interrupted");
  }

  async cancel(requestRef: string): Promise<void> {
    await this.controller.commitTaskOwner(owner => cancelReaderTask(owner, requestRef));
    const entry = this.controller.getSnapshot().taskOwner.entries.find(value => value.requestRef === requestRef);
    if (entry?.executionRef) await this.host.workbench.taskCancel({ caller_idempotency_key: entry.cancelIdempotencyKey, execution_ref: entry.executionRef, reason: "用户取消研读任务" });
    else if (this.handles.has(requestRef)) await this.reconcile(requestRef);
  }

  private run(requestRef: string, work: () => Promise<void>): Promise<void> {
    const existing = this.pending.get(requestRef);
    if (existing) { this.wakeups.add(requestRef); return existing; }
    const operation = (async () => {
      do { this.wakeups.delete(requestRef); await work(); } while (this.wakeups.has(requestRef) && !this.closed);
    })().catch(async cause => {
      if (restarted(cause)) await this.interruptByWorkbenchRestart();
      throw cause;
    }).finally(() => this.pending.delete(requestRef));
    this.pending.set(requestRef, operation);
    return operation;
  }

  private async attach(requestRef: string, handle: ComponentWorkbenchPrivateTask): Promise<void> {
    this.requireLive(requestRef);
    if (!handle.owner) throw new Error("reader.task.owner_handoff_unavailable");
    this.handles.set(requestRef, handle);
    if (this.subscriptions.has(requestRef)) return;
    const stop = await handle.owner.subscribe(status => {
      const signature = canonicalReadingJson(status);
      if (this.observed.get(requestRef) === signature || this.closed || this.interrupted.has(requestRef)) return;
      this.observed.set(requestRef, signature);
      void this.reconcile(requestRef).catch(() => undefined);
    });
    if (this.closed || this.interrupted.has(requestRef)) stop(); else this.subscriptions.set(requestRef, stop);
  }

  private async prepareRequest(entry: ManagedReaderTaskEntry): Promise<ComponentWorkbenchPrivateToolsPrepareRequest> {
    const targetPath = await this.documents.relativePath(entry.targetNamespace), ownerPath = await this.documents.relativePath(ownerNamespace);
    const targetRef = READER_TARGET_RESOURCE_PREFIX + entry.targetBindingSha256;
    const documentResources: NonNullable<ComponentWorkbenchPrivateToolsPrepareRequest["document_resources"]>[number][] = [
      { resource_ref: targetRef, namespace: entry.targetNamespace, operations: ["read", "list", "atomic_replace"] },
    ];
    const ownerResources: NonNullable<ComponentWorkbenchPrivateToolsPrepareRequest["owner_resources"]>[number][] = [
      { resource_ref: OWNER_RESOURCE, kind: "directory", relative_path: ownerPath, operations: ["read", "list", "atomic_replace", "delete"] },
      { resource_ref: targetRef, kind: "directory", relative_path: targetPath, operations: ["read", "list"] },
    ];
    if (entry.baseline) {
      const ref = READER_BASELINE_RESOURCE_PREFIX + entry.baseline.sha256;
      documentResources.push({ resource_ref: ref, namespace: entry.baseline.namespace, operations: ["read", "list"] });
      ownerResources.push({ resource_ref: ref, kind: "directory", relative_path: await this.documents.relativePath(entry.baseline.namespace), operations: ["read", "list"] });
    }
    const target: ComponentWorkbenchJsonObject = { schema_version: "1.0", owner_instance_ref: this.controller.getSnapshot().taskOwner.ownerInstanceId,
      request_ref: entry.requestRef, caller_idempotency_key: entry.idempotencyKey, target_ref: entry.targetRef, target_revision: entry.targetRevision,
      scope_ref: entry.scopeRef, publication_intent_ref: entry.publicationIntentRef, input_sha256: entry.inputSha256,
      target_binding_sha256: entry.targetBindingSha256, target_namespace: entry.targetNamespace,
      baseline: entry.baseline ? { namespace: entry.baseline.namespace, package_id: entry.baseline.packageId, package_revision: entry.baseline.packageRevision, sha256: entry.baseline.sha256 } : null };
    return { caller_idempotency_key: entry.idempotencyKey, module_ref: READER_PRIVATE_WORKER_MODULE, declaration: readerPrivateToolDeclaration(entry.kind),
      document_resources: documentResources, owner_resources: ownerResources, owner_handoff: { target_ref: entry.targetRef, target } };
  }

  private async startOnce(requestRef: string): Promise<void> {
    const tools = this.host.workbench.privateTools;
    if (!tools || this.closed) throw new Error("reader.task.private_tools_unavailable");
    let entry = this.controller.getSnapshot().taskOwner.entries.find(value => value.requestRef === requestRef);
    if (!entry) throw new Error("reader.task.owner_request_missing");
    this.requireLive(requestRef);
    let handle = this.handles.get(requestRef);
    if (!handle) {
      if (entry.submission !== "prepared") {
        if (!this.attemptedPreparations.has(requestRef)) throw new Error("reader.task.original_prepare_not_owned");
        handle = await tools.recoverPrepare(entry.idempotencyKey) ?? undefined;
        if (!handle) throw new Error("reader.task.original_prepare_unresolved");
      } else {
        const declaration = await this.prepareRequest(entry);
        await this.controller.commitTaskOwner(owner => markReaderSubmissionUnknown(owner, requestRef));
        this.attemptedPreparations.add(requestRef);
        handle = await tools.prepare(declaration);
      }
      await this.attach(requestRef, handle);
    }
    const owner = handle.owner!;
    const native = await handle.refresh();
    this.requireLive(requestRef);
    if (native.native_phase === "borrowed" && native.root === null) {
      entry = this.controller.getSnapshot().taskOwner.entries.find(value => value.requestRef === requestRef)!;
      if (entry.cancelRequested || !entry.intentValid) {
        await handle.releaseUnused();
        await this.controller.commitTaskOwner(value => updateReaderTask(value, requestRef, row => ({ ...row, releaseKind: "unused", releaseReceiptRef: handle!.loanId })));
        this.detach(requestRef);
        return;
      }
      const submitted = await handle.submit(entry.requestSnapshot);
      this.requireLive(requestRef);
      if (submitted.caller_idempotency_key !== entry.idempotencyKey) throw new Error("reader.task.submit_identity_mismatch");
      if (submitted.admitted && submitted.execution_ref) {
        const original = await handle.refresh(), observed = await owner.status();
        if (original.native_phase === "released" && original.root === null || observed.execution_ref !== submitted.execution_ref) throw new Error("reader.task.original_handoff_unresolved");
        const port = owner.componentUserDataPort(OWNER_RESOURCE);
        await this.controller.commitTaskOwner(value => bindReaderExecution(value, requestRef, submitted.execution_ref!), port);
      } else {
        if (submitted.disposition === "agent_name_pool_exhausted" && submitted.admitted === false && submitted.execution_ref === null && entry.executionRef === null) {
          await handle.releaseUnused();
          const released = await handle.refresh();
          if (released.native_phase !== "released" || released.root !== null) throw new Error("reader.task.unused_release_unconfirmed");
          this.unusedReleases.set(requestRef, handle.loanId);
          await this.persistReleaseFacts();
        }
        throw new Error("reader.task.not_admitted");
      }
    }
    await this.reconcileOnce(requestRef);
  }

  private async reconcileOnce(requestRef: string): Promise<void> {
    const handle = this.handles.get(requestRef), owner = handle?.owner;
    if (!handle || !owner || this.closed) return;
    this.requireLive(requestRef);
    const status = await owner.status();
    this.requireLive(requestRef);
    if (status.finished?.fully_released === true && status.phase === "fully_released") {
      const entry = this.controller.getSnapshot().taskOwner.entries.find(value => value.requestRef === requestRef);
      if (!entry?.ownerReceipt || status.consumption_receipt?.receipt_ref !== entry.ownerReceipt.receiptRef
        || status.consumption_receipt.binding.target_ref !== entry.targetRef) throw new Error("reader.task.release_binding_mismatch");
      this.released.set(requestRef, status.finished as PrivateToolOwnerFinishReceipt);
      await this.persistReleaseFacts();
      return;
    }
    if (!status.execution_ref) return;
    const pulled = await owner.terminalReportPull();
    const report = pulled.reports.find(value => value.execution_ref === status.execution_ref);
    const fresh = await owner.status();
    this.requireLive(requestRef);
    if (!fresh.target || fresh.target.target_ref !== this.controller.getSnapshot().taskOwner.entries.find(value => value.requestRef === requestRef)?.targetRef) throw new Error("reader.task.original_target_mismatch");
    if (!report && !fresh.report) return;
    const entry = this.controller.getSnapshot().taskOwner.entries.find(value => value.requestRef === requestRef);
    const previous = entry?.consumption !== "pending" ? entry?.terminalBinding : null;
    const current: ObservedTerminal | null = report ?? (previous ? { external_task_ref: requestRef, execution_ref: previous.executionRef,
      task_port_ref: previous.taskPortRef, report_ref: previous.reportRef, report_sha256: previous.reportSha256,
      final_record_sha256: previous.finalRecordSha256, terminal_disposition: previous.status } : null);
    if (!current) return; // A lost report body is recovered only through the original owner endpoint.
    this.validateReport(current, fresh, requestRef);
    await this.controller.runTaskOwnerQueue(queue => this.handoff(queue, requestRef, handle, owner, fresh, current));
    await this.persistReleaseFacts();
  }

  private validateReport(report: ObservedTerminal, status: PrivateToolOwnerStatus, requestRef: string): void {
    if (report.external_task_ref !== requestRef || report.execution_ref !== status.execution_ref || !status.report
      || report.report_ref !== status.report.report_ref || report.report_sha256 !== status.report.report_sha256
      || report.final_record_sha256 !== status.report.final_record_sha256 || !sha(report.report_sha256) || !sha(report.final_record_sha256)) throw new Error("reader.task.original_report_mismatch");
  }

  private async handoff(queue: ReaderOwnerQueue, requestRef: string, handle: ComponentWorkbenchPrivateTask, owner: PrivateToolOwner,
    status: PrivateToolOwnerStatus, report: ObservedTerminal): Promise<void> {
    const grantedPort = owner.componentUserDataPort(OWNER_RESOURCE);
    this.requireLive(requestRef);
    await queue.commit(value => recordReaderHandoffTarget(bindReaderExecution(value, requestRef, report.execution_ref), requestRef, status.target!), { grantedPort });
    let entry = find(queue, requestRef);
    const bindingPointer = readerHandoffPointer(requestRef, "handoffBinding"), deliveryPointer = readerHandoffPointer(requestRef, "deliveryRecord");
    const storePath = await this.documents.relativePath(ownerNamespace);
    let consumed: PrivateToolOwnerConsumptionReceipt | null = null;
    const options: ReaderOwnerCommitOptions = { grantedPort, afterReadback: async (commit, operation) => {
      this.requireLive(requestRef);
      const receipt = await owner.consume({ resource_ref: OWNER_RESOURCE, store_relative_path: storePath, revision: commit.stateRevision,
        body_sha256: commit.bodySha256, binding_pointer: bindingPointer });
      const current = find(queue, requestRef);
      if (receipt.loan_id !== handle.loanId || receipt.resource_ref !== OWNER_RESOURCE || receipt.store_relative_path !== storePath
        || receipt.binding_pointer !== bindingPointer || !same(receipt.binding, current.handoffBinding) || !sha(receipt.receipt_sha256)
        || !Number.isSafeInteger(receipt.revision) || receipt.revision < 1) throw new Error("reader.task.owner_receipt_mismatch");
      consumed = receipt;
      await this.documents.collect(operation);
    } };
    const terminal: TaskTerminalBinding = { executionRef: report.execution_ref, taskPortRef: report.task_port_ref, reportRef: report.report_ref,
      reportSha256: report.report_sha256, finalRecordSha256: report.final_record_sha256, status: report.terminal_disposition };
    if (entry.consumption === "pending") {
      try {
        const registry = this.controller.taskDocumentRegistry();
        const target = await registry.load(entry, owner.componentUserDataPort(READER_TARGET_RESOURCE_PREFIX + entry.targetBindingSha256),
          entry.baseline ? owner.componentUserDataPort(READER_BASELINE_RESOURCE_PREFIX + entry.baseline.sha256) : undefined);
        if (target.document.kind === "reading") {
          const draft = target.document.target.draft;
          const received = report.terminal_disposition === "completed" && draft.seal
            ? await receiveDeliveredReadingImages(draft.package, { execution_ref: report.execution_ref, report_ref: report.report_ref,
              artifacts: report.artifacts ?? [] }, this.host.readTaskImage) : { images: {}, missingRequired: false };
          this.requireLive(requestRef);
          if (received.missingRequired) await queue.commit(value => quarantineReaderTerminal(value, requestRef, terminal, "required_image_unavailable"), options);
          else await queue.reading(requestRef, terminal, { reportRef: report.report_ref, executionRef: report.execution_ref,
            targetRef: target.document.binding.identity.targetRef, publicationIntentRef: target.document.binding.identity.publicationIntentRef,
            status: report.terminal_disposition, sealed: draft.seal !== null,
            candidate: draft.seal ? draft.package : null, userConfirmed: false, correction: null }, { ...options, deliveredImages: received.images });
        }
        else await queue.question(requestRef, terminal, target.document.target, options);
      } catch (cause) {
        if (!(cause instanceof Error) || !cause.message.startsWith("reader.task_document.") && cause.message !== "reader.task.candidate_too_large") throw cause;
        await queue.commit(value => quarantineReaderTerminal(value, requestRef, terminal,
          cause.message === "reader.task.candidate_too_large" ? "image_package_budget_exceeded" : "target_validation_failed"), options);
      }
    } else await queue.commit(value => value, options);
    if (!consumed) throw new Error("reader.task.owner_receipt_missing");
    const nativeReceipt = consumed as PrivateToolOwnerConsumptionReceipt;
    await queue.commit(value => recordReaderOwnerReceipt(value, requestRef, terminal, nativeReceipt), options);
    entry = find(queue, requestRef);
    if (!entry.ackIdempotencyKey) throw new Error("reader.task.original_ack_key_unresolved");
    await queue.commit(value => markReaderAckUnknown(value, requestRef), options);
    entry = find(queue, requestRef);
    const originalRequest = entry.nativeAcknowledgement!.request;
    const request: ComponentWorkbenchTerminalReportAckRequest = { caller_idempotency_key: originalRequest.caller_idempotency_key,
      report_ref: originalRequest.report_ref, disposition: originalRequest.disposition, reason: originalRequest.reason };
    if (status.acknowledgement_request && !same(status.acknowledgement_request, originalRequest)) throw new Error("reader.task.original_ack_request_mismatch");
    // The store runner is closed here, but the original controller persistenceTail still owns this handoff.
    this.requireLive(requestRef);
    const ack = status.acknowledgement_response?.acknowledged ? status.acknowledgement_response : await owner.terminalReportAck(request);
    this.requireLive(requestRef);
    const final = await queue.commit(value => recordReaderDelivery(value, requestRef, ack), options);
    let confirmed = await queue.commit(value => recordReaderBusinessDelivery(value, requestRef, final), options);
    if (status.finished?.business_finalization) confirmed = await queue.commit(value => updateReaderTask(value, requestRef, row => {
      if (row.nativeBusinessFinalization && !same(row.nativeBusinessFinalization, status.finished!.business_finalization)) throw new Error("reader.task.business_finalization_conflict");
      return { ...row, nativeBusinessFinalization: structuredClone(status.finished!.business_finalization) };
    }), options);
    this.requireLive(requestRef);
    const finished = await owner.finish({ resource_ref: OWNER_RESOURCE, store_relative_path: storePath, revision: confirmed.stateRevision,
      body_sha256: confirmed.bodySha256, delivery_pointer: deliveryPointer });
    if (finished.loan_id !== handle.loanId || finished.consumption_receipt_ref !== nativeReceipt.receipt_ref || finished.delivery_pointer !== deliveryPointer
      || finished.fully_released !== true || !sha(finished.receipt_sha256)) throw new Error("reader.task.owner_finish_mismatch");
    this.released.set(requestRef, finished);
  }

  private async persistReleaseFacts(): Promise<void> {
    if (!this.controller.isProjectionActive() || !this.released.size && !this.unusedReleases.size) return;
    for (const [requestRef, loanId] of this.unusedReleases) {
      await this.controller.commitTaskOwner(value => updateReaderTask(value, requestRef, entry => {
        if (entry.executionRef !== null || entry.submission === "submitted" || entry.terminalBinding !== null || entry.consumption !== "pending") throw new Error("reader.task.unused_release_binding_mismatch");
        return { ...entry, releaseKind: "unused", releaseReceiptRef: loanId, reason: "agent_name_pool_exhausted" };
      }));
      this.unusedReleases.delete(requestRef);
      this.detach(requestRef);
    }
    for (const [requestRef, receipt] of this.released) {
      await this.controller.commitTaskOwner(value => updateReaderTask(value, requestRef, entry => {
        if (!entry.ownerReceipt || receipt.consumption_receipt_ref !== entry.ownerReceipt.receiptRef || entry.ack !== "acked" || !entry.deliveryRecord) throw new Error("reader.task.release_binding_mismatch");
        return { ...entry, releaseKind: "handoff", releaseReceiptRef: receipt.receipt_ref, nativeFinish: structuredClone(receipt),
          nativeBusinessFinalization: structuredClone(receipt.business_finalization) };
      }));
      this.released.delete(requestRef);
      this.detach(requestRef);
    }
  }

  private detach(requestRef: string): void {
    this.subscriptions.get(requestRef)?.(); this.subscriptions.delete(requestRef);
    this.handles.delete(requestRef); this.attemptedPreparations.delete(requestRef); this.observed.delete(requestRef);
  }

  async dispose(): Promise<void> {
    this.closed = true;
    for (const stop of this.subscriptions.values()) stop();
    this.subscriptions.clear();
    await Promise.all(this.pending.values());
  }
}
