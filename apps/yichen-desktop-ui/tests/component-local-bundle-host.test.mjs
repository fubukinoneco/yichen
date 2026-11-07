import assert from "node:assert/strict";
import test, { after } from "node:test";
import { build, stop } from "esbuild";
import { fileURLToPath } from "node:url";

after(() => stop());
const built = await build({ stdin: { contents: "export * from './components/component-local-bundle-host.ts'; export { requireComponentStandardToolAuthorization } from './components/component-standard-tool-authority.ts';",
  resolveDir: fileURLToPath(new URL("../src/", import.meta.url)), loader: "ts" },
  bundle: true, write: false, platform: "node", format: "esm", target: "es2022", plugins: [{ name: "host-isolation", setup(build) {
    const modules = { "component-author-runtime.js": "createComponentAuthorRuntimePort", "component-local-bundle-broker.js": "createLocalComponentBundleBroker",
      "component-local-bundle-native.js": "componentLocalBundleNative", "component-local-bundle-standard-host.js": "createLocalComponentBundleStandardHost" };
    build.onResolve({ filter: /component-(author-runtime|local-bundle-broker|local-bundle-native|local-bundle-standard-host)\.js$/ }, args =>
      ({ path: args.path.split("/").at(-1), namespace: "isolated" }));
    build.onLoad({ filter: /.*/, namespace: "isolated" }, args => ({ contents:
      args.path === "component-local-bundle-standard-host.js"
        ? `export const ${modules[args.path]} = () => ({ supportedToolIds: [], supportsFeature: () => false, handles: () => false, retire: async () => {} });`
        : args.path === "component-author-runtime.js"
          ? `export const ${modules[args.path]} = (componentId, instanceId) => ({ componentId, instanceId });`
        : `export const ${modules[args.path]} = () => { throw new Error('production port not injected'); };` }));
  } }] });
const { createComponentLocalBundleHost, requireComponentStandardToolAuthorization } = await import(`data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`);
const descriptor = (ref = "runtime.one", scope = "data.one") => ({ source: {
  canonical_runtime_ref: ref, data_scope_ref: scope, person_id: "person.one", workspace_id: "workspace.one",
  component_id: "user.test", component_version: "1.0.0", version_digest: "digest.one", instance_id: ref, source_generation: 1,
}, media_protocol_available: false,
tool_requirements: [{ package_id: "yichen.workbench", version_requirement: "*", requirement: "required", feature_slices: ["llm.task.get"] }] });
function fixture(createStandard) {
  let onRequest; let onRetire; let retireCount = 0; let runtimeCount = 0; let calls = 0; let hidden = 0; let unsubscribed = 0;
  let work = async () => ++calls;
  const replies = []; const scopes = []; const owners = [];
  const native = { open: async request => request, subscribe: async () => () => {}, layout: async () => {}, focus: async () => {},
    hide: async () => { hidden++; }, notify: async () => {},
    subscribeRequests: async listener => { onRequest = listener; return () => { unsubscribed++; }; },
    subscribeRetired: async listener => { onRetire = listener; return () => { unsubscribed++; }; },
    reply: async value => { replies.push(value); },
  };
  const host = createComponentLocalBundleHost({ native, ...(createStandard ? { createStandard } : {}), createRuntime: d => {
    runtimeCount++; return { componentId: d.source.component_id, instanceId: d.source.instance_id,
      getStatus: () => work(), getContent: () => work(), reportDiagnostic: () => work() };
  }, createBroker: ports => {
    scopes.push(ports.dataOwnerScope); owners.push(ports);
    return { dispatch: (method, args) => work(method, args), workbench: () => ({ taskGet: () => work() }), retire: async () => { retireCount++; } };
  } });
  return { host, replies, scopes, owners, native,
    request: (runtime, id, method = "getStatus", args = {}) => onRequest({ runtime, request_id: id, method, args }),
    retire: ref => onRetire({ runtime_ref: ref, reason: "native.source_retired" }), setWork: next => { work = next; },
    counts: () => ({ runtimeCount, retireCount, calls, hidden, unsubscribed }) };
}
const settle = () => new Promise(resolve => setImmediate(resolve));

test("multiple display attachments share the one canonical runtime and broker; hide only hides", async () => {
  const f = fixture(); await f.host.start();
  const d = descriptor();
  f.request(d, "one"); f.request(structuredClone(d), "two"); await settle();
  await f.host.surface.hide("surface.one", "session.one");
  assert.deepEqual(f.counts(), { runtimeCount: 1, retireCount: 0, calls: 2, hidden: 1, unsubscribed: 0 });
  assert.equal(f.replies.every(reply => reply.runtime_ref === d.source.canonical_runtime_ref && reply.ok), true);
  await f.host.dispose();
});

test("same native data domain shares namespace guard scope; different domain never aliases", async () => {
  const f = fixture(); await f.host.start();
  f.request(descriptor(), "one"); f.request(descriptor("runtime.two"), "two");
  f.request(descriptor("runtime.three", "data.other"), "three"); await settle();
  assert.equal(f.scopes[0], f.scopes[1]); assert.notEqual(f.scopes[0], f.scopes[2]);
  await f.host.dispose();
});

test("captured descriptor drift is rejected without creating a competing writer", async () => {
  const f = fixture(); await f.host.start(); const d = descriptor();
  f.request(d, "one"); await settle();
  f.request({ ...d, source: { ...d.source, person_id: "forged" } }, "two"); await settle();
  assert.equal(f.counts().runtimeCount, 1); assert.equal(f.replies[1].error, "component.port_scope_invalid");
  await f.host.dispose();
});

test("native retirement invalidates pending response, drains broker and cannot be revived", async () => {
  const f = fixture(); await f.host.start(); let complete;
  f.setWork(() => new Promise(resolve => { complete = resolve; }));
  f.request(descriptor(), "one"); f.retire("runtime.one"); complete("late result"); await settle();
  assert.equal(f.owners[0].isCurrent(), false); assert.equal(f.replies[0].error, "component.port_retired");
  f.request(descriptor(), "two"); await settle();
  assert.equal(f.replies[1].error, "component.port_retired"); assert.equal(f.counts().retireCount, 1);
  await f.host.dispose();
});

test("eight pending slots are shared and excess admission has no business side effect", async () => {
  const f = fixture(); await f.host.start(); const completes = [];
  f.setWork(() => new Promise(resolve => completes.push(resolve)));
  for (let index = 0; index < 9; index++) f.request(descriptor(), `call${index}`);
  await settle(); assert.equal(completes.length, 8); assert.equal(f.replies[0].error, "remote.control_busy");
  for (const complete of completes) complete(null); await settle();
  assert.equal(f.replies.filter(reply => reply.ok).length, 8); await f.host.dispose();
});

test("support is finite and manifest scoped; arbitrary native calls and child IDs fail closed", async () => {
  const f = fixture(); await f.host.start();
  f.request(descriptor(), "support", "toolSupport");
  f.request(descriptor(), "write", "writeFile", { path: "global" });
  f.request(descriptor(), "scope", "getStatus", { instance_id: "forged" }); await settle();
  assert.deepEqual(f.replies.find(reply => reply.request_id === "support").value.supported_tool_ids, ["yichen.workbench.task_get"]);
  assert.equal(f.replies.find(reply => reply.request_id === "write").error, "component.tool_unsupported");
  assert.equal(f.replies.find(reply => reply.request_id === "scope").error, "component.port_request_invalid");
  await f.host.dispose(); assert.equal(f.counts().unsubscribed, 2);
});

test("an unbound required feature is reported unavailable, never author-ready", async () => {
  const f = fixture(); await f.host.start(); const d = descriptor();
  d.tool_requirements.push({ package_id: "yichen.unknown", version_requirement: "*", requirement: "required", feature_slices: ["unknown.feature"] });
  f.request(d, "support", "toolSupport"); await settle();
  assert.equal(f.replies[0].value.ready, false);
  assert.deepEqual(f.replies[0].value.missing_feature_slices, ["unknown.feature"]);
  await f.host.dispose();
});

test("app teardown waits for accepted business work, not just visual detachment", async () => {
  const f = fixture(); await f.host.start(); let complete;
  f.setWork(() => new Promise(resolve => { complete = resolve; }));
  f.request(descriptor(), "pending");
  let drained = false;
  const stopping = f.host.dispose().then(() => { drained = true; });
  await settle(); assert.equal(drained, false);
  complete("finished"); await stopping;
  assert.equal(drained, true); assert.equal(f.counts().retireCount, 1);
});

test("the standard-domain adapter contributes coverage and dispatch under the same captured runtime", async () => {
  let captured; let retired = 0;
  const f = fixture(ports => {
    captured = ports;
    return { supportsFeature: (packageId, slice) => packageId === "yichen.system_file_picker" && slice === "file_picker.files",
      supportedToolIds: ["yichen.system_file_picker.select"], handles: method => method === "fileSelect",
      dispatch: async () => ({ component: ports.runtime.componentId, current: ports.isCurrent() }), retire: async () => { retired++; } };
  });
  await f.host.start(); const d = descriptor();
  d.tool_requirements.push({ package_id: "yichen.system_file_picker", version_requirement: "*", requirement: "required", feature_slices: ["file_picker.files"] });
  f.request(d, "support", "toolSupport"); f.request(d, "file", "fileSelect", { request: {} }); await settle();
  const support = f.replies.find(reply => reply.request_id === "support").value;
  assert.equal(support.ready, true); assert.equal(support.supported_tool_ids.includes("yichen.system_file_picker.select"), true);
  assert.deepEqual(f.replies.find(reply => reply.request_id === "file").value, { component: "user.test", current: true });
  await f.host.dispose(); assert.equal(captured.isCurrent(), false); assert.equal(retired, 1);
});

test("native-approved optional slices enter the existing runtime grant and only implemented support is advertised", async () => {
  const f = fixture(); let runtime;
  const host = createComponentLocalBundleHost({ native: f.native,
    createBroker: () => ({ retire: async () => {} }),
    createStandard: ports => {
      runtime = ports.runtime;
      return { supportedToolIds: [], supportsFeature: () => false, handles: () => false, retire: async () => {} };
    } });
  await host.start(); const d = descriptor();
  d.tool_requirements[0].optional_feature_slices = ["llm.task.list"];
  d.tool_requirements.push({ package_id: "yichen.component_user_data", version_requirement: "*", requirement: "optional",
    feature_slices: ["user_data.read"], optional_feature_slices: ["user_data.list"] });
  d.tool_requirements.push({ package_id: "yichen.unknown", version_requirement: "*", requirement: "optional",
    feature_slices: ["unknown.primary"], optional_feature_slices: ["unknown.extra"] });
  f.request(d, "support", "toolSupport"); await settle();
  const support = f.replies[0].value;
  assert.equal(support.ready, true); assert.deepEqual(support.missing_feature_slices, []);
  assert.deepEqual(support.supported_tool_ids, ["yichen.workbench.task_get", "yichen.workbench.task_list",
    "yichen.component_user_data.list", "yichen.component_user_data.read"]);
  const workbench = requireComponentStandardToolAuthorization(runtime, "yichen.workbench", ["llm.task.get", "llm.task.list"]);
  assert.equal(workbench.hasFeatureSlice("llm.task.list"), true);
  const data = requireComponentStandardToolAuthorization(runtime, "yichen.component_user_data", ["user_data.list", "user_data.read"]);
  assert.equal(data.hasFeatureSlice("user_data.list"), true); assert.equal(data.hasFeatureSlice("user_data.read"), true);
  await host.dispose();
});

test("filtered-out optional grants never appear in support or the runtime authority", async () => {
  const f = fixture(); let runtime;
  const host = createComponentLocalBundleHost({ native: f.native,
    createBroker: () => ({ retire: async () => {} }),
    createStandard: ports => {
      runtime = ports.runtime;
      return { supportedToolIds: [], supportsFeature: () => false, handles: () => false, retire: async () => {} };
    } });
  await host.start(); const d = descriptor();
  d.tool_requirements.push({ package_id: "yichen.component_user_data", version_requirement: "*", requirement: "optional",
    feature_slices: [], optional_feature_slices: [] });
  f.request(d, "support", "toolSupport"); await settle();
  assert.equal(f.replies[0].value.ready, true);
  assert.deepEqual(f.replies[0].value.supported_tool_ids, ["yichen.workbench.task_get"]);
  assert.throws(() => requireComponentStandardToolAuthorization(runtime, "yichen.component_user_data", ["user_data.read"]),
    { code: "component.standard_tool_package_not_authorized" });
  await host.dispose();
});

test("scoped media is enabled only by the captured native descriptor, not an author request", async () => {
  const captured = [];
  const f = fixture(ports => {
    captured.push(ports.mediaProtocolAvailable);
    return { supportedToolIds: [], supportsFeature: () => false, handles: () => false, retire: async () => {} };
  });
  await f.host.start();
  const disabled = descriptor();
  const enabled = { ...descriptor("runtime.media"), media_protocol_available: true };
  f.request(disabled, "disabled");
  f.request(enabled, "enabled");
  f.request(disabled, "forged", "getStatus", { media_protocol_available: true });
  await settle();
  assert.deepEqual(captured, [false, true]);
  assert.equal(f.replies.find(reply => reply.request_id === "forged").error, "component.port_request_invalid");
  f.request({ ...disabled, media_protocol_available: true }, "drift");
  await settle();
  assert.equal(f.replies.find(reply => reply.request_id === "drift").error, "component.port_scope_invalid");
  assert.equal(f.counts().runtimeCount, 2);
  await f.host.dispose();
});

test("missing or non-boolean native media availability is rejected before creating a runtime", async () => {
  const f = fixture(); await f.host.start();
  for (const [index, value] of [undefined, "true", 1, null].entries()) {
    const d = { ...descriptor(`runtime.invalid${index}`), media_protocol_available: value };
    if (value === undefined) delete d.media_protocol_available;
    f.request(d, `invalid${index}`);
  }
  await settle();
  assert.equal(f.counts().runtimeCount, 0);
  assert.equal(f.replies.length, 4);
  assert.equal(f.replies.every(reply => reply.error === "component.port_scope_invalid"), true);
  await f.host.dispose();
});
