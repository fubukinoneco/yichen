import assert from "node:assert/strict";
import test from "node:test";

import {
  ComponentBindingCompensationQueue,
  compensateComponentBindings,
} from "../src/components/component-binding-compensation.js";

test("failed binding compensation is retained and retried", async () => {
  const queue = new ComponentBindingCompensationQueue();
  const compensation = { bindingId: "binding-orphan", expectedRevision: 4 };
  assert.equal(
    await queue.release(compensation, async () => {
      throw new Error("offline");
    }),
    false,
  );
  assert.deepEqual(queue.values(), [compensation]);
  const released: Array<[string, number]> = [];
  assert.equal(
    await queue.retry(async (bindingId, expectedRevision) => {
      released.push([bindingId, expectedRevision]);
    }),
    1,
  );
  assert.deepEqual(released, [["binding-orphan", 4]]);
  assert.equal(queue.size, 0);
});

test("cancelled restoration compensates every binding not handed to UI", async () => {
  const queue = new ComponentBindingCompensationQueue();
  const released: string[] = [];
  const failed = await compensateComponentBindings(
    [
      { bindingId: "binding-one", expectedRevision: 1 },
      { bindingId: "binding-two", expectedRevision: 2 },
    ],
    async (bindingId) => {
      released.push(bindingId);
    },
    queue,
  );
  assert.deepEqual(released, ["binding-one", "binding-two"]);
  assert.deepEqual(failed, []);
  assert.equal(queue.size, 0);
});
