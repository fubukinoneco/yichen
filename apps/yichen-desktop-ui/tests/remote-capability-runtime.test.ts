import assert from "node:assert/strict";
import test from "node:test";

import { RemoteMutationKeyLease } from "../src/platform/remote-capability-runtime.js";

test("remote mutation lease reuses ambiguous submissions and rotates on change", () => {
  const keys = ["1".repeat(32), "2".repeat(32), "3".repeat(32)];
  const lease = new RemoteMutationKeyLease(() => {
    const key = keys.shift();
    assert.ok(key);
    return key;
  });

  const first = lease.keyFor("same request");
  assert.equal(lease.keyFor("same request"), first);
  assert.notEqual(lease.keyFor("changed request"), first);
  lease.clear();
  assert.equal(lease.keyFor("changed request"), "3".repeat(32));
});
