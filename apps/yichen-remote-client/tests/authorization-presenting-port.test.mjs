import assert from "node:assert/strict";
import test from "node:test";
import { build } from "esbuild";
import { mkdir } from "node:fs/promises";
import { fileURLToPath, pathToFileURL } from "node:url";
import { renderToStaticMarkup } from "react-dom/server";
import { createElement } from "react";

const source = fileURLToPath(new URL("../frontend/src/", import.meta.url));
const output = fileURLToPath(new URL("../../../.validation/remote-client-authorization-20261008/frontend/", import.meta.url));
await mkdir(output, { recursive: true });
const outfile = `${output}/authorization-port.mjs`;
const built = await build({ stdin: { contents: 'export * from "./authorization-port.ts"; export { ServerAuthorizationPanel } from "../../../yichen-desktop-ui/src/components/server/server-authorization-panel.tsx";', resolveDir: source, loader: "ts" },
  bundle: true, outfile, format: "esm", platform: "node", target: "es2022", metafile: true,
  jsx: "automatic", external: ["react", "react/*", "lucide-react"], loader: { ".css": "empty" } });
const { createAuthorizationPort, ServerAuthorizationPanel } = await import(pathToFileURL(outfile));
const A = { scope_epoch: "synthetic-epoch-a", workspace_id: "a".repeat(32), source_revision: "b".repeat(32) };
const empty = () => ({ schema_version: 1, grants: [], file_rules: [] });
const snapshot = (workspace = A.workspace_id, local_owner = false) => ({ schema_version: 1, workspace_id: workspace,
  initialized: true, active: true, local_owner, groups: [{ group_id: "member", display_name: "Synthetic members",
    revision: 3, template_revision: 2, template: empty() }], members: [], permissions: [] });

test("the thin authorization port rejects native owner operations and preserves exact operation payloads", async () => {
  const calls = [], selected = { ...A };
  const port = createAuthorizationPort(selected, { async serverAuthorizationManage(selection, request) {
    calls.push({ selection, request });
    return request.kind === "operation_receipt" ? { kind: "operation_receipt", operation_id: request.operation_id, receipt: null }
      : { kind: "receipt", receipt: { operation_id: request.request.operation_id, changed: true, members: [], group: null } };
  } });
  selected.workspace_id = "c".repeat(32);
  for (const request of [
    { kind: "initialize", operation_id: "d".repeat(32), trace_id: "e".repeat(32) },
    { kind: "migration_dry_run", mappings: [] },
    { kind: "activate_migration", operation_id: "d".repeat(32), trace_id: "e".repeat(32), plan: { groups: [], members: [], legacy_member_ids: [], forum_exposure: [] } },
  ]) await assert.rejects(port.manage(request), (code) => code === "server.owner_required");
  assert.equal(calls.length, 0);
  const request = { kind: "write", request: { operation_id: "d".repeat(32), trace_id: "e".repeat(32),
    mutation: { kind: "rename_group", group_id: "member", expected_revision: 3, display_name: "Synthetic renamed" } } };
  const original = structuredClone(request);
  await port.manage(request);
  request.request.mutation.display_name = "Changed after send";
  await port.manage(original);
  await port.manage({ kind: "operation_receipt", operation_id: original.request.operation_id });
  assert.deepEqual(calls, [{ selection: A, request: original }, { selection: A, request: original },
    { selection: A, request: { kind: "operation_receipt", operation_id: original.request.operation_id } }]);
  assert.equal(port.source, "remote");
  port.dispose();
});

test("authorization snapshots cannot claim native ownership and retired source replies are discarded", async () => {
  for (const value of [snapshot("c".repeat(32)), snapshot(A.workspace_id, true)]) {
    const port = createAuthorizationPort(A, { async serverAuthorizationManage() { return { kind: "snapshot", snapshot: value }; } });
    await assert.rejects(port.manage({ kind: "snapshot" }), (code) => code === "remote.response_binding_invalid");
    port.dispose();
  }
  let finish;
  const port = createAuthorizationPort(A, { serverAuthorizationManage() { return new Promise((resolve) => { finish = resolve; }); } });
  const invalidations = [];
  port.subscribeInvalidation((reason) => invalidations.push(reason));
  const old = port.manage({ kind: "snapshot" });
  port.dispose();
  finish({ kind: "snapshot", snapshot: snapshot() });
  await assert.rejects(old, (code) => code === "remote.request_context_changed");
  await assert.rejects(port.manage({ kind: "snapshot" }), (code) => code === "remote.request_context_changed");
  assert.deepEqual(invalidations, ["scope_changed"]);
});

test("the reused panel exposes remote groups without loading desktop native composition", () => {
  const port = createAuthorizationPort(A, { async serverAuthorizationManage() { assert.fail("static presentation does not call native"); } });
  const markup = renderToStaticMarkup(createElement(ServerAuthorizationPanel, { runtime: port, initialSnapshot: snapshot() }));
  assert.match(markup, /Synthetic members/);
  assert.doesNotMatch(markup, /初始化权限|迁移预览|激活迁移/);
  for (const input of Object.keys(built.metafile.inputs)) {
    assert.doesNotMatch(input, /platform\/(server-authorization-runtime|ipc-client|remote-capability-runtime)\./);
    assert.doesNotMatch(input, /yichen-desktop\/src-tauri/);
  }
  port.dispose();
});
