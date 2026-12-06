import assert from "node:assert/strict";
import test from "node:test";
import { createSequencePreferenceRuntime } from "../src/platform/workbench-sequence-preference.js";

test("reads only local preference and sends a revision-bound explicit write", async () => {
  const calls: unknown[] = [];
  const runtime = createSequencePreferenceRuntime(async (name, operation, payload) => {
    calls.push({ name, operation, payload });
    return operation.endsWith("get") ? { enabled: true, revision: 0 } : { enabled: false, revision: 1 };
  });
  assert.deepEqual(await runtime.read(), { enabled: true, revision: 0 });
  assert.deepEqual(await runtime.write(false, 0), { enabled: false, revision: 1 });
  assert.deepEqual(calls, [
    { name: "conversation_framework_sequence_preferences_get", operation: "conversation.framework.sequence.preferences.get", payload: {} },
    { name: "conversation_framework_sequence_preferences_set", operation: "conversation.framework.sequence.preferences.set", payload: { enabled: false, expected_revision: 0 } },
  ]);
});
test("rejects invalid projections and mismatched write receipts without replay", async () => {
  for (const value of [null, [], { enabled: 1, revision: 0 }, { enabled: true, revision: -1 }, { enabled: true, revision: 0.5 }]) {
    await assert.rejects(createSequencePreferenceRuntime(async () => value).read());
  }
  for (const value of [{ enabled: true, revision: 1 }, { enabled: false, revision: 3 }]) {
    let calls = 0;
    const runtime = createSequencePreferenceRuntime(async () => { calls += 1; return value; });
    await assert.rejects(runtime.write(false, 0));
    assert.equal(calls, 1);
  }
});
test("transport uncertainty is not retried automatically", async () => {
  let calls = 0;
  const runtime = createSequencePreferenceRuntime(async () => { calls += 1; throw new Error("reply_lost"); });
  await assert.rejects(runtime.write(false, 0), /reply_lost/u);
  assert.equal(calls, 1);
});
