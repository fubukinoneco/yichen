import assert from "node:assert/strict";
import test from "node:test";
import { createReadingFormDraft, describeReadingForms, readReadingFormRows } from "../../../../components/system/yichen.research_reader/frontend/domain/forms.js";
import { writeQuestionTaskAnswer, sealQuestionTaskTarget } from "../../../../components/system/yichen.research_reader/frontend/domain/question-target.js";
import { writeReadingTaskForm, sealReadingTaskTarget } from "../../../../components/system/yichen.research_reader/frontend/domain/task-target.js";
import { markReaderAckUnknown, recordReaderDelivery, recordReaderHandoffTarget, recordReaderOwnerReceipt } from "../../../../components/system/yichen.research_reader/frontend/task-consumption.js";
import { bindReaderExecution, cancelReaderTask, readerHandoffPointer, type ManagedReaderTaskEntry, type TaskTerminalBinding } from "../../../../components/system/yichen.research_reader/frontend/task-owner-state.js";
import type { ComponentWorkbenchTerminalReportAckResponse, PrivateToolOwnerConsumptionReceipt } from "../../src/components/component-standard-tools/llm-workbench.js";
import { controllerFixture } from "./test-ports.js";
import { questionFixture } from "./question-fixture.js";

async function fixture() {
  const f = controllerFixture(); await f.controller.initialize();
  const q = questionFixture(); f.setImport(JSON.stringify(q.pkg)); await f.controller.importPackage();
  let id = 0;
  f.setRequestId(() => `00000000-0000-4000-8000-${(++id).toString(16).padStart(12, "0")}`);
  const draft = f.controller.getSnapshot().taskDraft;
  f.controller.setTaskDraft({ ...draft, scope: { sourceVersions: q.pkg.meta.sourceVersions, overviewBlockIds: q.pkg.meta.overviewBlockIds,
    detailBlockIds: q.pkg.meta.detailBlockIds, allowedGapBlockIds: [] } });
  return { ...f, ...q };
}

async function bind(f: Awaited<ReturnType<typeof fixture>>, entry: ManagedReaderTaskEntry) {
  await f.controller.commitTaskOwner(owner => bindReaderExecution(owner, entry.requestRef, `execution.${entry.requestRef}`));
  return f.controller.getSnapshot().taskOwner.entries.find(value => value.requestRef === entry.requestRef)!;
}

const terminal = (entry: ManagedReaderTaskEntry, finalRecordSha256: string): TaskTerminalBinding => ({ reportRef: `report.${entry.requestRef}`,
  executionRef: entry.executionRef!, taskPortRef: `task-port.${entry.requestRef}`, reportSha256: "a".repeat(64), finalRecordSha256, status: "completed" });

async function readingDelivery(f: Awaited<ReturnType<typeof fixture>>, entry: ManagedReaderTaskEntry) {
  const registry = f.controller.taskDocumentRegistry(), loaded = await registry.load(entry);
  if (loaded.document.kind !== "reading") throw new Error("test.kind");
  let target = loaded.document.target;
  const original = createReadingFormDraft(f.pkg);
  for (const form of describeReadingForms(f.pkg)) {
    const rows = readReadingFormRows(original, form.id, { expectedRevision: 1, offset: 0, limit: 100 }).rows;
    if (rows.length) target = writeReadingTaskForm(target, { mutationId: `write.${form.id}`, expectedRevision: target.draft.revision,
      formId: form.id, upserts: rows, removeRowIds: [] }).target;
  }
  target = sealReadingTaskTarget(target, { mutationId: "seal.final", expectedRevision: target.draft.revision, completionLevel: "complete" }).target;
  const confirmed = await registry.save(entry, loaded, { ...loaded.document, target });
  const binding = terminal(entry, confirmed.sha256);
  return { binding, delivery: { reportRef: binding.reportRef, executionRef: binding.executionRef, targetRef: entry.targetRef,
    status: binding.status, sealed: true, publicationIntentRef: entry.publicationIntentRef, candidate: target.draft.package, userConfirmed: false, correction: null } };
}

async function questionDelivery(f: Awaited<ReturnType<typeof fixture>>, entry: ManagedReaderTaskEntry) {
  const registry = f.controller.taskDocumentRegistry(), loaded = await registry.load(entry);
  if (loaded.document.kind !== "question") throw new Error("test.kind");
  const context = loaded.document.target.question;
  const answer = { ...f.answer, questionRef: context.requestRef, targetRef: context.targetRef };
  let target = writeQuestionTaskAnswer(loaded.document.target, { mutationId: "answer.final", expectedRevision: 1, answer }).target;
  target = sealQuestionTaskTarget(target, { mutationId: "seal.final", expectedRevision: target.revision, completionLevel: "complete" }, f.pkg).target;
  const confirmed = await registry.save(entry, loaded, { ...loaded.document, target });
  return { target, binding: terminal(entry, confirmed.sha256) };
}

test("controller preparation freezes real targets before recording their original submit identity, without submitting", async () => {
  const f = await fixture();
  const reading = await f.controller.prepareReadingTask();
  const target = await f.controller.taskDocumentRegistry().load(reading);
  assert.equal(target.document.kind, "reading");
  if (target.document.kind !== "reading") throw new Error("test.kind");
  assert.equal(target.document.target.draft.package.meta.id, f.pkg.meta.id);
  assert.equal(target.document.target.draft.package.meta.revision, f.pkg.meta.revision + 1);
  assert.notEqual(reading.targetRef, target.document.target.draft.package.meta.id);
  assert.deepEqual(reading.requestSnapshot.asset_bindings, []);
  f.controller.setQuestionDraft("Ask from this exact baseline");
  const question = await f.controller.prepareQuestionTask();
  assert.equal(question.kind, "question"); assert.equal(question.baseline!.packageRevision, f.pkg.meta.revision);
  const qTarget = await f.controller.taskDocumentRegistry().load(question);
  assert.equal(qTarget.document.kind, "question");
  assert.equal(question.submission, "prepared"); assert.equal(question.executionRef, null);
  const saved = JSON.parse(new TextDecoder().decode((await f.host.store.load()).bytes!));
  assert.equal(saved.taskOwner.entries.length, 2); assert.equal(f.taskCalls(), 0);
  await f.controller.dispose();
});

test("queued preparation binds the requested input, not a later unsent edit", async () => {
  const f = await fixture();
  try {
    const draft = f.controller.getSnapshot().taskDraft;
    f.controller.setTaskDraft({ ...draft, goal: "original goal" });
    const pending = f.controller.prepareReadingTask();
    f.controller.setTaskDraft({ ...draft, goal: "next goal" });
    const entry = await pending;
    const loaded = await f.controller.taskDocumentRegistry().load(entry);
    if (loaded.document.kind !== "reading") throw new Error("test.kind");
    assert.equal(loaded.document.target.input.profile.goal, "original goal");
    assert.equal(loaded.document.target.input.identity.expectedHeadRevision, f.pkg.meta.revision);
    assert.equal(f.controller.getSnapshot().taskDraft.goal, "next goal");
    assert.equal(f.taskCalls(), 0);
  } finally { await f.controller.dispose(); }
});

test("a double click while submission is pending cannot create a second target or request", async () => {
  const f = await fixture();
  const unused = async (): Promise<never> => { throw new Error("unexpected workbench call"); };
  f.setPrivateTools({ prepare: unused, recoverPrepare: unused, releaseUnused: unused });
  const submitted: string[] = [];
  let accepted!: () => void;
  const acceptance = new Promise<void>(resolve => { accepted = resolve; });
  let atSubmit!: () => void;
  const reached = new Promise<void>(resolve => { atSubmit = resolve; });
  f.controller.submitPreparedTask = async requestRef => {
    submitted.push(requestRef);
    atSubmit();
    if (submitted.length === 1) await acceptance;
  };
  const draft = f.controller.getSnapshot().taskDraft;
  await assert.rejects(f.controller.generate({ ...draft, externalResearch: true }), /external_research_not_granted/);
  assert.equal(submitted.length, 0);
  const first = f.controller.generate(draft);
  try {
    const duplicate = f.controller.generate(draft).then(() => "duplicate", (err: Error) => err.message);
    await reached;
    assert.equal(await duplicate, "reader.task.already_submitting");
    await assert.rejects(f.controller.generate(draft), /already_submitting/);
    assert.equal(f.controller.getSnapshot().taskOwner.entries.length, 1);
    accepted();
    await first;
    await f.controller.generate({ ...draft, goal: "next submission" });
    assert.equal(new Set(submitted).size, 2);
    assert.equal(f.controller.getSnapshot().taskOwner.entries.length, 2);
  } finally { accepted(); await first; await f.controller.dispose(); }
});

test("a managed question keeps the question and reading baseline selected at the click", async () => {
  const f = await fixture();
  try {
    f.controller.setQuestionDraft("original question");
    const pending = f.controller.prepareQuestionTask();
    f.controller.setQuestionDraft("later text");
    const loaded = await f.controller.taskDocumentRegistry().load(await pending);
    if (loaded.document.kind !== "question") throw new Error("test.kind");
    assert.equal(loaded.document.target.question.questionText, "original question");
    assert.equal(loaded.document.target.question.packageRevision, f.pkg.meta.revision);
    assert.equal(f.controller.getSnapshot().questionDraft, "later text");
  } finally { await f.controller.dispose(); }
});

test("an unconfirmed scope fails before any target or submit is created", async () => {
  const f = await fixture();
  f.controller.setTaskDraft({ ...f.controller.getSnapshot().taskDraft, scope: { sourceVersions: f.pkg.meta.sourceVersions, overviewBlockIds: [], detailBlockIds: [], allowedGapBlockIds: [] } });
  await assert.rejects(f.controller.prepareReadingTask(), /scope_unconfirmed/);
  assert.equal(f.controller.getSnapshot().taskOwner.entries.length, 0); assert.equal(f.taskCalls(), 0);
  await f.controller.dispose();
});

test("task preparation does not invent an external-research grant or accept a path as its host identity", async () => {
  const f = await fixture();
  const draft = f.controller.getSnapshot().taskDraft;
  f.controller.setTaskDraft({ ...draft, externalResearch: true });
  await assert.rejects(f.controller.prepareReadingTask(), /external_research_not_granted/);
  f.controller.setTaskDraft(draft);
  f.setRequestId(() => "../another-owner");
  await assert.rejects(f.controller.prepareReadingTask(), /host_request_id_invalid/);
  assert.equal(f.controller.getSnapshot().taskOwner.entries.length, 0); assert.equal(f.taskCalls(), 0);
  await f.controller.dispose();
});

test("reading terminal consumption persists candidate and ledger together before any receipt or terminal ACK", async () => {
  const f = await fixture(), entry = await bind(f, await f.controller.prepareReadingTask());
  const { binding, delivery } = await readingDelivery(f, entry);
  const consumed = await f.controller.commitReadingTaskTerminal(entry.requestRef, binding, delivery);
  assert.equal(consumed.decision.activated, true);
  const saved = JSON.parse(new TextDecoder().decode(consumed.commit.bytes));
  assert.equal(saved.reading.package.meta.revision, 2);
  assert.equal(saved.taskOwner.entries[0].consumption, "accepted"); assert.equal(saved.taskOwner.entries[0].ack, "ready");
  assert.equal(saved.taskOwner.entries[0].ownerReceipt, null); assert.equal(saved.taskOwner.entries[0].ackAttempt, "not_sent");
  assert.deepEqual((await f.host.store.load()).bytes, consumed.commit.bytes);
  const writes = f.storage.writes.length;
  const replay = await f.controller.commitReadingTaskTerminal(entry.requestRef, binding, delivery);
  assert.equal(replay.decision.duplicate, true); assert.equal(f.storage.writes.length, writes);
  await assert.rejects(f.controller.commitReadingTaskTerminal(entry.requestRef, { ...binding, reportSha256: "b".repeat(64) }, delivery), /terminal_conflict/);
  assert.equal(f.taskCalls(), 0); await f.controller.dispose();
});

test("cancelled reading results are durably quarantined rather than replacing the active package", async () => {
  const f = await fixture(), entry = await bind(f, await f.controller.prepareReadingTask());
  const { binding, delivery } = await readingDelivery(f, entry);
  await f.controller.commitTaskOwner(owner => cancelReaderTask(owner, entry.requestRef));
  const result = await f.controller.commitReadingTaskTerminal(entry.requestRef, binding, delivery);
  assert.equal(result.decision.activated, false); assert.equal(result.decision.reason, "publication_intent_invalid");
  const saved = JSON.parse(new TextDecoder().decode(result.commit.bytes));
  assert.equal(saved.reading.package.meta.revision, 1); assert.equal(saved.taskOwner.entries[0].consumption, "quarantined");
  assert.equal(saved.taskOwner.entries[0].ownerReceipt, null); assert.equal(saved.taskOwner.entries[0].ack, "ready");
  await f.controller.dispose();
});

test("Q02 acceptance saves through the same original owner without replacing the active package", async () => {
  const f = await fixture(); f.controller.setQuestionDraft("Question to save");
  const entry = await bind(f, await f.controller.prepareQuestionTask()), { target, binding } = await questionDelivery(f, entry);
  const result = await f.controller.commitQuestionTaskTerminal(entry.requestRef, binding, target);
  assert.equal(result.decision.activated, true);
  const saved = JSON.parse(new TextDecoder().decode(result.commit.bytes));
  assert.equal(saved.questions.length, 1); assert.equal(saved.questions[0].context.requestRef, entry.requestRef);
  assert.equal(saved.reading.package.meta.revision, 1); assert.equal(saved.taskOwner.entries[0].consumption, "accepted");
  const writes = f.storage.writes.length;
  const replay = await f.controller.commitQuestionTaskTerminal(entry.requestRef, binding, target);
  assert.equal(replay.decision.duplicate, true); assert.equal(f.storage.writes.length, writes);
  assert.equal(f.taskCalls(), 0); await f.controller.dispose();
});

test("a changed current baseline quarantines an old Q02 while retaining that target for recovery", async () => {
  const f = await fixture(); f.controller.setQuestionDraft("Question before switching package");
  const entry = await bind(f, await f.controller.prepareQuestionTask()), { target, binding } = await questionDelivery(f, entry);
  f.setImport(JSON.stringify({ ...f.pkg, meta: { ...f.pkg.meta, revision: 2 } })); await f.controller.importPackage();
  const result = await f.controller.commitQuestionTaskTerminal(entry.requestRef, binding, target);
  assert.equal(result.decision.reason, "question_baseline_changed"); assert.equal(result.decision.activated, false);
  const saved = JSON.parse(new TextDecoder().decode(result.commit.bytes));
  assert.equal(saved.reading.package.meta.revision, 2); assert.equal(saved.questions.length, 0);
  assert.equal(saved.taskOwner.entries[0].consumption, "quarantined");
  assert.equal((await f.controller.taskDocumentRegistry().load(entry)).sha256, binding.finalRecordSha256);
  await f.controller.dispose();
});

test("owner receipt and original ACK state cannot advance before durable consumption", async () => {
  const f = await fixture(); f.controller.setQuestionDraft("Receipt ordering");
  const entry = await bind(f, await f.controller.prepareQuestionTask()), { target, binding } = await questionDelivery(f, entry);
  const ack: ComponentWorkbenchTerminalReportAckResponse = { schema_version: "2.0", operation: "llm.task.terminal-report.ack.result", caller_idempotency_key: entry.ackIdempotencyKey,
    report_ref: binding.reportRef, disposition: "accepted", acknowledged: true, acknowledged_at_unix_ms: 123, error: null };
  const receipt = {} as PrivateToolOwnerConsumptionReceipt;
  const initial = f.controller.getSnapshot().taskOwner;
  assert.throws(() => recordReaderOwnerReceipt(initial, entry.requestRef, binding, receipt), /receipt_before_consume/);
  assert.throws(() => markReaderAckUnknown(initial, entry.requestRef), /ack_before_receipt/);
  assert.throws(() => recordReaderDelivery(initial, entry.requestRef, ack), /ack_before_receipt/);
  const consumed = await f.controller.commitQuestionTaskTerminal(entry.requestRef, binding, target);
  const handoff = recordReaderHandoffTarget(consumed.decision.owner, entry.requestRef, { target_ref: entry.targetRef, target_sha256: "f".repeat(64) });
  const full: PrivateToolOwnerConsumptionReceipt = { schema_version: "1.0", receipt_ref: "injected.native.receipt", receipt_sha256: "c".repeat(64), loan_id: "injected.loan",
    binding: handoff.entries[0]!.handoffBinding!, resource_ref: "reader.owner", store_relative_path: "instances/i-test/reading-session-v1", revision: 123,
    body_sha256: "d".repeat(64), head_sha256: "e".repeat(64), head_pair_sha256: ["e".repeat(64), null], size_bytes: 1024, write_generation: 1,
    binding_pointer: readerHandoffPointer(entry.requestRef, "handoffBinding"),
    finalization: { schema_version: "1.0", finalization_id: "f".repeat(64), relative_path: `instances/i-test/reading-session-v1/handoff-finalization/${"f".repeat(64)}.json`,
      identity: { person_id: "test-person", workspace_id: "test-workspace", principal_id: "test-principal", device_id: "test-device", component_id: "yichen.research_reader", instance_id: "reader-test", epoch_sha256: "e".repeat(64) },
      task: { loan_id: "injected.loan", declaration_sha256: "d".repeat(64), task_port_ref: binding.taskPortRef, caller_idempotency_key: entry.idempotencyKey, external_task_ref: entry.requestRef, execution_ref: entry.executionRef! } } };
  const bound = recordReaderOwnerReceipt(handoff, entry.requestRef, binding, full);
  const unknown = markReaderAckUnknown(bound, entry.requestRef);
  assert.equal(unknown.entries[0]!.ackAttempt, "unknown"); assert.equal(unknown.entries[0]!.ack, "ready");
  const confirmed = recordReaderDelivery(unknown, entry.requestRef, ack);
  assert.equal(confirmed.entries[0]!.ack, "acked"); assert.equal(confirmed.entries[0]!.releaseKind, null);
  assert.throws(() => recordReaderDelivery(unknown, entry.requestRef, { ...ack, report_ref: "different.report" }), /delivery_ack_before_consume/);
  assert.equal(f.taskCalls(), 0); await f.controller.dispose();
});
