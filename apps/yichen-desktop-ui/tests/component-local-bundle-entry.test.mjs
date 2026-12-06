import assert from "node:assert/strict";
import test, { after } from "node:test";
import { build, stop } from "esbuild";
import { fileURLToPath } from "node:url";
import { JSDOM } from "jsdom";
import { Component, createElement } from "react";
import { localComponentRuntimePreset } from "../../../tools/frontend/build-component-runtime-package.mjs";
import { componentRealmDiagnosticsAlias, componentRealmSdkAliases, componentRealmToolAliases } from "../../../tools/frontend/build-component-author-assets.mjs";

after(() => stop());
const root = fileURLToPath(new URL("../src/", import.meta.url));
const built = await build({ stdin: { contents: [
  "export * as entry from './components/component-local-bundle-entry-tools.ts';",
  "export * as contract from './components/component-local-bundle-contract.ts';",
  "export * as provider from '../../yichen-remote-client/frontend/src/component-tool-native-provider.ts';",
  "export * as raw from '../../yichen-remote-client/frontend/src/component-author-port.ts';",
  "export * as client from './components/component-local-bundle-rpc-client.ts';",
  "export * as owner from './components/component-local-bundle-owner.ts';",
  "export * as attachments from './components/component-local-bundle-attachments.ts';",
].join("\n"), resolveDir: root, loader: "ts" }, bundle: true, write: false,
platform: "node", format: "esm", target: "es2022", metafile: true });
const { entry, contract, provider, raw, client, owner, attachments } = await import(
  `data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`);

test("local no-scope facade retains captured scope, native support and one shared RPC budget", async () => {
  const bootstrap = { componentId: "user.sample", instanceId: "instance.sample", workspaceId: "workspace.sample",
    rendererId: "Renderer", viewportStyleId: "sample.style", portId: "port.sample" };
  const messages = [];
  const port = raw.createComponentAuthorPort(bootstrap, message => messages.push(JSON.parse(message)),
    rpc => client.createLocalComponentBundleRpcClient(rpc, owner.createLocalComponentOwnerProxy));
  const support = { contract_version: 1, component_id: bootstrap.componentId, ready: true,
    supported_tool_ids: ["yichen.component_user_data.delete"] };
  const dispatcher = provider.bindComponentNativeToolProviders(bootstrap, port.nativeTools, port.isCurrent, support);
  const runtime = Object.freeze({ componentId: bootstrap.componentId, instanceId: bootstrap.instanceId });
  entry.bindLocalComponentEntryTools(runtime, port.extension, port.nativeTools);
  const tools = contract.localComponentBundleTools(runtime);
  assert.throws(() => tools.userData.read("denied"), /component.tool_unsupported/);
  assert.throws(() => dispatcher.authorize({ ...runtime, instanceId: "forged" }, "yichen.component_user_data.delete"),
    /component.tool_scope_invalid/);
  // All three domains share the original eight pending slots, not parallel RPC clients.
  const requests = Array.from({ length: 8 }, (_, index) => index % 2 === 0
    ? tools.userData.delete(`captured/${index}`) : tools.documents.path(`document${index}`));
  await assert.rejects(tools.documents.path("overflow"), error => error.code === "remote.control_busy");
  assert.equal(messages.length, 8);
  for (const message of messages) {
    assert.ok(!Object.hasOwn(message.args, "sourcePersonId"));
    assert.ok(!Object.hasOwn(message.args, "sourceWorkspaceId"));
    if (message.method === "userDataDelete") assert.match(message.args.relative_path, /^captured\//);
    port.receive({ request_id: message.request_id, ok: true,
      value: message.method === "userDataDelete" ? { applied: true } : "captured/path" });
  }
  await Promise.all(requests);
  // Detachment emits no write, close or Task cancellation.
  dispatcher.retire(); port.extension.dispose(); port.dispose();
  const count = messages.length;
  assert.throws(() => tools.userData.delete("denied"), /component.tool_port_retired/);
  assert.equal(messages.length, count);
});

const attachment = (surface, renderer = "Renderer") => ({ surface_ref: surface, surface_session_id: `session.${surface}`,
  binding_id: `binding.${surface}`, binding_revision: 1, renderer_id: renderer, viewport_style_id: "sample.style",
  bounds: { x: 10, y: 20, width: 300, height: 200 }, visible: true });
const snapshot = (revision, values) => ({ kind: "local_component_attachments", revision, attachments: values });

test("attachment snapshot validates the entire bounded native event before use", () => {
  const valid = snapshot(1, [attachment("first"), attachment("second", "Other")]);
  const renderers = new Set(["Renderer", "Other"]);
  assert.equal(attachments.readLocalComponentAttachments(valid, renderers).attachments.length, 2);
  for (const invalid of [
    snapshot(1, [attachment("first"), attachment("first")]),
    snapshot(0, []), snapshot(Number.MAX_SAFE_INTEGER + 1, []),
    snapshot(2, [{ ...attachment("first"), renderer_id: "Unknown" }]),
    snapshot(2, [{ ...attachment("first"), bounds: { x: -1, y: 0, width: 1, height: 1 } }]),
    snapshot(2, [{ ...attachment("first"), bounds: { x: 0, y: 0, width: Infinity, height: 1 } }]),
    snapshot(2, Array.from({ length: 33 }, (_, i) => attachment(`surface.${i}`))),
    { ...valid, sourceWorkspaceId: "forged" },
  ]) assert.throws(() => attachments.readLocalComponentAttachments(invalid, renderers), /attachments_invalid/);
});

test("one canonical local realm shares services across roots and retains them after all displays detach", async () => {
  const preset = localComponentRuntimePreset();
  const compiled = await build({ entryPoints: [preset.rendererEntryPath], bundle: true, write: false,
    platform: "browser", format: "esm", jsx: "automatic", target: "es2022", define: { "process.env.NODE_ENV": '"production"' },
    plugins: [componentRealmSdkAliases(preset.toolAliasOverrides), componentRealmDiagnosticsAlias(), componentRealmToolAliases(preset.toolAliasOverrides)] });
  const dom = new JSDOM('<div id="root"></div>', { url: "https://component.invalid" });
  const saved = { window: globalThis.window, document: globalThis.document };
  globalThis.window = dom.window; globalThis.document = dom.window.document;
  const messages = [];
  const bootstrap = { componentId: "user.sample", instanceId: "instance.sample", workspaceId: "workspace.sample",
    rendererId: "Renderer", viewportStyleId: "sample.style", portId: "port.sample" };
  dom.window.__YICHEN_COMPONENT_BOOTSTRAP__ = bootstrap;
  dom.window.ipc = { postMessage(message) {
    const request = JSON.parse(message); messages.push(request);
    queueMicrotask(() => dom.window.__YICHEN_COMPONENT_REPLY__({ request_id: request.request_id, ok: true,
      value: request.method === "toolSupport" ? { contract_version: 1, component_id: bootstrap.componentId,
        ready: true, supported_tool_ids: [] } : null }));
  } };
  let created = 0; let disposed = 0;
  const runtimes = new Set(); const services = new Set();
  class View extends Component {
    constructor(props) {
      super(props); runtimes.add(props.runtime);
      this.lease = props.runtime.acquireInstanceService("user.sample.shared", () => {
        created += 1; return { value: {}, dispose: () => { disposed += 1; } };
      });
      services.add(this.lease.value);
    }
    componentWillUnmount() { this.lease.release(); }
    render() { return createElement("span", null, this.props.viewportStyleId); }
  }
  const until = async condition => {
    for (let i = 0; i < 100; i += 1) { if (condition()) return; await new Promise(resolve => setTimeout(resolve, 5)); }
    assert.fail("React/native fixture did not settle");
  };
  const event = value => dom.window.__YICHEN_COMPONENT_REPLY__(value);
  try {
    const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.outputFiles[0].text).toString("base64")}`);
    const identity = rendererId => ({ componentId: bootstrap.componentId, rendererId, styleScope: ".sample", toolRequirements: [] });
    await module.mountComponentLocalBundleRenderers([identity("Renderer"), identity("Other")], {
      Renderer: async () => ({ default: View }), Other: async () => ({ default: View }),
    });
    assert.equal(dom.window.document.querySelectorAll("span").length, 0, "bootstrap alone never mounts a view");
    event(snapshot(1, [attachment("first"), attachment("second", "Other")]));
    await until(() => messages.filter(item => item.method === "localAttachmentMounted").length === 2);
    assert.equal(created, 1); assert.equal(runtimes.size, 1); assert.equal(services.size, 1);
    event(snapshot(2, [{ ...attachment("first"), bounds: { x: 30, y: 20, width: 200, height: 100 }, visible: false }]));
    await until(() => dom.window.document.querySelectorAll("span").length === 1);
    assert.equal(created, 1); assert.equal(disposed, 0);
    assert.equal(messages.filter(item => item.method === "localAttachmentMounted").length, 2);
    event(snapshot(1, [attachment("second")]));
    assert.equal(dom.window.document.querySelectorAll("span").length, 1, "stale snapshots do not revive roots");
    event(snapshot(3, []));
    assert.equal(dom.window.document.querySelectorAll("span").length, 0);
    event(snapshot(4, [attachment("third")]));
    await until(() => messages.filter(item => item.method === "localAttachmentMounted").length === 3);
    assert.equal(created, 1); assert.equal(disposed, 0);
    assert.ok(!messages.some(item => /cancel|closeInstance|sessionClose/.test(item.method)));
  } finally {
    dom.window.dispatchEvent(new dom.window.Event("pagehide"));
    dom.window.close(); globalThis.window = saved.window; globalThis.document = saved.document;
  }
});
