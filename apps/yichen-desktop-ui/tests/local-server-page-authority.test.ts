import assert from "node:assert/strict";
import test from "node:test";

import type { WorkspacePageDeclaration } from "../../../.tmp/yichen-contracts/index.js";
import {
  acceptLocalServerPage,
  beginLocalServerPageRead,
  createLocalServerPageAuthorityState,
  failLocalServerPageRead,
} from "../src/platform/local-server-page-authority.js";

test("pixel room uses personal storage only after the first explicit null page", () => {
  const state = acceptLocalServerPage(
    createLocalServerPageAuthorityState("loading"),
    null,
  );
  assert.deepEqual(state, {
    phase: "ready",
    authority: "absent",
    page: null,
    stale: false,
  });
});

test("conversation keeps a confirmed hosted page when a later read returns null", () => {
  const hosted = acceptLocalServerPage(
    createLocalServerPageAuthorityState(),
    serverPage(),
  );
  const retained = acceptLocalServerPage(hosted, null);
  assert.equal(retained.authority, "hosted");
  assert.equal(retained.page, hosted.page);
  assert.equal(retained.phase, "failed");
  assert.equal(retained.stale, true);
});

test("forum polling preserves hosted authority across loading and failure", () => {
  const hosted = acceptLocalServerPage(
    createLocalServerPageAuthorityState(),
    serverPage(),
  );
  assert.equal(beginLocalServerPageRead(hosted), hosted);
  const retained = failLocalServerPageRead(hosted);
  assert.equal(retained.authority, "hosted");
  assert.equal(retained.page, hosted.page);
  assert.equal(retained.phase, "failed");
  assert.equal(retained.stale, true);
});

function serverPage(): WorkspacePageDeclaration {
  return {
    schema_version: 1,
    workspace_id: "hosted-workspace",
    display_name: "Hosted workspace",
    kind: "server",
    fixed_modules: [],
    components: [],
    missing_components: [],
  };
}
