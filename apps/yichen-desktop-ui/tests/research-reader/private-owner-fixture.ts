import assert from "node:assert/strict";
import type { ComponentWorkbenchPrivateTask, ComponentWorkbenchPrivateToolsPrepareRequest, ComponentWorkbenchTerminalReport, ComponentWorkbenchTerminalReportAckResponse,
  PrivateToolOwner, PrivateToolOwnerConsumptionReceipt, PrivateToolOwnerFinishReceipt, PrivateToolOwnerStatus, PrivateToolWorkerContext } from "../../src/components/component-standard-tools/llm-workbench.js";
import { runUserDataDocumentStoreOperation, userDataDocumentSha256, type UserDataDocumentOperationPort } from "../../src/tools/component-user-data/document-store.js";
import { canonicalReadingJson } from "../../../../components/system/yichen.research_reader/frontend/domain/json.js";
import { invokeResearchReaderTool } from "../../../../components/system/yichen.research_reader/frontend/private-tool-worker.js";
import { questionFixture } from "./question-fixture.js";
import { controllerFixture } from "./test-ports.js";
import { createReadingFormDraft, describeReadingForms, readReadingFormRows } from "../../../../components/system/yichen.research_reader/frontend/domain/forms.js";

const hash = (value: unknown) => userDataDocumentSha256(new TextEncoder().encode(canonicalReadingJson(value)));
const pointer = (value: unknown, path: string): any => path.split("/").slice(1).reduce<any>((part, key) => part?.[key.replaceAll("~1", "/").replaceAll("~0", "~")], value);

/** Injected native authority only. No real provider, native receipt or framework measurements are fabricated as production evidence. */
export async function privateOwnerFixture(readingImage?: { bytes: Uint8Array; required: boolean; failRead?: boolean; expectUnavailable?: boolean }) {
  const f = controllerFixture(); await f.controller.initialize();
  const q = questionFixture(); f.setImport(JSON.stringify(q.pkg)); await f.controller.importPackage();
  f.setRequestId(() => "00000000-0000-4000-8000-000000000001");
  if (readingImage) f.controller.setTaskDraft({ ...f.controller.getSnapshot().taskDraft, scope: { sourceVersions: q.pkg.meta.sourceVersions,
    overviewBlockIds: q.pkg.meta.overviewBlockIds, detailBlockIds: q.pkg.meta.detailBlockIds, allowedGapBlockIds: [] } });
  f.controller.setQuestionDraft("A real typed question target for this injected port test");
  const entry = await (readingImage ? f.controller.prepareReadingTask() : f.controller.prepareQuestionTask()), registry = f.controller.taskDocumentRegistry();
  const documents = f.host.documents!;
  documents.withGrantedPort = async (namespace, port, work) => {
    const prefix = await documents.relativePath(namespace) + "/";
    return runUserDataDocumentStoreOperation(registry.store(namespace), { read: path => port.read(prefix + path), list: path => port.list(prefix + path),
      atomicReplace: (path, bytes) => port.atomicReplace(prefix + path, bytes), ...(port.delete ? { delete: (path: string) => port.delete!(prefix + path) } : {}) }, work);
  };
  const events: string[] = [];
  let prepareRequest: ComponentWorkbenchPrivateToolsPrepareRequest | null = null;
  let admitted = false, reported = false, fullyReleased = false, normalAllowed = true, confirmedForGc = false;
  let suspendOnSubmit = false, loseAck = false, loseFinish = false, wrongReport = false;
  let ackCalls = 0, consumeCalls = 0, finishCalls = 0, prepareCalls = 0, submitCalls = 0;
  let nativeReceipt: PrivateToolOwnerConsumptionReceipt | null = null, finishReceipt: PrivateToolOwnerFinishReceipt | null = null;
  let acknowledgement: ComponentWorkbenchTerminalReportAckResponse | null = null;
  let acknowledgementRequest: PrivateToolOwnerStatus["acknowledgement_request"] = null;
  let statusFailure: Error | null = null;
  let admissionMode: "admitted" | "exhausted" | "old_execution" = "admitted", unusedReleased = false, unusedReleaseCalls = 0, unusedReleaseFailure = false;
  let targetSha = "";
  const execution = readingImage ? `task:${"a".repeat(64)}` : "synthetic.private-owner.execution", loanId = "synthetic.private-owner.loan";
  const imageSha = readingImage ? await userDataDocumentSha256(readingImage.bytes) : "";
  let imageReads = 0;
  let sealedImageTargetSha = "";
  const artifactRef = `artifact:${"c".repeat(64)}`;
  const report: ComponentWorkbenchTerminalReport = { schema_version: "terminal-report.v1", report_ref: readingImage ? `terminal-report:${"b".repeat(64)}` : "synthetic.private-owner.report", execution_ref: execution,
    external_task_ref: entry.requestRef, task_port_ref: "synthetic.original.task-port", terminal_disposition: "completed", result_summary: "Not a business answer source",
    finalized_at_unix_ms: 17, acceptance_coverage_verified: true, required_evidence_committed: true, structured_self_review_committed: true,
    artifacts: readingImage ? [{ artifact_ref: artifactRef, sha256: imageSha, media_type: "image/png", size_bytes: readingImage.bytes.byteLength }] : [],
    artifact_count: readingImage ? 1 : 0, artifacts_truncated: false, errors: [], error_count: 0, errors_truncated: false,
    report_sha256: await hash({ injected_report: entry.requestRef }), final_record_sha256: await hash({ injected_task_final: execution }) };
  if (readingImage) {
    f.host.readTaskImage = async request => {
      imageReads++; events.push("image");
      assert.equal(ackCalls, 0); assert.equal(fullyReleased, false);
      assert.deepEqual(request, { execution_ref: execution, artifact_ref: artifactRef });
      sealedImageTargetSha = (await registry.load(entry)).sha256;
      if (readingImage.failRead) throw new Error("component_image.read_failed");
      return { execution_ref: execution, report_ref: report.report_ref, artifact_ref: artifactRef, sha256: imageSha,
        media_type: "image/png", size_bytes: readingImage.bytes.byteLength, bytes: readingImage.bytes.slice() };
    };
  }
  const nativeNamespaces = ["reading-session-v1", entry.targetNamespace, ...(entry.baseline ? [entry.baseline.namespace] : [])];
  const roots = new Map<string, string>(), raw = new Map<string, UserDataDocumentOperationPort>();
  const readPhysicalMain = async () => {
    const heads = [0, 1].flatMap(slot => { const bytes = f.storage.files.get(`head-${slot}.json`); return bytes ? [JSON.parse(new TextDecoder().decode(bytes)) as {
      revision: number; sizeBytes: number; sha256: string; chunks: { sha256: string; sizeBytes: number }[];
    }] : []; }).sort((left, right) => right.revision - left.revision);
    const head = heads[0]!; assert.ok(head);
    const bytes = new Uint8Array(head.sizeBytes); let offset = 0;
    for (const chunk of head.chunks) {
      const actual = f.storage.files.get(`chunks/${chunk.sha256}.bin`)!;
      assert.equal(actual.byteLength, chunk.sizeBytes); assert.equal(await userDataDocumentSha256(actual), chunk.sha256);
      bytes.set(actual, offset); offset += actual.byteLength;
    }
    assert.equal(offset, head.sizeBytes); assert.equal(await userDataDocumentSha256(bytes), head.sha256);
    return { revision: head.revision, bytes };
  };
  for (const namespace of nativeNamespaces) {
    const storage = f.documentStorage(namespace), original = storage.port.atomicReplace.bind(storage.port);
    roots.set(namespace, await documents.relativePath(namespace));
    raw.set(namespace, { read: storage.port.read, list: storage.port.list, atomicReplace: original, delete: storage.port.delete });
    storage.port.atomicReplace = async (path, bytes) => { if (!normalAllowed) throw new Error("test.ordinary_scope_suspended"); return original(path, bytes); };
  }
  const resource = (ref: string, executionRole = false): UserDataDocumentOperationPort => {
    const declaration = (executionRole ? prepareRequest?.document_resources : prepareRequest?.owner_resources)?.find(value => value.resource_ref === ref);
    assert.ok(declaration);
    const namespace = executionRole ? (declaration as NonNullable<ComponentWorkbenchPrivateToolsPrepareRequest["document_resources"]>[number]).namespace
      : ref === "reader.owner" ? "reading-session-v1" : prepareRequest!.document_resources!.find(value => value.resource_ref === ref)!.namespace;
    const root = roots.get(namespace)!, original = raw.get(namespace)!;
    const child = (path: string) => { assert.ok(path === root || path.startsWith(root + "/"), "wrong or doubled component prefix"); return path === root ? "" : path.slice(root.length + 1); };
    return { read: async path => { assert.equal(fullyReleased, false); return original.read(child(path)); }, list: async path => { assert.equal(fullyReleased, false); return original.list(child(path)); },
      atomicReplace: async (path, bytes) => { assert.equal(fullyReleased, false); assert.ok(declaration.operations.includes("atomic_replace")); confirmedForGc = false; return original.atomicReplace(child(path), bytes); },
      ...(!executionRole && declaration.operations.some(value => value === "delete") ? { delete: async (path: string) => {
        if (!confirmedForGc) throw new Error("test.native_gc_requires_fresh_consume"); return original.delete!(child(path));
      } } : {}) };
  };
  const status = async (): Promise<PrivateToolOwnerStatus> => {
    if (statusFailure) throw statusFailure;
    return { schema_version: "1.0", loan_id: loanId,
    phase: fullyReleased || unusedReleased ? "fully_released" : acknowledgement ? "finalizing_owner" : nativeReceipt ? "awaiting_acknowledgement" : reported ? "awaiting_consumption" : "awaiting_terminal_report",
    execution_ref: admitted ? execution : null, target: fullyReleased || unusedReleased ? null : { target_ref: entry.targetRef, target_sha256: targetSha },
    report: reported ? { execution_ref: report.execution_ref, report_ref: report.report_ref, report_sha256: report.report_sha256, final_record_sha256: report.final_record_sha256 } : null,
    consumption_receipt: nativeReceipt, acknowledgement_request: acknowledgementRequest, acknowledgement_response: acknowledgement,
    finished: finishReceipt, execution_released: reported || unusedReleased };
  };
  const owner: PrivateToolOwner = {
    status, taskGet: async () => { throw new Error("test.unused_task_get"); },
    terminalReportPull: async () => { reported = true; return { schema_version: "2.0", operation: "llm.task.terminal-report.pull.result", reports: acknowledgement ? [] : [wrongReport ? { ...report, external_task_ref: "foreign.request" } : report] }; },
    resourcePort: () => { throw new Error("test.component_facade_required"); }, componentUserDataPort: ref => resource(ref),
    subscribe: async () => () => {},
    consume: async request => {
      consumeCalls++; events.push("consume");
      assert.equal(request.store_relative_path, roots.get("reading-session-v1"));
      const actual = await readPhysicalMain(); assert.equal(actual.revision, request.revision); assert.equal(await userDataDocumentSha256(actual.bytes), request.body_sha256);
      const body = JSON.parse(new TextDecoder().decode(actual.bytes!)), binding = pointer(body, request.binding_pointer);
      assert.equal(binding.execution_ref, execution); assert.equal(binding.target_ref, entry.targetRef); assert.equal(binding.target_sha256, targetSha);
      const pairs = await Promise.all([0, 1].map(async slot => { const bytes = f.storage.files.get(`head-${slot}.json`); return bytes ? userDataDocumentSha256(bytes) : null; })) as [string | null, string | null];
      if (!nativeReceipt) nativeReceipt = { schema_version: "1.0", loan_id: loanId, receipt_ref: "synthetic.native.consume", receipt_sha256: await hash({ injected_consumption: binding }),
        binding, resource_ref: request.resource_ref, store_relative_path: request.store_relative_path, revision: actual.revision, body_sha256: request.body_sha256,
        head_sha256: pairs[(actual.revision - 1) % 2]!, head_pair_sha256: pairs, size_bytes: actual.bytes!.byteLength, write_generation: consumeCalls, binding_pointer: request.binding_pointer,
        finalization: { schema_version: "1.0", finalization_id: "f".repeat(64), relative_path: `${request.store_relative_path}/handoff-finalization/${"f".repeat(64)}.json`,
          identity: { person_id: "test-person", workspace_id: "test-workspace", principal_id: "test-principal", device_id: "test-device", component_id: "yichen.research_reader", instance_id: "reader-test", epoch_sha256: "e".repeat(64) },
          task: { loan_id: loanId, declaration_sha256: "d".repeat(64), task_port_ref: report.task_port_ref, caller_idempotency_key: entry.idempotencyKey, external_task_ref: entry.requestRef, execution_ref: execution } } };
      confirmedForGc = true;
      return nativeReceipt;
    },
    terminalReportAck: async request => {
      ackCalls++; events.push("ack");
      const body = JSON.parse(new TextDecoder().decode((await readPhysicalMain()).bytes)), row = body.taskOwner.entries[0];
      if (readingImage && row.consumption === "accepted") {
        assert.equal(body.reading.deliveredImages["figure.task"].status, readingImage.failRead || readingImage.expectUnavailable ? "unavailable" : "available", "copied image outcome is durable before original ACK");
      }
      assert.equal(row.ownerReceipt.receiptRef, nativeReceipt!.receipt_ref); assert.equal(row.ackAttempt, "unknown");
      assert.equal(request.caller_idempotency_key, row.ackIdempotencyKey);
      acknowledgementRequest = { schema_version: "2.0", operation: "llm.task.terminal-report.ack", caller_idempotency_key: request.caller_idempotency_key,
        report_ref: request.report_ref, disposition: request.disposition, reason: request.reason ?? null };
      assert.deepEqual(row.nativeAcknowledgement.request, acknowledgementRequest, "the complete original request is saved before native ACK");
      acknowledgement = { schema_version: "2.0", operation: "llm.task.terminal-report.ack.result", caller_idempotency_key: request.caller_idempotency_key,
        report_ref: request.report_ref, disposition: request.disposition,
        acknowledged: true, acknowledged_at_unix_ms: 1234567, error: null };
      if (loseAck) { loseAck = false; throw new Error("test.lost_ack_response"); }
      return acknowledgement;
    },
    finish: async request => {
      finishCalls++; events.push("finish");
      const actual = await readPhysicalMain(); assert.equal(actual.revision, request.revision); assert.equal(await userDataDocumentSha256(actual.bytes), request.body_sha256);
      const row = pointer(JSON.parse(new TextDecoder().decode(actual.bytes!)), request.delivery_pointer);
      assert.equal(row.ack_key, acknowledgement!.caller_idempotency_key); assert.equal(row.acknowledged_at_unix_ms, acknowledgement!.acknowledged_at_unix_ms);
      const businessSha = await hash({ injected_business_delivery: request });
      finishReceipt = { schema_version: "1.0", loan_id: loanId, resource_ref: request.resource_ref, store_relative_path: request.store_relative_path,
        revision: actual.revision, body_sha256: request.body_sha256, head_pair_sha256: nativeReceipt!.head_pair_sha256,
        delivery_pointer: request.delivery_pointer, consumption_receipt_ref: nativeReceipt!.receipt_ref, acknowledged_at_unix_ms: acknowledgement!.acknowledged_at_unix_ms!,
        receipt_ref: "synthetic.native.finish", receipt_sha256: await hash({ injected_finish: request }), fully_released: true,
        business_finalization: { format: "yichen-caller-handoff-finalization", version: 1, state: "delivery_finalized_release_pending", finalization_id: nativeReceipt!.finalization.finalization_id,
          receipt_ref: `private-owner-delivery:${businessSha}`, receipt_sha256: businessSha, runtime_evidence: "original_runtime", runtime_release: "unattested",
          consumption_receipt: nativeReceipt!, acknowledgement_request: acknowledgementRequest!, acknowledgement_response: acknowledgement!,
          delivery: { resource_ref: request.resource_ref, store_relative_path: request.store_relative_path, revision: actual.revision, body_sha256: request.body_sha256,
            head_sha256: nativeReceipt!.head_sha256, head_pair_sha256: nativeReceipt!.head_pair_sha256, size_bytes: actual.bytes.byteLength,
            binding_pointer: nativeReceipt!.binding_pointer, delivery_pointer: request.delivery_pointer } } };
      fullyReleased = true;
      if (loseFinish) { loseFinish = false; throw new Error("test.lost_finish_response"); }
      return finishReceipt;
    },
  };
  const executeTools = async () => {
    const loaded = await registry.load(entry);
    let sequence = 0;
    const invoke = async (operation: string, args: unknown) => {
      const identity = await hash({ synthetic_tool_attempt: ++sequence });
      const context: PrivateToolWorkerContext = { operation: "execute", arguments: JSON.parse(JSON.stringify(args)), identity: {
        package_id: "yichen.research_reader.private", package_version: 1, package_digest: identity, handler_ref: operation, host_operation: operation,
        execution_id: "synthetic.engine", generation: 1, step_id: "synthetic.step", attempt_ref: `synthetic.attempt.${sequence}`, idempotency_key: `synthetic.idem.${sequence}`,
        controller_request_sha256: identity, request_sha256: identity, root_execution_id: "synthetic.root", public_execution_ref: execution },
        resources: prepareRequest!.document_resources!.map(value => ({ resource_ref: value.resource_ref, kind: "directory", representation: "document", operations: value.operations })),
        loadDocument: ref => { const value = prepareRequest!.document_resources!.find(row => row.resource_ref === ref)!; return registry.operation(value.namespace, store => store.load(), resource(ref, true)); },
        saveDocument: (ref, revision, bytes) => { const value = prepareRequest!.document_resources!.find(row => row.resource_ref === ref)!; return registry.operation(value.namespace, store => store.save(revision, bytes), resource(ref, true)); },
        read: async () => { throw new Error("test.no_raw_io"); }, list: async () => { throw new Error("test.no_raw_io"); }, atomicReplace: async () => { throw new Error("test.no_raw_io"); } };
      return invokeResearchReaderTool(context);
    };
    if (readingImage) {
      if (loaded.document.kind !== "reading") throw new Error("test.kind");
      const packageWithFigure = structuredClone(q.pkg);
      packageWithFigure.slides[0]!.body.push({ id: "figure.task.block", kind: "figure", assetRef: "figure.task", caption: "Task-delivered PNG",
        alt: "One test pixel", sourceSpanRef: "span1", visibility: { minReveal: 0, placeholderTitle: "", routes: [] }, semanticDependencies: [] });
      const original = createReadingFormDraft(packageWithFigure);
      let revision = 1;
      for (const form of describeReadingForms(packageWithFigure)) {
        const rows = readReadingFormRows(original, form.id, { expectedRevision: 1, offset: 0, limit: 100 }).rows;
        if (rows.length) {
          const result = await invoke("research_reader.form.write", { mutationId: `forms.${form.id}`, expectedRevision: revision,
            formId: form.id, upserts: rows, removeRowIds: [] });
          assert.equal(result.status, "succeeded"); revision++;
        }
      }
      assert.equal((await invoke("research_reader.target.batch", { mutationId: "images.one", expectedRevision: revision, forms: [],
        images: [{ id: "figure.task", purpose: "figure", mediaType: "image/png", license: "Synthetic test chart", available: true,
          required: readingImage.required, sourceSpanRef: "span1", artifactSha256: imageSha }] })).status, "succeeded");
      assert.equal((await invoke("research_reader.target.seal", { mutationId: "seal.final", expectedRevision: revision + 1, completionLevel: "complete" })).status, "succeeded");
      return;
    }
    if (loaded.document.kind !== "question") throw new Error("test.kind");
    const before = f.documentStorage(entry.targetNamespace).writes.length;
    const rejected = await invoke("research_reader.question.answer", { wrong: "closed arguments" });
    assert.equal(rejected.status, "failed"); assert.equal(rejected.disposition, "rejected");
    assert.equal((rejected.result as { disposition: string }).disposition, "validation_failed");
    assert.ok(f.documentStorage(entry.targetNamespace).writes.length > before, "technical journal committed, so no no-effect refund is claimed");
    const answer = { ...q.answer, questionRef: loaded.document.target.question.requestRef, targetRef: loaded.document.target.question.targetRef };
    assert.equal((await invoke("research_reader.question.answer", { mutationId: "answer.final", expectedRevision: 1, answer })).status, "succeeded");
    assert.equal((await invoke("research_reader.question.seal", { mutationId: "seal.final", expectedRevision: 2, completionLevel: "complete" })).status, "succeeded");
  };
  const snapshot: ComponentWorkbenchPrivateTask["status"] = () => ({ loan_id: loanId, native_phase: unusedReleased ? "released" : admitted ? "active" : "borrowed",
    root: admitted ? { parent_request_id: "synthetic.parent", root_execution_id: "synthetic.root", public_execution_ref: execution, external_task_ref: entry.requestRef } : null, attempts: [] });
  const handle: ComponentWorkbenchPrivateTask = { loanId, owner, status: snapshot, refresh: async () => snapshot(), reconcile: async () => null,
    verifySession: async () => { if (statusFailure) throw statusFailure; }, subscribeInterruption: () => () => {},
    settle: async () => { throw new Error("test.no_framework_settlement"); }, releaseUnused: async () => {
      unusedReleaseCalls++; if (unusedReleaseFailure) throw new Error("test.unused_release_unknown");
      if (admissionMode !== "exhausted") throw new Error("test.not_unused"); unusedReleased = true;
    },
    submit: async request => { submitCalls++; assert.equal(request.caller_idempotency_key, entry.idempotencyKey); assert.equal(request.external_task_ref, entry.requestRef);
      if (admissionMode !== "admitted") return { schema_version: "2.0", operation: "llm.task.submit.result", caller_idempotency_key: entry.idempotencyKey, task_port_ref: report.task_port_ref,
        disposition: "agent_name_pool_exhausted", admitted: false, retryable: true, retry_after_unix_ms: null, execution_ref: admissionMode === "old_execution" ? "synthetic.cached.old.execution" : null,
        lifecycle_state: null, display: null, error: null };
      await executeTools(); admitted = true;
      if (suspendOnSubmit) { f.controller.pauseProjection(); normalAllowed = false; }
      return { schema_version: "2.0", operation: "llm.task.submit.result", caller_idempotency_key: entry.idempotencyKey, task_port_ref: report.task_port_ref,
        disposition: "admitted", admitted: true, retryable: false, retry_after_unix_ms: null, execution_ref: execution, lifecycle_state: "queued", display: null, error: null }; },
  };
  f.setPrivateTools({ prepare: async request => { prepareCalls++; prepareRequest = request; targetSha = await hash(request.owner_handoff!.target);
    assert.equal(Object.hasOwn(request, "handlers"), false); assert.equal(request.module_ref, "yichen.research_reader.private_tools"); return handle; },
    recoverPrepare: async key => key === entry.idempotencyKey && prepareRequest ? handle : null, releaseUnused: async () => { throw new Error("test.not_unused"); } });
  return { ...f, entry, events, submit: () => f.controller.submitPreparedTask(entry.requestRef), resume: () => { normalAllowed = true; f.controller.resumeProjection(); },
    setSuspend: () => { suspendOnSubmit = true; }, setLoseAck: () => { loseAck = true; }, setLoseFinish: () => { loseFinish = true; }, setWrongReport: () => { wrongReport = true; },
    setStatusFailure: (failure: Error | null) => { statusFailure = failure; },
    setAdmission: (mode: typeof admissionMode, failRelease = false) => { admissionMode = mode; unusedReleaseFailure = failRelease; }, unusedReleaseCalls: () => unusedReleaseCalls,
    imageReads: () => imageReads, sealedImageTargetSha: () => sealedImageTargetSha,
    counts: () => ({ prepareCalls, submitCalls, ackCalls, consumeCalls, finishCalls }), read: async () => JSON.parse(new TextDecoder().decode((await f.host.store.load()).bytes!)) };
}
