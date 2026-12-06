import assert from "node:assert/strict";
import test from "node:test";
import type { PrivateToolWorkerContext } from "../../src/components/component-standard-tools/llm-workbench.js";
import { userDataDocumentSha256, USER_DATA_DOCUMENT_CHUNK_BYTES } from "../../src/tools/component-user-data/document-store.js";
import { createDemoPackage } from "../../../../components/system/yichen.research_reader/frontend/domain/fixture.js";
import { describeReadingForms } from "../../../../components/system/yichen.research_reader/frontend/domain/forms.js";
import { createReadingTaskTarget } from "../../../../components/system/yichen.research_reader/frontend/domain/task-target.js";
import type { ReadingTaskInput } from "../../../../components/system/yichen.research_reader/frontend/domain/types.js";
import { invokeResearchReaderTool } from "../../../../components/system/yichen.research_reader/frontend/private-tool-worker.js";
import { serializeReaderTaskDocument } from "../../../../components/system/yichen.research_reader/frontend/task-documents.js";
import { controllerFixture } from "./test-ports.js";

const uuid = "00000000-0000-4000-8000-000000000001";
const sha = (value: string) => userDataDocumentSha256(new TextEncoder().encode(value));

async function fixture(large = false) {
  const f = controllerFixture(); await f.controller.initialize();
  const pkg = createDemoPackage(), sources = structuredClone(pkg.sources);
  if (large) for (let index = 0; index < 420; index++) sources[0]!.blocks.push({ ...sources[0]!.blocks[0]!, id: `stress.block:${index}`,
    ordinal: sources[0]!.blocks.length, section: "Synthetic capacity material", text: "A".repeat(19000) });
  const ids = sources.flatMap(source => source.blocks.map(block => block.id));
  const input: ReadingTaskInput = { identity: { requestRef: `reading.request:${uuid}`, idempotencyKey: `reading.submit:${uuid}`, targetRef: `reading.target:${uuid}`,
    targetRevision: 1, scopeRef: `reading.scope:${uuid}`, publicationIntentRef: `reading.intent:${uuid}`, expectedHeadRevision: null }, assetBindings: [], mode: "academic",
    sourceVersions: pkg.meta.sourceVersions, overviewBlockIds: ids, detailBlockIds: ids, allowedGapBlockIds: [],
    profile: { level: "beginner", priorKnowledge: [], mathLevel: "basic", language: "en", goal: "Study supplied synthetic material" },
    externalResearch: "disabled", adaptation: false, revealBoundary: 0 };
  const candidate = { packageId: pkg.meta.id, packageRevision: 1 };
  const registry = f.controller.taskDocumentRegistry(), namespace = `reading-task-${uuid}`;
  let target = createReadingTaskTarget(input, sources, candidate);
  if (large) {
    // A fixed-width digest is only a sizing placeholder; the one real create below computes the actual binding.
    const common = { format: "reading-task-target" as const, version: 1 as const, kind: "reading" as const,
      binding: { ownerInstanceId: f.runtime.instanceId, kind: "reading" as const, identity: input.identity, inputSha256: "a".repeat(64), baseline: null }, target, priorAnswers: [] as [], attempts: [] };
    let remaining = 8 * 1024 * 1024 - serializeReaderTaskDocument(common).byteLength;
    assert.ok(remaining > 0);
    for (const block of sources[0]!.blocks.slice(3)) {
      const count = Math.min(20000 - block.text.length, remaining);
      block.text += "B".repeat(count); remaining -= count;
    }
    assert.equal(remaining, 0);
    target = createReadingTaskTarget(input, sources, candidate);
  }
  const created = await registry.createTarget(namespace, input.identity, target);
  const ref = `reader.target.${created.bindingSha256}`;
  const storage = f.documentStorage(namespace);
  const port = { read: storage.port.read, list: storage.port.list, atomicReplace: storage.port.atomicReplace };
  let saves = 0;
  let saveHook: ((run: () => Promise<Awaited<ReturnType<PrivateToolWorkerContext["saveDocument"]>>>) => ReturnType<PrivateToolWorkerContext["saveDocument"]>) | null = null;
  async function context(operation: string, args: unknown, attempt = "attempt.1", mode: "execute" | "reconcile" = "execute"): Promise<PrivateToolWorkerContext> {
    const fingerprint = await sha(`synthetic-native-identity:${attempt}:${operation}`);
    return { operation: mode, arguments: JSON.parse(JSON.stringify(args)) as PrivateToolWorkerContext["arguments"], identity: { package_id: "yichen.research_reader.private", package_version: 1, package_digest: fingerprint,
      handler_ref: operation, host_operation: operation, execution_id: "synthetic-engine-execution", generation: 1, step_id: "synthetic-step",
      attempt_ref: attempt, idempotency_key: `synthetic-key:${attempt}`, controller_request_sha256: fingerprint, request_sha256: fingerprint,
      root_execution_id: "synthetic-root", public_execution_ref: "synthetic-public-execution" },
      resources: [{ resource_ref: ref, kind: "directory", representation: "document", operations: mode === "reconcile" ? ["read", "list"] : ["read", "list", "atomic_replace"] }],
      read: async () => { throw new Error("test.no_raw_file_capability"); }, list: async () => { throw new Error("test.no_raw_file_capability"); }, atomicReplace: async () => { throw new Error("test.no_raw_file_capability"); },
      loadDocument: async selected => { assert.equal(selected, ref); return registry.operation(namespace, store => store.load(), port); },
      saveDocument: async (selected, revision, bytes) => {
        assert.equal(selected, ref); assert.equal(mode, "execute"); saves++;
        const run = () => registry.operation(namespace, store => store.save(revision, bytes), port);
        return saveHook ? saveHook(run) : run();
      } };
  }
  return { ...f, pkg, target, registry, namespace, context, storage, saves: () => saves,
    setSaveHook: (hook: typeof saveHook) => { saveHook = hook; },
    read: async () => JSON.parse(new TextDecoder().decode((await registry.store(namespace).load()).bytes!)) };
}

test("isolated domain execution uses only its bound opaque document and saves a full-call fact without host authority", async () => {
  const f = await fixture();
  const args = { mutationId: "write.one", expectedRevision: 1, formId: "C03", upserts: [{ recordKind: "Knowledge", value: f.pkg.knowledge[0]! }], removeRowIds: [] };
  const outcome = await invokeResearchReaderTool(await f.context("research_reader.form.write", args));
  assert.equal(outcome.status, "succeeded"); assert.equal(outcome.disposition, "applied"); assert.equal(f.saves(), 2);
  const saved = await f.read();
  assert.equal(saved.target.draft.revision, 2); assert.equal(saved.target.draft.package.knowledge.length, 1);
  assert.equal(saved.attempts[0].phase, "committed"); assert.equal(saved.attempts[0].afterRevision, 2);
  assert.equal(JSON.stringify(saved).includes("authority_token"), false);
  assert.equal(Object.hasOwn(outcome, "cumulative_usage"), false); assert.equal(f.taskCalls(), 0);
  const replay = await invokeResearchReaderTool(await f.context("research_reader.form.write", args));
  assert.deepEqual(replay, outcome); assert.equal(f.saves(), 2);
  const conflict = await invokeResearchReaderTool(await f.context("research_reader.form.write", { ...args, expectedRevision: 2 }));
  assert.equal(conflict.status, "failed"); assert.equal(f.saves(), 2);
  await f.controller.dispose();
});

test("uncertain completed write is reconciled read-only at the same original attempt, never executed twice", async () => {
  const f = await fixture(); let writes = 0;
  f.setSaveHook(async run => { const value = await run(); if (++writes === 2) throw new Error("test.lost_response_after_commit"); return value; });
  const args = { mutationId: "write.one", expectedRevision: 1, formId: "C03", upserts: [{ recordKind: "Knowledge", value: f.pkg.knowledge[0]! }], removeRowIds: [] };
  assert.equal((await invokeResearchReaderTool(await f.context("research_reader.form.write", args))).status, "outcome_unknown");
  const count = f.saves();
  const result = await invokeResearchReaderTool(await f.context("research_reader.form.write", args, "attempt.1", "reconcile"));
  assert.equal(result.status, "succeeded"); assert.equal(f.saves(), count);
  const saved = await f.read(); assert.equal(saved.target.draft.package.knowledge.length, 1); assert.equal(saved.target.draft.revision, 2);
  await f.controller.dispose();
});

test("pending or missing uncertain effects stay Unknown and reconcile has no write or re-execute", async () => {
  const f = await fixture(); let writes = 0;
  f.setSaveHook(async run => { if (++writes === 2) throw new Error("test.unconfirmed_write"); return run(); });
  const args = { mutationId: "write.one", expectedRevision: 1, formId: "C03", upserts: [{ recordKind: "Knowledge", value: f.pkg.knowledge[0]! }], removeRowIds: [] };
  assert.equal((await invokeResearchReaderTool(await f.context("research_reader.form.write", args))).status, "outcome_unknown");
  const count = f.saves();
  assert.equal((await invokeResearchReaderTool(await f.context("research_reader.form.write", args, "attempt.1", "reconcile"))).status, "outcome_unknown");
  assert.equal((await invokeResearchReaderTool(await f.context("research_reader.form.write", args, "not-recorded", "reconcile"))).status, "outcome_unknown");
  assert.equal(f.saves(), count); assert.equal((await f.read()).target.draft.package.knowledge.length, 0);
  await f.controller.dispose();
});

test("immutable source results are reproduced from the bound source without persisting a second plaintext result", async () => {
  const f = await fixture(), block = f.pkg.sources[0]!.blocks[0]!;
  const args = { sourceRef: f.pkg.sources[0]!.id, blockId: block.id, offset: 0, limit: 1000 };
  const result = await invokeResearchReaderTool(await f.context("research_reader.source.read", args));
  assert.equal(result.status, "succeeded");
  const saved = await f.read(); assert.equal(saved.attempts[0].result.outcome.payload.kind, "immutable");
  assert.equal(JSON.stringify(saved.attempts).includes(block.text), false);
  const writes = f.saves();
  assert.deepEqual(await invokeResearchReaderTool(await f.context("research_reader.source.read", args, "attempt.1", "reconcile")), result);
  assert.equal(f.saves(), writes);
  await f.controller.dispose();
});

test("exact 8MiB target and fourteen original form calls stay below the original no-GC chunk debt limit", { timeout: 120000 }, async t => {
  const f = await fixture(true), initial = await f.registry.store(f.namespace).load();
  assert.equal(initial.bytes!.byteLength, 8 * 1024 * 1024);
  const firstHead = JSON.parse(new TextDecoder().decode(f.storage.files.get(`head-${(initial.revision - 1) % 2}.json`)!));
  let index = 0;
  for (const form of describeReadingForms(f.pkg)) {
    const result = await invokeResearchReaderTool(await f.context("research_reader.form.describe", { formId: form.id }, `large.attempt.${++index}`));
    assert.equal(result.status, "succeeded", JSON.stringify(result));
  }
  const final = await f.registry.store(f.namespace).load();
  const finalHead = JSON.parse(new TextDecoder().decode(f.storage.files.get(`head-${(final.revision - 1) % 2}.json`)!));
  const immutableChunks = Math.floor(7 * 1024 * 1024 / USER_DATA_DOCUMENT_CHUNK_BYTES);
  assert.deepEqual(finalHead.chunks.slice(0, immutableChunks), firstHead.chunks.slice(0, immutableChunks));
  const chunks = [...f.storage.files].filter(([name]) => name.startsWith("chunks/"));
  const debt = chunks.reduce((total, [, bytes]) => total + bytes.byteLength, 0);
  assert.ok(chunks.length <= 512); assert.ok(debt <= 64 * 1024 * 1024);
  assert.equal(f.storage.deleted.length, 0);
  t.diagnostic(JSON.stringify({ initialBytes: initial.bytes!.byteLength, finalBytes: final.bytes!.byteLength, formCalls: index, documentSaves: f.saves(), chunks: chunks.length, retainedBytes: debt }));
  await f.controller.dispose();
});
