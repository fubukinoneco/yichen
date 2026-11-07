import assert from "node:assert/strict";
import test from "node:test";

import { WorkspaceProjectionRefreshGuard } from "../src/platform/workspace-projection-refresh-guard.js";

test("workspace projection refresh is latest-wins within one workspace", () => {
  const guard = new WorkspaceProjectionRefreshGuard();
  const older = guard.begin("workspace-a");
  const newer = guard.begin("workspace-a");
  assert.equal(guard.isCurrent(older), false);
  assert.equal(guard.isCurrent(newer), true);
});

test("workspace switch ABA invalidates an old projection ticket", () => {
  const guard = new WorkspaceProjectionRefreshGuard();
  const oldA = guard.begin("workspace-a");
  guard.invalidateAll();
  guard.begin("workspace-b");
  guard.invalidateAll();
  const newA = guard.begin("workspace-a");
  assert.equal(guard.isCurrent(oldA), false);
  assert.equal(guard.isCurrent(newA), true);
});

test("identity changes invalidate every pending projection", () => {
  const guard = new WorkspaceProjectionRefreshGuard();
  const oldIdentity = guard.begin("shared-workspace");
  guard.invalidateAll();
  assert.equal(guard.isCurrent(oldIdentity), false);
});
