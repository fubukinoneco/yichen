import assert from "node:assert/strict";
import test from "node:test";
import { createComponentWorkbenchReadinessSubscription, parseLlmWorkbenchReadinessEdge,
  type LlmWorkbenchReadinessEdge } from "../src/platform/llm-workbench-readiness.js";
import type { ComponentWorkbenchReadiness } from "../src/platform/component-llm-workbench-runtime.js";

const edge = { schema_version: 1, person_id: "a".repeat(64), manager_instance_ref: "b".repeat(32),
  revision: 1, generation: 1, available: true };

test("readiness accepts only bounded owner metadata and strips unrelated payload", () => {
  assert.deepEqual(parseLlmWorkbenchReadinessEdge({ ...edge, raw_payload: "not forwarded" }), edge);
  for (const invalid of [null, {}, { ...edge, person_id: "other" }, { ...edge, manager_instance_ref: "raw payload" },
    { ...edge, revision: 0 }, { ...edge, revision: Number.MAX_SAFE_INTEGER + 1 },
    { ...edge, generation: -1 }, { ...edge, available: "true" }, { ...edge, schema_version: 2 }]) {
    assert.equal(parseLlmWorkbenchReadinessEdge(invalid), null);
  }
});

test("the host-bound source adds zero status reads and events never substitute another person", async () => {
  let reads = 0, subscriptions = 0, stops = 0;
  let send!: (edge: LlmWorkbenchReadinessEdge) => void;
  const subscribe = createComponentWorkbenchReadinessSubscription(async () => {
    reads += 1;
    throw new Error("host source must not be rechecked");
  }, async (listener) => {
    subscriptions += 1;
    send = listener;
    return () => { stops += 1; };
  });
  const changes: ComponentWorkbenchReadiness[] = [];
  const stop = await subscribe({ componentId: "component", instanceId: "instance", sourcePersonId: edge.person_id },
    (change) => changes.push(change));
  send({ ...edge, schema_version: 1 });
  send({ ...edge, schema_version: 1, revision: 2, person_id: "c".repeat(64) });
  stop();
  assert.deepEqual(changes.map((change) => change.sourceCurrent), [true, false]);
  assert.equal("person_id" in changes[0]!, false);
  assert.deepEqual({ reads, subscriptions, stops }, { reads: 0, subscriptions: 1, stops: 1 });
});

test("legacy local source binds once through the original status interface and an invalid owner fails closed", async () => {
  let reads = 0, subscriptions = 0;
  let valid = true;
  const subscribe = createComponentWorkbenchReadinessSubscription(async () => {
    reads += 1;
    return { instance: { owner_kind: "component", owner_id: valid ? "component" : "different",
      instance_id: "instance", person_id: edge.person_id } };
  }, async () => { subscriptions += 1; return () => undefined; });
  await subscribe({ componentId: "component", instanceId: "instance" }, () => undefined);
  assert.deepEqual({ reads, subscriptions }, { reads: 1, subscriptions: 1 });
  valid = false;
  await assert.rejects(subscribe({ componentId: "component", instanceId: "instance" }, () => undefined),
    /component.workbench_readiness_source_changed/);
  assert.deepEqual({ reads, subscriptions }, { reads: 2, subscriptions: 1 });
});
