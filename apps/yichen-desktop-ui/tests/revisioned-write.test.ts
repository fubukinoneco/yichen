import assert from "node:assert/strict";
import test from "node:test";

import {
  evaluateRevisionedWrite,
  executeRevisionedWrite,
} from "../src/core/revisioned-write.js";

const precondition = {
  target_type: "journal.entry",
  target_id: "entry-01",
  expected_revision: 4,
} as const;

test("page and AI writes pass the identical precondition to one use case", async () => {
  for (const origin of ["page", "ai"] as const) {
    let received: typeof precondition | null = null;
    const result = await executeRevisionedWrite({
      origin,
      precondition,
      activeEdit: null,
      knownCurrentRevision: 4,
      execute: async (value) => {
        received = value as typeof precondition;
        return "saved";
      },
    });

    assert.equal(result.status, "succeeded");
    assert.deepEqual(received, precondition);
  }
});

test("AI write stops before execution when the same object has a draft", async () => {
  let executed = false;
  const result = await executeRevisionedWrite({
    origin: "ai",
    precondition,
    activeEdit: {
      targetType: "journal.entry",
      targetId: "entry-01",
      baseRevision: 4,
      hasUnsavedChanges: true,
    },
    knownCurrentRevision: 4,
    execute: async () => {
      executed = true;
      return "saved";
    },
  });

  assert.equal(executed, false);
  assert.equal(result.status, "conflict");
  if (result.status === "conflict") {
    assert.equal(result.conflict.kind, "unsaved_changes");
    assert.deepEqual(result.conflict.resolutions, [
      "save",
      "discard",
      "refresh",
      "cancel",
    ]);
  }
});

test("stale revisions stop both write origins before the backend call", () => {
  for (const origin of ["page", "ai"] as const) {
    const decision = evaluateRevisionedWrite({
      origin,
      precondition,
      activeEdit: null,
      knownCurrentRevision: 5,
    });
    assert.equal(decision.status, "conflict");
    if (decision.status === "conflict") {
      assert.equal(decision.conflict.kind, "revision_changed");
      assert.equal(decision.conflict.current_revision, 5);
    }
  }
});

test("page save may commit its own draft when the base revision is current", () => {
  const decision = evaluateRevisionedWrite({
    origin: "page",
    precondition,
    activeEdit: {
      targetType: "journal.entry",
      targetId: "entry-01",
      baseRevision: 4,
      hasUnsavedChanges: true,
    },
    knownCurrentRevision: 4,
  });

  assert.equal(decision.status, "allowed");
});
