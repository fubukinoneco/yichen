import assert from "node:assert/strict";
import test from "node:test";
import { questionFixture } from "./question-fixture.js";
import { controllerFixture } from "./test-ports.js";

test("awaitable Q02 consumption confirms the same owner state bytes and does not call terminal ACK", async () => {
  const { pkg, context, answer } = questionFixture();
  const f = controllerFixture(); await f.controller.initialize(); f.setImport(JSON.stringify(pkg)); await f.controller.importPackage();
  const receipt = await f.controller.commitQuestionAnswer(context, answer);
  assert.equal(f.controller.getSnapshot().questions.length, 1);
  assert.equal(f.controller.getSnapshot().dirty, false);
  assert.equal(f.controller.getSnapshot().storageState, "saved");
  assert.equal(receipt.bodySha256, await f.host.documents!.digest(receipt.bytes));
  assert.deepEqual((await f.host.store.load()).bytes, receipt.bytes);
  assert.equal((await f.host.store.load()).revision, receipt.stateRevision);
  const writes = f.storage.writes.length;
  const duplicate = await f.controller.commitQuestionAnswer(context, answer);
  assert.equal(duplicate.stateRevision, receipt.stateRevision);
  assert.equal(f.storage.writes.length, writes);
  assert.equal(f.taskCalls(), 0);
  await f.controller.dispose();
});

test("a failed owner commit retains the old archive and the pending answer instead of acknowledging it", async () => {
  const { pkg, context, answer } = questionFixture();
  const f = controllerFixture(); await f.controller.initialize(); f.setImport(JSON.stringify(pkg)); await f.controller.importPackage();
  const original = await f.host.store.load();
  f.storage.beforeWrite(async name => { if (name.startsWith("head-")) throw new Error("test.disk_commit_failed"); });
  await assert.rejects(f.controller.commitQuestionAnswer(context, answer));
  assert.equal(f.controller.getSnapshot().questions.length, 1);
  assert.equal(f.controller.getSnapshot().dirty, true);
  assert.equal(f.controller.getSnapshot().storageState, "failed");
  assert.deepEqual((await f.host.store.load()).bytes, original.bytes);
  assert.equal(f.taskCalls(), 0);
  f.storage.beforeWrite(null);
  const receipt = await f.controller.commitQuestionAnswer(context, answer);
  assert.equal(f.controller.getSnapshot().questions.length, 1);
  assert.deepEqual((await f.host.store.load()).bytes, receipt.bytes);
  await f.controller.dispose();
});

test("normal saves queued before owner consumption cannot later overwrite its result", async () => {
  const { pkg, context, answer } = questionFixture();
  const f = controllerFixture(); await f.controller.initialize(); f.setImport(JSON.stringify(pkg)); await f.controller.importPackage();
  let started!: () => void, release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  const writing = new Promise<void>(resolve => { started = resolve; });
  let block = true;
  f.storage.beforeWrite(async name => { if (block && name.startsWith("head-")) { block = false; started(); await gate; } });
  f.controller.setQuestionDraft("An old queued draft");
  const oldSave = f.controller.retrySave(); await writing;
  const consumption = f.controller.commitQuestionAnswer(context, answer);
  f.controller.setQuestionDraft("The latest user draft");
  release(); await oldSave;
  const receipt = await consumption;
  const saved = JSON.parse(new TextDecoder().decode(receipt.bytes));
  assert.equal(saved.questionDraft, "The latest user draft");
  assert.equal(saved.questions.length, 1);
  assert.equal(f.controller.getSnapshot().dirty, false);
  await f.controller.dispose();
});

test("a successful old owner save cannot clear edits made while its IO was pending", async () => {
  const { pkg, context, answer } = questionFixture();
  const f = controllerFixture(); await f.controller.initialize(); f.setImport(JSON.stringify(pkg)); await f.controller.importPackage();
  let started!: () => void, release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  const writing = new Promise<void>(resolve => { started = resolve; });
  let block = true;
  f.storage.beforeWrite(async name => { if (block && name.startsWith("head-")) { block = false; started(); await gate; } });
  const consumption = f.controller.commitQuestionAnswer(context, answer); await writing;
  f.controller.setQuestionDraft("An edit after the owner snapshot");
  release(); await consumption;
  assert.equal(f.controller.getSnapshot().dirty, true);
  assert.equal(f.controller.getSnapshot().questionDraft, "An edit after the owner snapshot");
  await f.controller.retrySave();
  const saved = JSON.parse(new TextDecoder().decode((await f.host.store.load()).bytes!));
  assert.equal(saved.questions.length, 1); assert.equal(saved.questionDraft, "An edit after the owner snapshot");
  assert.equal(f.controller.getSnapshot().dirty, false);
  await f.controller.dispose();
});

test("suspended owner consumption can use an injected granted port on the original store queue", async () => {
  const { pkg, context, answer } = questionFixture();
  const f = controllerFixture(); await f.controller.initialize(); f.setImport(JSON.stringify(pkg)); await f.controller.importPackage();
  const originalWrite = f.storage.port.atomicReplace;
  const granted = { read: f.storage.port.read, list: f.storage.port.list, atomicReplace: originalWrite };
  f.storage.port.atomicReplace = async () => { throw new Error("test.ordinary_scope_suspended"); };
  f.controller.pauseProjection();
  const receipt = await f.controller.commitQuestionAnswer(context, answer, owner => owner, granted);
  assert.equal(f.controller.getSnapshot().questions.length, 1);
  assert.deepEqual((await f.host.store.load()).bytes, receipt.bytes);
  assert.equal(f.taskCalls(), 0);
  f.storage.port.atomicReplace = originalWrite;
  await f.controller.dispose();
});
