import assert from "node:assert/strict";
import test from "node:test";
import { build } from "esbuild";
import { fileURLToPath } from "node:url";
import { resolve } from "node:path";

const directory = fileURLToPath(new URL("../frontend/src/component-tools/", import.meta.url));
const built = await build({ stdin: {
  contents: ["dispatcher", "support", "user-data-runtime", "annotation-runtime", "workbench-runtime", "staged-file-runtime"]
    .map((name, index) => `export * as m${index} from './${name}.ts';`).join("\n"),
  resolveDir: directory, loader: "ts",
}, bundle: true, write: false, format: "esm", platform: "node", target: "es2022", metafile: true });
let sequence = 0;
async function fixture(providers = {}, supportedToolIds = []) {
  const modules = await import(`data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}#${++sequence}`);
  const scope = { componentId: "yichen.reader", instanceId: "synthetic-instance" };
  const support = modules.m1.consumeComponentToolSupport({ supportedToolIds });
  const port = modules.m0.bindComponentToolProviders({ scope, providers, assertSupported: support.assertSupported });
  return { modules, scope, port };
}

test("tool facade graph is pure and missing providers or unsupported operations never dispatch", async () => {
  const normalizeInput = (input) => input === "<stdin>" ? input : resolve(input);
  const expectedInputs = [
    "dispatcher.ts", "support.ts", "user-data-runtime.ts", "annotation-runtime.ts",
    "workbench-runtime.ts", "staged-file-runtime.ts",
  ].map((name) => resolve(directory, name));
  expectedInputs.push(fileURLToPath(new URL("../../yichen-desktop-ui/src/tools/document-reader/selected-source.ts", import.meta.url)), "<stdin>");
  assert.deepEqual(Object.keys(built.metafile.inputs).map(normalizeInput).sort(), expectedInputs.map(normalizeInput).sort());
  const { modules, scope } = await fixture({}, ["yichen.component_user_data.read"]);
  assert.throws(() => modules.m2.componentUserDataRuntime.read(scope, "notes.json"), /tool_unsupported/);
  assert.throws(() => modules.m2.componentUserDataRuntime.delete(scope, "notes.json"), /tool_unsupported/);
  assert.throws(() => modules.m5.selectSystemFiles({}), /tool_scope_required/);
  assert.throws(() => modules.m5.registerDroppedSystemFiles({}, ["synthetic-owner-path"]), /tool_scope_required/);
});

test("bound callbacks and scope cannot retarget; retirement discards a late success without cancelling work", async () => {
  let resolve;
  let calls = 0;
  const providers = { userData: { read: async (scope) => {
    calls += 1;
    assert.equal(scope.instanceId, "synthetic-instance");
    return new Promise(done => { resolve = done; });
  } } };
  const { modules, scope, port } = await fixture(providers, ["yichen.component_user_data.read"]);
  providers.userData.read = () => { throw new Error("retargeted"); };
  const pending = modules.m2.componentUserDataRuntime.read(scope, "notes.json");
  assert.throws(() => modules.m2.componentUserDataRuntime.read({ ...scope, instanceId: "owner-normal" }, "notes.json"), /tool_scope_invalid/);
  assert.throws(() => modules.m0.bindComponentToolProviders({}), /already_bound/);
  const rejected = assert.rejects(pending, /tool_port_retired/);
  port.retire();
  resolve(new Uint8Array([1]));
  await rejected;
  assert.equal(calls, 1);
});

test("annotation handles capture real object hashes and never list before a document exists", async () => {
  const seen = [];
  const { modules, scope } = await fixture({ annotations: { createStore: captured => ({
    durability: "persistent",
    list: async () => { seen.push(captured.object.sha256); return { records: [], next_cursor: null }; },
  }) } }, ["yichen.annotation_store.list"]);
  const unbound = modules.m3.createAnnotationStore(scope);
  assert.equal(unbound.objectScopeRequired, true);
  assert.throws(() => unbound.list(), /object_not_ready/);
  assert.equal(seen.length, 0);
  assert.throws(() => modules.m3.createAnnotationStore({ ...scope, object: { kind: "reader_document_sha256", sha256: "local" } }), /object_invalid/);
  const object = { kind: "reader_document_sha256", sha256: "a".repeat(64) };
  const first = modules.m3.createAnnotationStore({ ...scope, object });
  object.sha256 = "b".repeat(64);
  const second = modules.m3.createAnnotationStore({ ...scope, object });
  await first.list(); await second.list(); await first.list();
  assert.deepEqual(seen, ["a".repeat(64), "b".repeat(64), "a".repeat(64)]);
});

test("Workbench preserves original requests and list cursor while applying the approved bounded default", async () => {
  const seen = [];
  const result = { schema_version: "2.0", operation: "llm.task.list.result", tasks: [], next_cursor: null, admissions: [] };
  const { modules, scope } = await fixture({ workbench: {
    taskSubmit: async (_scope, request) => { seen.push(request); return { admitted: true }; },
    taskList: async (_scope, request) => { seen.push(request); return result; },
  } }, ["yichen.workbench.task_submit", "yichen.workbench.task_list"]);
  const request = { caller_idempotency_key: "original-key", goal: "synthetic", acceptance_contract: {} };
  await modules.m4.componentLlmWorkbenchRuntime.taskSubmit(scope, request);
  assert.strictEqual(seen[0], request);
  assert.strictEqual(await modules.m4.componentLlmWorkbenchRuntime.taskList(scope, { cursor: "original-cursor" }), result);
  assert.deepEqual(seen[1], { cursor: "original-cursor", limit: 25 });
});

test("canonical staged byte source rechecks the same retired port on every range", async () => {
  let reads = 0;
  const { modules, scope, port } = await fixture({ stagedFiles: {
    createComponentSystemFileByteSource: () => ({ sizeBytes: 1, maxRangeBytes: 1, readRange: async () => { reads += 1; return new Uint8Array([7]); } }),
  } }, ["yichen.system_file_picker.read"]);
  const source = modules.m5.createComponentSystemFileByteSource("opaque-stage-ref", 1, { component_id: scope.componentId, instance_id: scope.instanceId });
  assert.deepEqual(await source.readRange(0, 1), new Uint8Array([7]));
  port.retire();
  assert.throws(() => source.readRange(0, 1), /tool_port_retired/);
  assert.equal(reads, 1);
});
