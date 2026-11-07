import assert from "node:assert/strict";
import test from "node:test";

import { personalBeichenWorkspaceId } from "../src/app/beichen-workspace-policy.js";

test("personal Beichen history is bound only to the local personal workspace", () => {
  assert.equal(
    personalBeichenWorkspaceId(
      { kind: "local_personal", workspace_id: "local-workspace" },
      true,
    ),
    "local-workspace",
  );
  assert.equal(
    personalBeichenWorkspaceId(
      { kind: "server", workspace_id: "server-workspace" },
      true,
    ),
    null,
  );
  assert.equal(
    personalBeichenWorkspaceId(
      { kind: "trusted_device", workspace_id: "device-workspace" },
      true,
    ),
    null,
  );
  assert.equal(
    personalBeichenWorkspaceId(
      { kind: "local_personal", workspace_id: "local-workspace" },
      false,
    ),
    null,
  );
});
