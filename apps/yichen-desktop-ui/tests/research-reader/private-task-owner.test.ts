import assert from "node:assert/strict";
import test from "node:test";
import { privateOwnerFixture } from "./private-owner-fixture.js";
import { isReaderTaskActive } from "../../../../components/system/yichen.research_reader/frontend/task-owner-state.js";
import { ResearchReaderController } from "../../../../components/system/yichen.research_reader/frontend/controller.js";
import { controllerFixture } from "./test-ports.js";

test("generation needs original private tools and obeys current readiness false/true edges", async () => {
  const f = controllerFixture();
  assert.equal(f.controller.aiAvailability().generation, false);
  let publish: ((available: boolean) => void) | undefined;
  const controller = new ResearchReaderController(f.runtime, { ...f.host, workbench: { ...f.host.workbench,
    privateTools: { prepare: async () => { throw new Error("test.no_submit"); }, recoverPrepare: async () => null, releaseUnused: async () => {} },
    subscribeReadiness: async listener => {
      publish = available => listener({ available, sourceCurrent: true, revision: 1, generation: 1 });
      publish(false); return () => {};
    } } });
  await controller.initialize(); assert.equal(controller.aiAvailability().generation, false);
  publish!(true); assert.equal(controller.aiAvailability().generation, true);
  publish!(false); assert.equal(controller.aiAvailability().generation, false);
  assert.equal(f.taskCalls(), 0); await controller.dispose();
});

test("injected two-holder SDK runs the original Worker target through durable consume, original ACK and finish", async () => {
  const f = await privateOwnerFixture(); await f.submit();
  const saved = await f.read(), row = saved.taskOwner.entries[0];
  assert.equal(saved.questions.length, 1); assert.equal(row.consumption, "accepted"); assert.equal(row.ack, "acked");
  assert.equal(row.handoffBinding.disposition, "accepted"); assert.equal(row.handoffBinding.target_ref, f.entry.targetRef);
  assert.equal(row.deliveryRecord.ack_key, row.ackIdempotencyKey); assert.equal(row.deliveryRecord.acknowledged_at_unix_ms, 1234567);
  assert.equal(row.releaseKind, "handoff"); assert.equal(f.controller.aiAvailability().generation, true);
  assert.ok(row.businessDelivery); assert.deepEqual(row.nativeAcknowledgement.response.acknowledged_at_unix_ms, 1234567);
  assert.equal(row.nativeConsumptionReceipt.receipt_ref, row.ownerReceipt.receiptRef); assert.equal(row.nativeFinish.fully_released, true);
  assert.deepEqual(f.counts(), { prepareCalls: 1, submitCalls: 1, ackCalls: 1, consumeCalls: 5, finishCalls: 1 });
  assert.ok(f.events.indexOf("ack") > f.events.indexOf("consume")); assert.ok(f.events.indexOf("finish") > f.events.indexOf("ack"));
  await f.controller.recoverManagedTasks();
  assert.equal(f.counts().submitCalls, 1); assert.equal(f.counts().ackCalls, 1); assert.equal(f.counts().finishCalls, 1);
  assert.equal(f.taskCalls(), 0); await f.controller.dispose();
});

test("a lost original ACK reply recovers its actual response without a new submission or ACK key", async () => {
  const f = await privateOwnerFixture(); f.setLoseAck();
  await assert.rejects(f.submit(), /lost_ack_response/);
  const pending = (await f.read()).taskOwner.entries[0];
  assert.equal(pending.consumption, "accepted"); assert.equal(pending.ackAttempt, "unknown"); assert.equal(pending.deliveryRecord, null);
  const key = pending.ackIdempotencyKey;
  await f.controller.recoverManagedTasks();
  const saved = await f.read();
  assert.equal(saved.questions.length, 1); assert.equal(saved.taskOwner.entries[0].deliveryRecord.ack_key, key);
  assert.equal(f.counts().ackCalls, 1); assert.equal(f.counts().submitCalls, 1); assert.equal(f.counts().finishCalls, 1);
  await f.controller.dispose();
});

test("closing the projection does not revoke the captured writer before ACK and finish", async () => {
  const f = await privateOwnerFixture(); f.setSuspend(); await f.submit();
  const background = await f.read();
  assert.equal(background.questions.length, 1); assert.equal(background.taskOwner.entries[0].ack, "acked");
  assert.equal(background.taskOwner.entries[0].deliveryRecord.acknowledged_at_unix_ms, 1234567);
  assert.equal(background.taskOwner.entries[0].releaseKind, null, "the already-revoked owner port must not be used to save its release fact");
  f.resume(); await f.controller.recoverManagedTasks();
  assert.equal((await f.read()).taskOwner.entries[0].releaseKind, "handoff");
  assert.equal(f.counts().ackCalls, 1); assert.equal(f.counts().finishCalls, 1);
  await f.controller.dispose();
});

test("an unrelated native report cannot activate data, consume a receipt or acknowledge the wrong Task", async () => {
  const f = await privateOwnerFixture(); f.setWrongReport();
  await assert.rejects(f.submit(), /original_report_mismatch/);
  const saved = await f.read();
  assert.equal(saved.questions.length, 0); assert.equal(saved.taskOwner.entries[0].consumption, "pending");
  assert.equal(f.counts().consumeCalls, 0); assert.equal(f.counts().ackCalls, 0); assert.equal(f.counts().finishCalls, 0);
  await f.controller.dispose();
});

test("failed owner head publication retains the old archive and completes only after actual same-state readback", async () => {
  const f = await privateOwnerFixture();
  f.storage.beforeWrite(async name => { if (name.startsWith("head-") && f.controller.getSnapshot().taskOwner.entries[0]?.consumption === "accepted") throw new Error("test.owner_head_failed"); });
  await assert.rejects(f.submit(), /owner_head_failed/);
  const retained = await f.read();
  assert.equal(retained.questions.length, 0); assert.equal(retained.taskOwner.entries[0].consumption, "pending");
  assert.equal(f.counts().consumeCalls, 0); assert.equal(f.counts().ackCalls, 0);
  f.storage.beforeWrite(null); await f.controller.recoverManagedTasks();
  const saved = await f.read(); assert.equal(saved.questions.length, 1); assert.equal(saved.taskOwner.entries[0].ack, "acked");
  assert.equal(f.counts().submitCalls, 1); assert.equal(f.counts().ackCalls, 1);
  await f.controller.dispose();
});

test("only the exact native restart error code interrupts a surviving service and frees its old business slot", async () => {
  const f = await privateOwnerFixture();
  f.setStatusFailure(Object.assign(new Error("Desktop runtime command failed"), { code: "llm.workbench.task_interrupted_by_restart" }));
  await assert.rejects(f.submit(), /Desktop runtime command failed/);
  const entry = f.controller.getSnapshot().taskOwner.entries[0]!;
  assert.equal(entry.interruption, "workbench_restart"); assert.equal(entry.releaseKind, null); assert.equal(entry.businessDelivery, null); assert.equal(isReaderTaskActive(entry), false);
  const before = f.counts(); await f.controller.recoverManagedTasks(); assert.deepEqual(f.counts(), before);
  f.setRequestId(() => "00000000-0000-4000-8000-000000000002");
  const fresh = await f.controller.prepareQuestionTask(); assert.notEqual(fresh.targetNamespace, entry.targetNamespace); assert.equal(isReaderTaskActive(fresh), true);
  assert.equal(f.counts().ackCalls, 0); assert.equal(f.taskCalls(), 0); await f.controller.dispose();
});

test("message text, unavailability and task absence never fabricate native restart evidence", async () => {
  for (const failure of [new Error("llm.workbench.task_interrupted_by_restart"), Object.assign(new Error("Desktop runtime command failed"), { code: "llm.workbench.unavailable" }), Object.assign(new Error("Desktop runtime command failed"), { code: "llm.workbench.task_not_found" })]) {
    const f = await privateOwnerFixture(); f.setStatusFailure(failure); await assert.rejects(f.submit());
    const entry = f.controller.getSnapshot().taskOwner.entries[0]!;
    assert.equal(entry.interruption, null); assert.equal(entry.releaseKind, null); assert.equal(isReaderTaskActive(entry), true); assert.equal(f.counts().ackCalls, 0);
    await f.controller.dispose();
  }
});

test("definite fresh name-pool refusal frees a business slot only after native unused release and original released snapshot", async () => {
  const f = await privateOwnerFixture(); f.setAdmission("exhausted");
  await assert.rejects(f.submit(), /not_admitted/);
  const entry = f.controller.getSnapshot().taskOwner.entries[0]!;
  assert.equal(entry.releaseKind, "unused"); assert.equal(entry.releaseReceiptRef, "synthetic.private-owner.loan"); assert.equal(entry.reason, "agent_name_pool_exhausted");
  assert.equal(isReaderTaskActive(entry), false); assert.equal(entry.executionRef, null); assert.equal(entry.ownerReceipt, null); assert.equal(entry.ack, "pending");
  const before = f.counts(); await f.controller.recoverManagedTasks(); assert.deepEqual(f.counts(), before); assert.equal(f.unusedReleaseCalls(), 1);
  assert.equal(f.taskCalls(), 0); await f.controller.dispose();
});

test("unknown release or a non-null old execution never becomes unused or releases the old business responsibility", async () => {
  for (const mode of ["unknown_release", "old_execution"] as const) {
    const f = await privateOwnerFixture(); f.setAdmission(mode === "unknown_release" ? "exhausted" : "old_execution", mode === "unknown_release");
    await assert.rejects(f.submit(), mode === "unknown_release" ? /unused_release_unknown/ : /not_admitted/);
    const entry = f.controller.getSnapshot().taskOwner.entries[0]!;
    assert.equal(entry.releaseKind, null); assert.equal(entry.releaseReceiptRef, null); assert.equal(isReaderTaskActive(entry), true); assert.equal(entry.ack, "pending");
    assert.equal(f.unusedReleaseCalls(), mode === "unknown_release" ? 1 : 0); assert.equal(f.taskCalls(), 0); await f.controller.dispose();
  }
});
