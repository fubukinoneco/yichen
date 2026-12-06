import assert from "node:assert/strict";
import test from "node:test";
import { serializeReaderState } from "../../../../components/system/yichen.research_reader/frontend/controller.js";
import {
  appendPreparedReaderTask, bindReaderExecution, cancelReaderTask, emptyReaderTaskOwner,
  markReaderSubmissionUnknown, updateReaderTask, validateReaderTaskOwner,
} from "../../../../components/system/yichen.research_reader/frontend/task-owner-state.js";
import { controllerFixture } from "./test-ports.js";
import { readerTaskEntry as entry } from "./task-owner-fixture.js";

test("the owner ledger reuses original submission/cancel transitions without losing task document identity", () => {
  let owner = appendPreparedReaderTask(emptyReaderTaskOwner("reader-test"), entry());
  assert.equal(appendPreparedReaderTask(owner, entry()), owner);
  owner = markReaderSubmissionUnknown(owner, entry().requestRef);
  assert.equal(owner.entries[0]!.submission, "unknown");
  assert.equal(owner.entries[0]!.targetNamespace, entry().targetNamespace);
  owner = bindReaderExecution(owner, entry().requestRef, "execution.one");
  assert.equal(owner.entries[0]!.submission, "submitted");
  owner = cancelReaderTask(owner, entry().requestRef);
  assert.equal(owner.entries[0]!.cancelRequested, true);
  assert.equal(owner.entries[0]!.intentValid, false);
  assert.throws(() => bindReaderExecution(owner, entry().requestRef, "execution.other"), /execution_conflict/);
  assert.throws(() => validateReaderTaskOwner(owner, "other-instance"), /instance_mismatch/);
  assert.throws(() => { owner.entries[0]!.targetNamespace = "another"; }, TypeError);
});

test("eight unsettled requests are a preserved responsibility bound, not a reason to discard Unknown", () => {
  let owner = emptyReaderTaskOwner("reader-test");
  for (let i = 1; i <= 8; i++) owner = appendPreparedReaderTask(owner, entry(i));
  owner = markReaderSubmissionUnknown(owner, entry().requestRef);
  assert.throws(() => appendPreparedReaderTask(owner, entry(9)), /pending_limit/);
  assert.equal(owner.entries.length, 8);
  assert.equal(owner.entries[0]!.submission, "unknown");
  assert.throws(() => updateReaderTask(owner, entry().requestRef, value => ({ ...value, releaseKind: "handoff", releaseReceiptRef: "fake.release" })), /invalid_binding/);
  assert.throws(() => updateReaderTask(owner, entry().requestRef, value => ({ ...value, ack: "acked", ackAttempt: "confirmed" })), /invalid_binding/);
});

test("persisted owner descriptors cannot retarget the original task request or borrow an asset grant", () => {
  const owner = appendPreparedReaderTask(emptyReaderTaskOwner("reader-test"), entry());
  const modified = structuredClone(owner);
  modified.entries[0]!.requestSnapshot.business_input = { ...modified.entries[0]!.requestSnapshot.business_input, target_ref: "other.target" };
  assert.throws(() => validateReaderTaskOwner(modified, "reader-test"), /invalid_binding/);
  const duplicate = structuredClone(owner); duplicate.entries.push({ ...entry(2), targetNamespace: entry().targetNamespace });
  assert.throws(() => validateReaderTaskOwner(duplicate, "reader-test"), /invalid_binding/);
  const grant = structuredClone(owner);
  grant.entries[0]!.requestSnapshot.asset_bindings = [{ authority_token: "not-a-recoverable-grant" }] as never;
  assert.throws(() => validateReaderTaskOwner(grant, "reader-test"), /invalid_state/);
  assert.throws(() => validateReaderTaskOwner({ ...owner, version: 4 }, "reader-test"), /invalid_state/);
});

test("v3 task owner corruption or foreign instance cannot overwrite an existing archive", async () => {
  for (const mutation of ["foreign-instance", "old-owner-version", "old-owner-v2", "unknown-owner-version", "unproved-release", "old-v2-extra-ledger"] as const) {
    const f = controllerFixture();
    const body = JSON.parse(new TextDecoder().decode(serializeReaderState(f.controller.getSnapshot())));
    if (mutation === "foreign-instance") body.taskOwner.ownerInstanceId = "another-instance";
    if (mutation === "old-owner-version") body.taskOwner.version = 1;
    if (mutation === "old-owner-v2") body.taskOwner.version = 2;
    if (mutation === "unknown-owner-version") body.taskOwner.version = 4;
    if (mutation === "unproved-release") body.taskOwner = { ...body.taskOwner, entries: [{ ...entry(), releaseKind: "handoff", releaseReceiptRef: "fake" }] };
    if (mutation === "old-v2-extra-ledger") body.version = 2;
    const bytes = new TextEncoder().encode(JSON.stringify(body)); await f.host.store.save(0, bytes); const writes = f.storage.writes.length;
    await assert.rejects(f.controller.initialize());
    assert.equal(f.storage.writes.length, writes); assert.deepEqual((await f.host.store.load()).bytes, bytes);
    await f.controller.dispose();
  }
});
