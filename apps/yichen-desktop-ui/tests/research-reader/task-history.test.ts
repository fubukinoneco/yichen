import assert from "node:assert/strict";
import test from "node:test";
import { parseReaderState, serializeReaderState, ResearchReaderController } from "../../../../components/system/yichen.research_reader/frontend/controller.js";
import { bindReaderExecution, emptyReaderTaskOwner, interruptReaderTasks, isReaderTaskActive, readerHandoffPointer, readerOwnerWithEntries, validateReaderTaskOwner } from "../../../../components/system/yichen.research_reader/frontend/task-owner-state.js";
import { quarantineReaderTerminal, recordReaderHandoffTarget } from "../../../../components/system/yichen.research_reader/frontend/task-consumption.js";
import { loadReaderHistoryPage, parseReaderTaskHistoryPage, prepareReaderHistoryPage } from "../../../../components/system/yichen.research_reader/frontend/task-history.js";
import { controllerFixture } from "./test-ports.js";
import { readerTaskEntry } from "./task-owner-fixture.js";
import { questionFixture } from "./question-fixture.js";

const uuid = (index: number) => `00000000-0000-4000-8000-${index.toString(16).padStart(12, "0")}`;
const interruptedEntry = (index: number) => ({ ...readerTaskEntry(index), interruption: "application_restart" as const, intentValid: false });

test("a new service retains interrupted Unknown facts without recovering Tasks and prepares a fresh namespace", async () => {
  const f = controllerFixture(); await f.controller.initialize(); const q = questionFixture(); f.setImport(JSON.stringify(q.pkg)); await f.controller.importPackage();
  let index = 0; f.setRequestId(() => uuid(++index)); f.controller.setQuestionDraft("Fresh work after interruption");
  const old = await f.controller.prepareQuestionTask(), target = f.documentStorage(old.targetNamespace);
  const originalBytes = [...target.files].map(([name, bytes]) => [name, [...bytes]]);
  await f.controller.dispose();
  const noOldTask = async (): Promise<never> => { throw new Error("test.must_not_recover_old_task"); };
  f.setPrivateTools({ prepare: noOldTask, recoverPrepare: noOldTask, releaseUnused: noOldTask });
  const reopened = new ResearchReaderController(f.runtime, f.host); await reopened.initialize(); reopened.resumeProjection();
  await reopened.recoverManagedTasks();
  const retained = reopened.getSnapshot().taskOwner.entries[0]!;
  assert.equal(retained.interruption, "application_restart"); assert.equal(retained.businessDelivery, null); assert.equal(retained.releaseKind, null);
  assert.equal(isReaderTaskActive(retained), false); assert.equal(f.taskCalls(), 0);
  await assert.rejects(reopened.submitPreparedTask(old.requestRef), /interrupted/);
  const fresh = await reopened.prepareQuestionTask(); assert.notEqual(fresh.requestRef, old.requestRef); assert.notEqual(fresh.targetNamespace, old.targetNamespace);
  assert.notEqual(fresh.baseline!.namespace, old.baseline!.namespace); assert.equal(fresh.interruption, null);
  assert.deepEqual([...target.files].map(([name, bytes]) => [name, [...bytes]]), originalBytes);
  await reopened.dispose();
});

test("interruption frees only logical business slots and never invents release, ACK or NoEffect", () => {
  let owner = emptyReaderTaskOwner("reader-test");
  owner = readerOwnerWithEntries(owner, Array.from({ length: 8 }, (_, index) => readerTaskEntry(index + 1)));
  owner = interruptReaderTasks(owner, "workbench_restart");
  owner = readerOwnerWithEntries(owner, [...owner.entries, ...Array.from({ length: 8 }, (_, index) => readerTaskEntry(index + 9))]);
  assert.equal(owner.entries.filter(isReaderTaskActive).length, 8);
  assert.ok(owner.entries.slice(0, 8).every(entry => entry.interruption === "workbench_restart" && entry.releaseKind === null && entry.ack === "pending" && entry.nativeConsumptionReceipt === null));
  assert.throws(() => bindReaderExecution(owner, owner.entries[0]!.requestRef, "old.execution"), /interrupted/);
});

test("compact native handoff pointers survive an earlier archived entry and escape only JSON Pointer keys", () => {
  const first = interruptedEntry(1), second = readerTaskEntry(2, "/~escaped");
  let owner = readerOwnerWithEntries(emptyReaderTaskOwner("reader-test"), [first, second]);
  owner = bindReaderExecution(owner, second.requestRef, "original.execution");
  owner = recordReaderHandoffTarget(owner, second.requestRef, { target_ref: second.targetRef, target_sha256: "c".repeat(64) });
  owner = quarantineReaderTerminal(owner, second.requestRef, { reportRef: "report.one", executionRef: "original.execution", taskPortRef: "port.one",
    reportSha256: "a".repeat(64), finalRecordSha256: "b".repeat(64), status: "failed" }, "task_failed");
  const path = readerHandoffPointer(second.requestRef, "handoffBinding"), before = JSON.parse(JSON.stringify(owner.nativeHandoffs));
  assert.ok(path.includes("~1~0escaped"));
  const compact = readerOwnerWithEntries(owner, owner.entries.slice(1));
  assert.deepEqual(compact.nativeHandoffs, before); assert.equal(readerHandoffPointer(compact.entries[0]!.requestRef, "handoffBinding"), path);
  const wrong = structuredClone(compact); const [key] = Object.keys(wrong.nativeHandoffs);
  wrong.nativeHandoffs.wrong = wrong.nativeHandoffs[key!]!; delete wrong.nativeHandoffs[key!];
  assert.throws(() => validateReaderTaskOwner(wrong, "reader-test"), /invalid_projection/);
  const mismatch = structuredClone(compact), handoff = Object.values(mismatch.nativeHandoffs)[0]!;
  handoff.handoffBinding = { ...handoff.handoffBinding!, target_ref: "other.target" };
  assert.throws(() => validateReaderTaskOwner(mismatch, "reader-test"), /invalid_projection/);
  const prototype = structuredClone(compact); Object.defineProperty(prototype.nativeHandoffs, "__proto__", { value: null, enumerable: true });
  assert.throws(() => validateReaderTaskOwner(prototype, "reader-test"), /invalid_projection/);
});

test("more than sixty-four historical descriptors use immutable byte-bounded pages, not a lifetime task limit", async () => {
  const f = controllerFixture(); await f.controller.initialize(); let index = 100; f.setRequestId(() => uuid(++index));
  await f.controller.commitTaskOwner(owner => readerOwnerWithEntries(owner, Array.from({ length: 64 }, (_, item) => interruptedEntry(item + 1))));
  assert.equal(await f.controller.archiveTaskHistory(), 64);
  const first = f.controller.getSnapshot().taskOwner.history!;
  assert.equal(f.controller.getSnapshot().taskOwner.entries.length, 0); assert.ok(first.sizeBytes < 8 * 1024 * 1024);
  const page = await f.controller.loadTaskHistoryPage(first); assert.equal(page!.records.length, 64); assert.equal(page!.records[0]!.outcome, "interrupted_unconfirmed");
  assert.equal(page!.records[0]!.entry.releaseKind, null);
  await f.controller.commitTaskOwner(owner => readerOwnerWithEntries(owner, [interruptedEntry(65)]));
  assert.equal(await f.controller.archiveTaskHistory(), 1);
  const second = await f.controller.loadTaskHistoryPage(); assert.equal(second!.sequence, 2); assert.deepEqual(second!.previous, first);
  assert.equal((await f.controller.loadTaskHistoryPage(second!.previous))!.records.length, 64);
  await f.controller.dispose();
});

test("unknown index publication retains the original in-memory index and retries the exact page/body", async () => {
  const f = controllerFixture(); await f.controller.initialize(); f.setRequestId(() => uuid(100));
  await f.controller.commitTaskOwner(owner => readerOwnerWithEntries(owner, [interruptedEntry(1), interruptedEntry(2)]));
  const original = f.storage.port.atomicReplace; let lose = true;
  f.storage.port.atomicReplace = async (name, bytes) => { await original(name, bytes); if (lose && name.startsWith("head-")) { lose = false; throw new Error("test.lost_index_publish_reply"); } };
  await assert.rejects(f.controller.archiveTaskHistory(), /lost_index_publish_reply/);
  assert.equal(f.controller.getSnapshot().taskOwner.entries.length, 2); assert.equal(f.controller.getSnapshot().taskOwner.history, null);
  f.setRequestId(() => { throw new Error("test.must_not_generate_another_page"); });
  await f.controller.retrySave();
  assert.equal(f.controller.getSnapshot().taskOwner.entries.length, 0); assert.equal(f.controller.getSnapshot().taskOwner.history!.pageId, uuid(100));
  assert.equal((await f.controller.loadTaskHistoryPage())!.records.length, 2);
  const revision = (await f.host.store.load()).revision; await f.controller.retrySave(); assert.equal((await f.host.store.load()).revision, revision);
  await f.controller.dispose();
});

test("history rejects loops, foreign owners, future formats and altered bytes without modifying a page", async () => {
  const f = controllerFixture(); await f.controller.initialize(); const records = [{ entry: interruptedEntry(1), question: null, outcome: "interrupted_unconfirmed" as const }];
  const owner = emptyReaderTaskOwner("reader-test"), plan = await prepareReaderHistoryPage(owner, uuid(100), records, f.host.documents!);
  assert.throws(() => parseReaderTaskHistoryPage({ ...plan.page, version: 2 }, plan.reference), /invalid_page/);
  assert.throws(() => parseReaderTaskHistoryPage({ ...plan.page, previous: { ...plan.reference, sequence: 0 } }, plan.reference), /invalid_reference/);
  assert.throws(() => parseReaderTaskHistoryPage(plan.page, { ...plan.reference, ownerInstanceId: "other" }), /invalid_page/);
  const storage = f.documentStorage(plan.reference.namespace); await f.host.documents!.store(plan.reference.namespace).save(0, new TextEncoder().encode("tampered"));
  const writes = storage.writes.length;
  await assert.rejects(loadReaderHistoryPage(plan.reference, f.controller.taskDocumentRegistry(), f.host.documents!), /page_unconfirmed/);
  assert.equal(storage.writes.length, writes); await f.controller.dispose();
});

test("duplicate compact snapshot fields are not silently accepted through JSON.parse last-value behavior", () => {
  const f = controllerFixture(), initial = f.controller.getSnapshot(), text = new TextDecoder().decode(serializeReaderState(initial));
  const duplicate = text.replace('"nativeHandoffs":{}', '"nativeHandoffs":{},"nativeHandoffs":{}');
  assert.notEqual(text, duplicate);
  assert.throws(() => parseReaderState(new TextEncoder().encode(duplicate), initial), /noncanonical_state/);
  assert.deepEqual(parseReaderState(new TextEncoder().encode(text), initial).taskOwner.nativeHandoffs, {});
});
