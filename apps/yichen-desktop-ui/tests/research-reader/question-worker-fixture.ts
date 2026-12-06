import assert from "node:assert/strict";
import type { PrivateToolWorkerContext } from "../../src/components/component-standard-tools/llm-workbench.js";
import { canonicalReadingJson } from "../../../../components/system/yichen.research_reader/frontend/domain/json.js";
import { invokeResearchReaderTool } from "../../../../components/system/yichen.research_reader/frontend/private-tool-worker.js";
import type { ReadingPackage } from "../../../../components/system/yichen.research_reader/frontend/domain/types.js";
import { controllerFixture } from "./test-ports.js";
import { questionFixture } from "./question-fixture.js";
import { bindReaderExecution } from "../../../../components/system/yichen.research_reader/frontend/task-owner-state.js";

/** Real isolated domain/store exercise over injected IO, not a native/AI measurement receipt. */
export async function questionWorkerFixture(pkg?: ReadingPackage) {
  const f = controllerFixture(); await f.controller.initialize(); const q = questionFixture(pkg);
  f.setImport(JSON.stringify(q.pkg)); await f.controller.importPackage();
  let request = 0; f.setRequestId(() => `00000000-0000-4000-8000-${(++request).toString(16).padStart(12, "0")}`);
  f.controller.setQuestionDraft("Build one complete correction of this frozen source");
  f.controller.setQuestionOptions({ ...f.controller.getSnapshot().questionOptions, outputTargets: ["explanation", "correction"] });
  const entry = await f.controller.prepareQuestionTask(), registry = f.controller.taskDocumentRegistry(), documents = f.host.documents!;
  const targetRef = `reader.target.${entry.targetBindingSha256}`, baselineRef = `reader.baseline.${entry.baseline!.sha256}`;
  const references = [{ ref: targetRef, namespace: entry.targetNamespace, writable: true }, { ref: baselineRef, namespace: entry.baseline!.namespace, writable: false }];
  let sequence = 0, saves = 0, readBytes = 0, writeBytes = 0, metadataBytes = 0;
  const observations: { readBytes: number; writeBytes: number; logicalBytes: number; argumentBytes: number; resultBytes: number }[] = [];
  const ports = new Map(references.map(reference => {
    const original = f.documentStorage(reference.namespace).port;
    return [reference.ref, {
      read: async (path: string) => { const bytes = await original.read(path); readBytes += bytes?.byteLength ?? 0; return bytes; },
      list: async (path: string) => { const values = await original.list(path); metadataBytes += new TextEncoder().encode(JSON.stringify(values)).byteLength; return values; },
      atomicReplace: async (path: string, bytes: readonly number[]) => { assert.equal(reference.writable, true); writeBytes += bytes.length; return original.atomicReplace(path, bytes); },
    }] as const;
  }));
  const resources: PrivateToolWorkerContext["resources"] = references.map(reference => ({ resource_ref: reference.ref, kind: "directory", representation: "document", operations: reference.writable ? ["read", "list", "atomic_replace"] : ["read", "list"] }));
  const invoke = async (operation: string, args: unknown, options: { attempt?: string; mode?: "execute" | "reconcile" } = {}) => {
    readBytes = 0; writeBytes = 0; metadataBytes = 0;
    const attempt = options.attempt ?? `question.attempt.${++sequence}`, fingerprint = await documents.digest(new TextEncoder().encode(`injected.identity:${attempt}:${operation}`));
    const context: PrivateToolWorkerContext = { operation: options.mode ?? "execute", arguments: JSON.parse(JSON.stringify(args)), identity: {
      package_id: "yichen.research_reader.private", package_version: 1, package_digest: fingerprint, handler_ref: operation, host_operation: operation,
      execution_id: "injected.question.engine", generation: 1, step_id: "injected.step", attempt_ref: attempt, idempotency_key: `injected.key:${attempt}`,
      controller_request_sha256: fingerprint, request_sha256: fingerprint, root_execution_id: "injected.root", public_execution_ref: "injected.question.execution" }, resources,
      loadDocument: async ref => { const value = references.find(reference => reference.ref === ref); assert.ok(value); return registry.operation(value.namespace, store => store.load(), ports.get(ref)!); },
      saveDocument: async (ref, revision, bytes) => { const value = references.find(reference => reference.ref === ref); assert.ok(value); assert.equal(value.writable, true); assert.notEqual(options.mode, "reconcile"); saves++;
        return registry.operation(value.namespace, store => store.save(revision, bytes), ports.get(ref)!); },
      read: async () => { throw new Error("test.no_raw_io"); }, list: async () => { throw new Error("test.no_raw_io"); }, atomicReplace: async () => { throw new Error("test.no_raw_io"); } };
    const result = await invokeResearchReaderTool(context);
    const argumentBytes = new TextEncoder().encode(canonicalReadingJson(args)).byteLength, resultBytes = new TextEncoder().encode(canonicalReadingJson(result)).byteLength;
    observations.push({ readBytes, writeBytes, logicalBytes: readBytes + writeBytes + metadataBytes + argumentBytes + resultBytes, argumentBytes, resultBytes });
    return result;
  };
  return { ...f, ...q, entry, registry, invoke, observations, saves: () => saves,
    answer: { ...q.answer, questionRef: entry.requestRef, targetRef: entry.targetRef },
    loaded: () => registry.load(entry), raw: async () => { const snapshot = await registry.store(entry.targetNamespace).load(); return { ...snapshot, body: JSON.parse(new TextDecoder().decode(snapshot.bytes!)) }; } };
}

export async function completeWorkerCorrection(f: Awaited<ReturnType<typeof questionWorkerFixture>>, longMetadata = false) {
  const call = async (operation: string, args: unknown) => { const result = await f.invoke(operation, args); assert.equal(result.status, "succeeded", `${operation}: ${JSON.stringify(result)}`); return result; };
  await call("research_reader.question.answer", { mutationId: "answer.init", expectedRevision: 1, answer: f.answer });
  await call("research_reader.correction.begin", { mutationId: "correction.begin", expectedRevision: 2 });
  await call("research_reader.correction.describe", { formId: "C08" });
  await call("research_reader.correction.read", { formId: "C08", expectedRevision: 3, offset: 0, limit: 100 });
  await call("research_reader.correction.write", { mutationId: "correction.reference", expectedRevision: 3, formId: "C08",
    upserts: [{ recordKind: "Reference", value: { ...f.pkg.references[0]!, revision: 2, reason: "Synthetic corrected reference explanation" } }], removeRowIds: [] });
  await call("research_reader.correction.closure", { expectedRevision: 4, offset: 0, limit: 100 });
  await call("research_reader.correction.metadata", { mutationId: "correction.metadata", expectedRevision: 4, patch: { changedRefs: [f.pkg.references[0]!.id], updatedRefs: [f.pkg.references[0]!.id], unchangedProofs: [] } });
  let revision = 5;
  if (longMetadata) await call("research_reader.question.metadata", { mutationId: "long.metadata", expectedRevision: revision++, patch: { assumptions: Array.from({ length: 100 }, () => "A".repeat(999)) } });
  const checked = await call("research_reader.correction.check", {}); assert.equal((checked.result as { valid: boolean }).valid, true);
  const args = { mutationId: "q02.seal", expectedRevision: revision, completionLevel: "complete" };
  const sealed = await f.invoke("research_reader.question.seal", args, { attempt: "same.final.seal" }); assert.equal(sealed.status, "succeeded");
  const saves = f.saves(); assert.deepEqual(await f.invoke("research_reader.question.seal", args, { attempt: "same.final.seal", mode: "reconcile" }), sealed); assert.equal(f.saves(), saves);
  const loaded = await f.loaded(); if (loaded.document.kind !== "question") throw new Error("test.kind");
  await f.controller.commitTaskOwner(owner => bindReaderExecution(owner, f.entry.requestRef, "injected.question.execution"));
  const binding = { reportRef: "injected.question.report", executionRef: "injected.question.execution", taskPortRef: "injected.question.port",
    reportSha256: "a".repeat(64), finalRecordSha256: "b".repeat(64), status: "completed" as const };
  const result = await f.controller.commitQuestionTaskTerminal(f.entry.requestRef, binding, loaded.document.target);
  assert.equal(result.decision.activated, true);
  return { target: loaded.document.target, result };
}
