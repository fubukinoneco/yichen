import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { createContext, runInContext } from "node:vm";

const source = readFileSync(new URL("../../core/beichen_hub/native_ui/formal-tables.js", import.meta.url), "utf8");
const oldTime = "2026-11-09T00:00:00.000Z";
const newTime = "2026-11-09T00:00:00.001Z";

function fixture({
  action = "update",
  disposition = "unchanged",
  returnedTime = oldTime,
  changedBody = false,
} = {}) {
  const member = action.startsWith("membership_");
  const dataset = member ? "social_organizations" : "event_records";
  const recordId = "fixture-record";
  const payload = member
    ? { person_record_id: "member-a", notes: "same" }
    : { summary: "same", occurred_week: "2026-W45" };
  const record = member ? { memberships: [{ ...payload }] } : { ...payload };
  const target = {
    dataset, display_scope: "", record_id: recordId, modified_at: oldTime,
    body_sha256: "old-body", record,
    mutation_capabilities: { schema_version: 1, allowed_actions: [action], denied_actions: {} },
  };
  const reads = [];
  const saves = [];
  const context = createContext({
    crypto: { randomUUID: () => "fixture-mutation" },
    xingshiFormalHostRequest: async (command, { mutation_id, mutation }) => {
      assert.equal(command, "business_save");
      saves.push(mutation);
      return {
        receipt: { dataset, action, disposition, mutation_id, record_id: recordId, person_id: null },
        readback: { dataset, record_id: recordId, modified_at: returnedTime },
        candidate_sha256: "a".repeat(64), reauth_receipt_id: "fixture-reauth",
      };
    },
  });
  runInContext(source, context);
  context.requestProtectedSave = async () => ({ password: "fixture-only", reason: "fixture" });
  context.readXingshiBusinessRecordExact = async (requestedDataset, id, time) => {
    assert.equal(requestedDataset, dataset);
    assert.equal(id, recordId);
    reads.push(time);
    if (reads.length === 1) return target;
    return { ...target, modified_at: time, body_sha256: changedBody ? "different-body" : target.body_sha256 };
  };
  return {
    submit: () => context.submitXingshiBusinessMutation({
      dataset, definition: { title: "Fixture", create: true }, target, action, payload,
      sourceRefs: ["fixture:source"],
    }),
    reads, saves,
  };
}

test("unchanged update and membership update keep their version and still perform exact readback", async () => {
  for (const action of ["update", "membership_update"]) {
    const { submit, reads, saves } = fixture({ action });
    const saved = await submit();
    assert.equal(saved.unchanged, true);
    assert.equal(saved.target.modified_at, oldTime);
    assert.deepEqual(reads, [oldTime, oldTime]);
    assert.equal(saves.length, 1);
  }
});

test("changed receipt requires a different version", async () => {
  const valid = fixture({ disposition: "updated", returnedTime: newTime, changedBody: true });
  const saved = await valid.submit();
  assert.equal(saved.unchanged, false);
  assert.deepEqual(valid.reads, [oldTime, newTime]);
  await assert.rejects(fixture({ disposition: "updated" }).submit(), /执行回执一致/);
  await assert.rejects(fixture({ disposition: "updated", returnedTime: "2026-11-08T23:59:59.999Z" }).submit(), /执行回执一致/);
});

test("unchanged must be an update with the same version and the same full record", async () => {
  await assert.rejects(fixture({ action: "create" }).submit(), /精确候选不匹配/);
  await assert.rejects(fixture({ returnedTime: newTime }).submit(), /执行回执一致/);
  await assert.rejects(fixture({ changedBody: true }).submit(), /无变化回执/);
});
