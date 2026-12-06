import assert from "node:assert/strict";
import test from "node:test";

import { resourceActivitySelection } from "../src/components/resources/resource-activity-selection.js";

test("resource activity selection exposes one resource reference only", () => {
  assert.deepEqual(resourceActivitySelection(["resource-14"]), {
    object_type: "resource.record",
    object_id: "resource-14",
    committed_revision: null,
  });
  assert.equal(resourceActivitySelection([]), null);
  assert.equal(resourceActivitySelection(["resource-14", "resource-15"]), null);
  assert.equal(resourceActivitySelection(["file://secret.txt"]), null);
});
