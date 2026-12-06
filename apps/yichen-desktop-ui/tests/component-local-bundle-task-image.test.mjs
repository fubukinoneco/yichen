import assert from "node:assert/strict";
import test, { after } from "node:test";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { build, stop } from "esbuild";
import { assertComponentRealmInputs, componentRealmToolAliases } from "../../../tools/frontend/build-component-author-assets.mjs";

after(() => stop());
const require = createRequire(import.meta.url);
const source = fileURLToPath(new URL("../src/", import.meta.url));
const compile = contents => ({ stdin: { contents, resolveDir: source, loader: "ts" },
  bundle: true, write: false, platform: "node", format: "cjs", target: "es2022", metafile: true });
const load = result => { const module = { exports: {} }; new Function("require", "module", "exports", result.outputFiles[0].text)(require, module, module.exports); return module.exports; };
const mainBuild = await build({ ...compile([
  "export { createLocalComponentStandardTaskImageHost } from './components/component-local-bundle-standard-task-image-host.ts';",
  "export { bindComponentStandardToolRequirements } from './components/component-standard-tool-authority.ts';",
  "export { setImageNative } from './platform/ipc-client.ts';",
].join("\n")), plugins: [{ name: "fixed-image-native-only", setup(builder) {
  builder.onResolve({ filter: /ipc-client\.(?:js|ts)$/ }, () => ({ path: "image-native", namespace: "image-native" }));
  builder.onLoad({ filter: /.*/, namespace: "image-native" }, () => ({ contents: "let native; export const setImageNative = fn => { native = fn; }; export const invokeDesktopCommand = (...args) => native(...args);", loader: "js" }));
} }] });
const rawBuild = await build({ ...compile([
  "export { requireComponentTaskImageReader } from './components/component-standard-tools/task-image.ts';",
  "export { bindLocalComponentTaskImage } from './platform/component-task-image-runtime.ts';",
  "export { bindComponentStandardToolRequirements } from './components/component-standard-tool-authority.ts';",
  "export { createComponentAuthorRpc } from './components/component-author-rpc.ts';",
].join("\n")), plugins: [componentRealmToolAliases()] });
const main = load(mainBuild);
const scope = { componentId: "yichen.research_reader", instanceId: "image-fixture" };
const request = { execution_ref: `task:${"a".repeat(64)}`, artifact_ref: `artifact:${"b".repeat(64)}` };
const runtime = (context, slices = ["llm.task.terminal_report.pull"]) => {
  const value = Object.freeze({ ...scope });
  context.bindComponentStandardToolRequirements(value, value.componentId, slices.length ? [{ packageId: "yichen.workbench", featureSlices: [...slices].sort() }] : []); return value;
};
const digest = async bytes => Buffer.from(await crypto.subtle.digest("SHA-256", bytes)).toString("hex");
const metadata = async bytes => ({ ...request, report_ref: `terminal-report:${"c".repeat(64)}`, sha256: await digest(bytes), media_type: "image/png", size_bytes: bytes.length });
const connect = (raw, host) => {
  const messages = [];
  const rpc = raw.createComponentAuthorRpc(message => {
    const body = JSON.parse(message); messages.push(body);
    void host.dispatch(body.method, body.args).then(value => rpc.receive(JSON.parse(JSON.stringify({ request_id: body.request_id, ok: true, value }))),
      error => rpc.receive({ request_id: body.request_id, ok: false,
        error: typeof error.code === "string" && /^[a-zA-Z0-9_.-]{1,160}$/u.test(error.code) ? error.code : "component.local_bundle.host_operation_failed" }));
  }, { maximumBytes: 262144, maximumPending: 8, timeout: () => undefined, timeoutCode: () => "timeout",
    busyCode: "busy", retiredCode: "retired", unavailableCode: "unavailable", oversizedCode: "oversized" });
  raw.bindLocalComponentTaskImage(scope, rpc);
  return { rpc, messages };
};

test("the image helper alias is native-free and cannot run on an unbound or remote component", async () => {
  assertComponentRealmInputs(rawBuild.metafile);
  assert.ok(Object.keys(rawBuild.metafile.inputs).some(value => value.endsWith("component-local-bundle-task-image.ts")));
  const raw = load(rawBuild), read = raw.requireComponentTaskImageReader(runtime(raw));
  await assert.rejects(read(request), /local_host_required/);
});

test("one fixed native read supplies all 32KiB raw chunks without rereading the artifact store", { timeout: 10000 }, async () => {
  const raw = load(rawBuild), bytes = new Uint8Array(100003).map((_, index) => index % 256), meta = await metadata(bytes);
  let calls = 0;
  main.setImageNative(async (...args) => {
    calls++; assert.deepEqual(args, ["component_llm_workbench_delivered_image_read", "component.llm_workbench.delivered_image.read",
      { contract_version: 2, component_id: scope.componentId, instance_id: scope.instanceId, request }]);
    return { ...meta, data_base64: Buffer.from(bytes).toString("base64") };
  });
  const host = main.createLocalComponentStandardTaskImageHost({ runtime: runtime(main), isCurrent: () => true });
  const link = connect(raw, host), result = await raw.requireComponentTaskImageReader(runtime(raw))(request);
  assert.deepEqual(result.bytes, bytes); assert.equal(calls, 1);
  const reads = link.messages.filter(value => value.method === "taskImageRead");
  assert.equal(reads.length, Math.ceil(bytes.length / 32768));
  assert.equal(link.messages.filter(value => value.method === "taskImageImport").length, 1);
  assert.equal(link.messages.filter(value => value.method === "taskImageRelease").length, 1);
  assert.ok(link.messages.every(value => JSON.stringify(value).length < 262144));
  await host.retire(); link.rpc.dispose();
});

test("missing grants, arbitrary fields, wrong refs and oversized PNGs fail without a generic native fallback", async () => {
  let calls = 0;
  main.setImageNative(async () => { calls++; return { error_code: "component_image.image_too_large" }; });
  const denied = main.createLocalComponentStandardTaskImageHost({ runtime: runtime(main, ["llm.task.get"]), isCurrent: () => true });
  await assert.rejects(denied.dispatch("taskImageImport", request), /not_authorized/); assert.equal(calls, 0);
  const host = main.createLocalComponentStandardTaskImageHost({ runtime: runtime(main), isCurrent: () => true });
  for (const input of [{ ...request, path: "C:/private.png" }, { ...request, artifact_ref: "https://example.test/image.png" },
    { ...request, execution_ref: "../another-task" }]) await assert.rejects(host.dispatch("taskImageImport", input));
  assert.equal(calls, 0);
  await assert.rejects(host.dispatch("taskImageImport", request), /image_too_large/); assert.equal(calls, 1);
  await assert.rejects(host.dispatch("taskImageInvoke", { command: "read_file" }));
  await host.retire();
});

test("retirement discards a late read and closes all published byte references", async () => {
  let release;
  const bytes = Uint8Array.from([1, 2, 3]), meta = await metadata(bytes);
  main.setImageNative(async () => { await new Promise(resolve => { release = resolve; }); return { ...meta, data_base64: Buffer.from(bytes).toString("base64") }; });
  const host = main.createLocalComponentStandardTaskImageHost({ runtime: runtime(main), isCurrent: () => true });
  const pending = host.dispatch("taskImageImport", request);
  await new Promise(resolve => setImmediate(resolve)); await host.retire(); release();
  await assert.rejects(pending, /retired/);
});

test("native failure uses the production safe code mapping and returns a raw rejection, not an unanswered RPC", { timeout: 10000 }, async () => {
  const raw = load(rawBuild);
  const host = main.createLocalComponentStandardTaskImageHost({ runtime: runtime(main), isCurrent: () => true });
  const linked = connect(raw, host), read = raw.requireComponentTaskImageReader(runtime(raw));
  main.setImageNative(async () => ({ error_code: "component_image.image_too_large" }));
  await assert.rejects(read(request), error => error.code === "component_image.image_too_large");
  main.setImageNative(async () => { throw Object.assign(new Error("Desktop runtime command failed"), { code: "llm.workbench.protocol_timed_out" }); });
  await assert.rejects(read(request), error => error.code === "llm.workbench.protocol_timed_out");
  await host.retire(); linked.rpc.dispose();
});
