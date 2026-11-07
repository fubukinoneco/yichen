import assert from "node:assert/strict";
import test, { after } from "node:test";
import { build, stop } from "esbuild";
import { fileURLToPath } from "node:url";

const directory = fileURLToPath(new URL("../frontend/src/", import.meta.url));
after(() => stop());
const built = await build({ stdin: {
  contents: ["component-author-port", "component-tool-native-provider", "component-tools/dispatcher",
    "component-tools/user-data-runtime", "component-tools/annotation-runtime", "component-tools/workbench-runtime",
    "component-tools/staged-file-runtime"].map((name, index) => `export * as m${index} from './${name}.ts';`).join("\n"),
  resolveDir: directory, loader: "ts",
}, bundle: true, write: false, format: "esm", platform: "node", target: "es2022", metafile: true });
let sequence = 0;
const bootstrap = Object.freeze({ componentId: "yichen.reader", instanceId: "captured-instance",
  workspaceId: "captured-workspace", rendererId: "yichen.reader.main", viewportStyleId: "yichen.reader.default", portId: "captured-port" });
const scope = Object.freeze({ componentId: bootstrap.componentId, instanceId: bootstrap.instanceId });
const support = supported_tool_ids => ({ contract_version: 1, component_id: scope.componentId, ready: true,
  supported_tool_ids, missing_feature_slices: [] });
const load = async source => import(`data:text/javascript;base64,${Buffer.from(source).toString("base64")}#${++sequence}`);
async function fixture(ids = []) {
  const modules = await load(built.outputFiles[0].text);
  const sent = [];
  const port = modules.m0.createComponentAuthorPort(bootstrap, body => sent.push(JSON.parse(body)));
  const dispatcher = modules.m1.bindComponentNativeToolProviders(scope, port.nativeTools, port.isCurrent, support(ids));
  const reply = (index, value) => port.receive({ request_id: sent[index].request_id, ok: true, value });
  return { modules, sent, port, dispatcher, reply };
}

test("the real finite consumer graph has no Desktop backend or ambient Tauri entry", () => {
  const inputs = Object.keys(built.metafile.inputs);
  assert.equal(inputs.some(path => /ipc-client|@tauri-apps|platform\/component-user-data-runtime|platform\/component-llm-workbench-runtime/u.test(path)), false);
  assert.equal(inputs.some(path => path.endsWith("component-native-file-provider.ts")), true);
});

test("original user-data facade consumes captured finite raw callbacks and never sends JS identity", async () => {
  const { modules, sent, port, reply } = await fixture(["yichen.component_user_data.list", "yichen.component_user_data.read",
    "yichen.component_user_data.atomic_replace", "yichen.component_user_data.delete"]);
  let nextReply = 0;
  const respond = async (method, value) => {
    assert.equal(sent[nextReply].method, method);
    reply(nextReply++, value);
    await new Promise(resolve => setImmediate(resolve));
  };
  const resultRef = "c".repeat(64);
  const prepared = "b".repeat(64);
  const digest = "a".repeat(64);
  const reference = (kind, size) => ({ result_ref: resultRef, kind, size_bytes: size,
    sha256: digest, prepared_fingerprint: prepared });
  const resultChunk = bytes => ({ result_ref: resultRef, offset: 0, next_offset: bytes.length,
    size_bytes: bytes.length, sha256: digest, prepared_fingerprint: prepared, bytes });
  const entries = [{ name: "notes.json", kind: "file", size_bytes: 2 }];
  const listBytes = [...new TextEncoder().encode(JSON.stringify({ entries }))];
  const listing = modules.m3.componentUserDataRuntime.list(scope, "");
  assert.equal(sent[0].args.relative_path, "");
  assert.match(sent[0].args.call_id, /^[A-Za-z0-9_-]{1,96}$/u);
  await respond("userDataBulkList", reference("list_json", listBytes.length));
  await respond("userDataResultRead", resultChunk(listBytes));
  await respond("userDataResultRelease", null);
  assert.deepEqual(await listing, entries);
  const reading = modules.m3.componentUserDataRuntime.read(scope, "notes.json");
  await respond("userDataBulkRead", reference("file_bytes", 2));
  await respond("userDataResultRead", resultChunk([1, 2]));
  await respond("userDataResultRelease", null);
  assert.deepEqual(await reading, new Uint8Array([1, 2]));
  const writing = modules.m3.componentUserDataRuntime.atomicReplace(scope, "notes.json", [3]);
  assert.equal(sent[nextReply].args.size_bytes, 1);
  const stageRef = "d".repeat(64);
  await respond("userDataReplaceBegin", { stage_ref: stageRef, next_offset: 0 });
  assert.deepEqual(sent[nextReply].args.bytes, [3]);
  await respond("userDataReplaceChunk", { next_offset: 1 });
  await respond("userDataReplaceSeal", { stage_ref: stageRef, size_bytes: 1, sha256: digest, prepared_fingerprint: prepared });
  await respond("userDataReplaceSealed", { applied: true });
  await writing;
  const removing = modules.m3.componentUserDataRuntime.delete(scope, "notes.json");
  await respond("userDataDelete", { applied: true }); await removing;
  assert.throws(() => modules.m3.componentUserDataRuntime.read({ ...scope, instanceId: "owner-normal" }, "notes.json"), /scope_invalid/u);
  assert.equal(sent.length, 11);
  assert.equal(sent.some(message => /member_id|device_id|actor|component_id|instance_id|session_id|idempotency_key/u.test(JSON.stringify(message.args))), false);
  port.dispose();
});

test("annotation handles carry the actual object hash and original CAS DTO with no retarget", async () => {
  const { modules, sent, port, reply } = await fixture(["yichen.annotation_store.list", "yichen.annotation_store.upsert", "yichen.annotation_store.delete"]);
  const object = { kind: "reader_document_sha256", sha256: "a".repeat(64) };
  const store = modules.m4.createAnnotationStore({ ...scope, object });
  object.sha256 = "b".repeat(64);
  const page = store.list({ cursor: "12", limit: 2, includeDeleted: true });
  assert.deepEqual(sent[0], { request_id: "r1", method: "annotationList", args: {
    object: { kind: "reader_document_sha256", sha256: "a".repeat(64) }, input: { cursor: "12", limit: 2, include_deleted: true },
  } });
  reply(0, { records: [], next_cursor: null }); await page;
  const update = store.upsert({ mutationId: "original-mutation", expectedRevision: 0, recordId: "record-1",
    recordType: "note", anchor: { version: 1, kind: "page", index: 0 }, body: "synthetic" });
  assert.equal(sent[1].method, "annotationUpsert");
  assert.deepEqual(sent[1].args.input, { mutation_id: "original-mutation", expected_revision: 0, record_id: "record-1",
    record_type: "note", anchor: { version: 1, kind: "page", index: 0 }, body: "synthetic" });
  reply(1, { record_id: "record-1", revision: 1 }); await update;
  const remove = store.deleteRecord({ mutationId: "delete-mutation", expectedRevision: 1, recordId: "record-1" });
  assert.deepEqual(sent[2].args.input, { mutation_id: "delete-mutation", expected_revision: 1, record_id: "record-1" });
  reply(2, { record_id: "record-1", revision: 2 }); await remove;
  port.dispose();
});

test("six Workbench DTOs remain unchanged, list recovery facts survive, and pending never resubmits", async () => {
  const { modules, sent, port, reply } = await fixture(["yichen.workbench.task_submit", "yichen.workbench.task_get",
    "yichen.workbench.task_list", "yichen.workbench.task_cancel", "yichen.workbench.task_terminal_report_pull", "yichen.workbench.task_terminal_report_ack"]);
  const request = { caller_idempotency_key: "business-key", goal: "synthetic", acceptance_contract: { summary: "done", criteria: ["done"] },
    asset_bindings: [], business_input: { target_ref: "opaque-target" } };
  const pending = modules.m5.componentLlmWorkbenchRuntime.taskSubmit(scope, request);
  const rejected = assert.rejects(pending, /remote\.operation_pending/u);
  assert.deepEqual(sent[0], { request_id: "r1", method: "taskSubmit", args: request });
  port.receive({ request_id: "r1", ok: false, error: "remote.operation_pending" });
  await rejected;
  assert.equal(sent.length, 1);
  const listing = modules.m5.componentLlmWorkbenchRuntime.taskList(scope, { cursor: "original-cursor" });
  const listResult = { schema_version: "2.0", operation: "llm.task.list.result", tasks: [], next_cursor: null,
    admissions: [{ caller_idempotency_key: "business-key", state: "unknown" }], source_incomplete: true };
  assert.deepEqual(sent[1].args, { cursor: "original-cursor", limit: 25 });
  reply(1, listResult); assert.strictEqual(await listing, listResult);
  const operations = [
    ["taskGet", "taskGet", { execution_ref: "original-task" }],
    ["taskCancel", "taskCancel", { caller_idempotency_key: "cancel-key", execution_ref: "original-task", reason: "requested" }],
    ["terminalReportPull", "taskTerminalReportPull", { execution_ref: "original-task", limit: 2 }],
    ["terminalReportAck", "taskTerminalReportAck", { caller_idempotency_key: "ack-key", report_ref: "original-report", disposition: "accepted" }],
  ];
  for (const [facade, method, args] of operations) {
    const task = modules.m5.componentLlmWorkbenchRuntime[facade](scope, args);
    const index = sent.length - 1;
    assert.equal(sent[index].method, method); assert.deepEqual(sent[index].args, args);
    const result = { preserved: method }; reply(index, result); assert.strictEqual(await task, result);
  }
  port.dispose();
});

test("local staged reads use only fileRead; Host asset preparation exists only in the actual support intersection", async () => {
  const { modules, sent, port, dispatcher, reply } = await fixture(["yichen.system_file_picker.read"]);
  assert.equal(dispatcher.providers.stagedFiles.prepareComponentSystemFileAssetReference, undefined);
  const reading = modules.m6.readComponentSystemFile("opaque-reference", { component_id: scope.componentId, instance_id: scope.instanceId });
  assert.deepEqual(sent[0], { request_id: "r1", method: "fileRead", args: { reference: "opaque-reference", offset: 0, max_bytes: 1_048_576 } });
  reply(0, { reference_id: "opaque-reference", offset: 0, bytes: [7], end_of_file: true });
  assert.deepEqual(await reading, new Uint8Array([7]));
  assert.throws(() => modules.m6.prepareComponentSystemFileAssetReference("asset", "opaque-reference",
    { component_id: scope.componentId, instance_id: scope.instanceId }), /tool_unsupported/u);
  assert.equal(sent.length, 1);
  port.dispose();
});

test("picker uses the original strict request wrapper and Save As sends bounded chunks before one finish", async () => {
  const { modules, sent, port, reply } = await fixture(["yichen.system_file_picker.select", "yichen.system_file_picker.save_destination"]);
  const fileScope = { component_id: scope.componentId, instance_id: scope.instanceId };
  const request = { request_id: "picker-1", mode: "files", multiple: false, title: null, filters: [], purpose: "yichen.reader.import" };
  const picking = modules.m6.selectComponentSystemFiles(request, fileScope);
  assert.deepEqual(sent[0], { request_id: "r1", method: "fileSelect", args: { request } });
  reply(0, { request_id: "picker-1", status: "selected", selection_id: "selected-1", items: [
    { item_ref: "opaque-reference", display_name: "synthetic.txt", kind: "file", size_bytes: 1 },
  ], expires_at_unix_ms: Date.now() + 60_000 });
  assert.equal((await picking).items[0].item_ref, "opaque-reference");
  const bytes = new Array(32_769).fill(255);
  const saving = modules.m6.saveComponentSystemFile({ suggested_name: "synthetic.txt", format: "txt", mime_type: "text/plain", bytes }, fileScope);
  assert.deepEqual(sent[1], { request_id: "r2", method: "fileSaveBegin", args: {
    suggested_name: "synthetic.txt", format: "txt", mime_type: "text/plain", size_bytes: bytes.length,
  } });
  reply(1, { save_id: "original-save", result: null });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(sent[2].method, "fileSaveChunk");
  assert.equal(sent[2].args.offset, 0); assert.equal(sent[2].args.bytes.length, 32_768);
  assert.ok(new TextEncoder().encode(JSON.stringify(sent[2])).length < 262_144);
  reply(2, null); await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(sent[3].args, { save_id: "original-save", offset: 32_768, bytes: [255] });
  reply(3, null); await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(sent[4], { request_id: "r5", method: "fileSaveFinish", args: { save_id: "original-save" } });
  const result = { status: "saved", display_name: "synthetic.txt", size_bytes: bytes.length, failure: null, message_key: "system_file_picker.save_file.saved" };
  reply(4, result); assert.strictEqual(await saving, result);
  assert.equal(sent.length, 5);
  port.dispose();
});

test("provider callbacks are snapshotted; missing ports, unsupported tools and retired late successes do not dispatch", async () => {
  const modules = await load(built.outputFiles[0].text);
  let resolve;
  let active = true;
  let calls = 0;
  const native = { support: async () => support([]), userDataRead: () => {
    calls += 1; return new Promise(done => { resolve = done; });
  } };
  const dispatcher = modules.m1.bindComponentNativeToolProviders(scope, native, () => active, support(["yichen.component_user_data.read"]));
  native.userDataRead = () => { throw new Error("retargeted"); };
  const pending = modules.m3.componentUserDataRuntime.read(scope, "notes.json");
  const rejected = assert.rejects(pending, /tool_port_retired/u);
  active = false; dispatcher.retire(); resolve({ bytes: [1] }); await rejected;
  assert.equal(calls, 1);
  assert.throws(() => modules.m3.componentUserDataRuntime.delete(scope, "notes.json"), /tool_port_retired/u);
  const unavailable = await load(built.outputFiles[0].text);
  assert.throws(() => unavailable.m1.bindComponentNativeToolProviders(scope, native, () => true, { ...support([]), ready: false }), /tool_unsupported/u);
  assert.throws(() => unavailable.m1.bindComponentNativeToolProviders(scope, native, () => true, { ...support([]), component_id: "yichen.owner" }), /tool_unsupported/u);
});

test("only local fingerprint gets the ten-minute deadline; a mutation UI timeout neither retries nor frees physical slots", async context => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const modules = await load(built.outputFiles[0].text);
  const sent = [];
  const port = modules.m0.createComponentAuthorPort(bootstrap, body => sent.push(JSON.parse(body)));
  const fingerprint = port.nativeMedia.fingerprint({ component_id: scope.componentId, instance_id: scope.instanceId, source_id: "opaque-source" });
  const fingerprintFailure = assert.rejects(fingerprint, /request_timeout/u);
  const mutation = port.nativeTools.userDataDelete({ relative_path: "notes.json" });
  const mutationFailure = assert.rejects(mutation, /mutation_outcome_unknown/u);
  context.mock.timers.tick(30_000); await mutationFailure;
  assert.equal(sent.length, 2);
  context.mock.timers.tick(570_000);
  assert.equal(sent.length, 2);
  context.mock.timers.tick(1_000); await fingerprintFailure;
  const extra = Array.from({ length: 6 }, () => port.nativeTools.support());
  const extraFailures = extra.map(value => assert.rejects(value, /port_retired/u));
  await assert.rejects(port.nativeTools.support(), /control_busy/u);
  port.dispose(); await Promise.all(extraFailures);
  assert.equal(sent.length, 8);
});

const buildEntry = () => build({ stdin: {
  contents: `export * from './component-author-entry.tsx';\nexport * from './component-tools/user-data-runtime.ts';\nexport * from '../../../yichen-desktop-ui/src/components/component-standard-tool-media-source-provider.ts';\nexport * from '../../../yichen-desktop-ui/src/components/component-standard-tool-authority.ts';`,
  resolveDir: directory, loader: "ts",
}, bundle: true, write: false, format: "esm", platform: "node", target: "es2022", jsx: "automatic", plugins: [{
  name: "synthetic-render-surface",
  setup(plugin) {
    plugin.onResolve({ filter: /^(react|react-dom\/client|react\/jsx-runtime)$/ }, args => ({ path: args.path, namespace: "render-fixture" }));
    plugin.onResolve({ filter: /yichen-diagnostics\.js$/ }, () => ({ path: "diagnostics", namespace: "render-fixture" }));
    plugin.onLoad({ filter: /.*/, namespace: "render-fixture" }, args => ({ contents: args.path === "react"
      ? `export class Component {} export function createElement(type,props){return {type,props};}`
      : args.path === "react-dom/client" ? `export function createRoot(){return {render(value){globalThis.__componentConsumerRendered=value;}};}`
        : args.path === "react/jsx-runtime" ? `export function jsx(type,props){return {type,props};} export const jsxs=jsx;`
          : `export async function recordYichenDiagnostic(){} export async function recordYichenDiagnosticWithoutNotification(){} export function notifyYichenDiagnostic(){} export function diagnosticTraceId(){return undefined;}` }));
  },
}] });

test("the actual author entry waits for Host support, binds real tool/media providers before loader consumption, and retires only presentation", async () => {
  const entry = await buildEntry();
  const modules = await load(entry.outputFiles[0].text);
  const sent = [];
  const handlers = [];
  const element = { style: {}, textContent: "" };
  const previous = { window: globalThis.window, document: globalThis.document, rendered: globalThis.__componentConsumerRendered };
  globalThis.window = { __YICHEN_COMPONENT_BOOTSTRAP__: bootstrap, ipc: { postMessage: body => sent.push(JSON.parse(body)) },
    addEventListener: (_event, listener) => handlers.push(listener) };
  globalThis.document = { documentElement: { style: {} }, body: { style: {} }, getElementById: () => element };
  let loaded = 0;
  let reading;
  let mounting;
  try {
    mounting = modules.mountComponentAuthorRenderer({ componentId: scope.componentId, rendererId: bootstrap.rendererId, styleScope: "reader",
      toolRequirements: [{ packageId: "yichen.component_user_data", featureSlices: ["user_data.read"] }] }, async () => {
      loaded += 1;
      reading = modules.componentUserDataRuntime.read(scope, "notes.json");
      void reading.catch(() => {});
      return { default: () => null };
    });
    assert.equal(loaded, 0);
    assert.deepEqual(sent[0], { request_id: "r1", method: "toolSupport", args: {} });
    globalThis.window.__YICHEN_COMPONENT_REPLY__({ request_id: "r1", ok: true, value: support(["yichen.component_user_data.read"]) });
    await mounting;
    assert.equal(loaded, 1);
    assert.equal(sent[1].method, "userDataBulkRead");
    const runtime = globalThis.__componentConsumerRendered.props.children.props.runtime;
    assert.deepEqual(modules.requireComponentStandardToolAuthorization(runtime, "yichen.component_user_data", ["user_data.read"]).featureSlices,
      ["user_data.read"]);
    assert.equal(typeof modules.componentMediaSourceProvider(runtime)?.openReference, "function");
    const rejected = assert.rejects(reading, /port_retired/u);
    for (const handler of handlers) handler();
    await rejected;
    assert.throws(() => modules.componentUserDataRuntime.read(scope, "notes.json"), /tool_port_retired/u);
    assert.deepEqual(sent.map(message => message.method), ["toolSupport", "userDataBulkRead"]);
  } finally {
    for (const handler of handlers) handler();
    await Promise.allSettled([reading, mounting].filter(value => value !== undefined));
    globalThis.window = previous.window; globalThis.document = previous.document;
    globalThis.__componentConsumerRendered = previous.rendered;
  }
});
