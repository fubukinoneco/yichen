import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { test } from "node:test";
import { act, lazy, StrictMode } from "react";
import { createPortal } from "react-dom";
import type { Root } from "react-dom/client";
import type { CommandEnvelope } from "../../../.tmp/yichen-contracts/index.js";
import { InteractivePluginPage } from "../src/modules/conversation/interactive-plugin-page.js";
import { InteractivePluginPanel, useInteractivePlugins, type LocalProjectPluginManagement } from "../src/modules/conversation/interactive-plugins.js";
import { PluginComponentSurface } from "../src/modules/conversation/plugin-component-surface.js";
import { ComponentWorkbenchDockProvider, useComponentWorkbenchDock } from "../src/components/component-workbench-dock.js";
import type { ComponentRendererProps, ComponentRendererModule } from "../src/components/component-authoring-api.js";
import type {
  InteractivePlugin, InteractivePluginInstance, InteractivePluginMutation, InteractivePluginPageContribution,
  InteractivePluginPageRuntime, InteractivePluginPageSpec, InteractivePluginRuntime,
} from "../src/platform/interactive-plugin-runtime.js";
import { INSPIRATION_PLUGIN_ID } from "../src/platform/interactive-plugin-runtime.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";

const legacy: InteractivePlugin = {
  plugin_id: "fixture.extension", display_name: "扩展插件", version: "2.3", description: "",
  package_digest: "c".repeat(64), enabled: true, has_page: true, has_interactive_page: true,
  skill_count: 0, conversation_contribution_count: 0, tool_package_count: 0, mcp_count: 0,
  tool_packages_state: "not_declared", mcp_state: "not_declared",
};
const contribution = (page_id: string, name: string, slot: InteractivePluginPageContribution["slot"] = "workbench_plugin"): InteractivePluginPageContribution => ({
  page_id, name, slot, required_features: ["records"], dependency_ids: [], presentation_kind: "declarative",
  effective_state: "available", effective_reason: null,
});
const extension: InteractivePlugin = {
  ...legacy, has_page: false, has_interactive_page: false, extension_api_version: 1,
  data_schema_version: 1, compatible_host_versions: ["1"], requested_features: ["records"], dependencies: [],
  effective_state: "available", effective_reason: null,
  pages: [contribution("alpha", "甲页"), contribution("beta", "乙页"),
    contribution("settings", "设置页", "plugin_settings"), contribution("channel", "通道页", "external_channel_control")],
};
const component: InteractivePlugin = {
  ...extension, plugin_id: "fixture.component", display_name: "组件插件", effective_state: "blocked",
  effective_reason: "plugin_component_adapter_unavailable", pages: [{ ...contribution("component", "组件页"),
    presentation_kind: "component", effective_state: "blocked", effective_reason: "plugin_component_adapter_unavailable" }],
};
const headless: InteractivePlugin = {
  ...extension, plugin_id: "fixture.headless", display_name: "无界面插件", enabled: false, pages: [],
  effective_state: "blocked", effective_reason: "plugin_dependency_missing",
};
const spec: InteractivePluginPageSpec = {
  schema_id: "yichen.llm_workbench.plugin-page.v1", title: "记录页面", description: "", allow_conversation_context: false,
  collections: [{ id: "items", title: "事项", item_label: "事项", fields: [
    { id: "title", label: "标题", kind: "text", required: false, options: [] },
  ] }],
};
function opened(instance_id: string, pageId?: string, title = "记录页面", recordTitle?: string): InteractivePluginInstance {
  return {
    plugin_id: legacy.plugin_id, package_digest: legacy.package_digest, instance_id, revision: 0,
    page: { ...spec, title }, records: recordTitle === undefined ? [] : [{
      record_id: "e".repeat(32), collection_id: "items", values: { title: recordTitle },
    }], ...(pageId === undefined ? {} : { page_id: pageId }),
  };
}
function makeRuntime(read: () => readonly InteractivePlugin[], interactive: InteractivePluginPageRuntime,
  mutate: InteractivePluginRuntime["mutate"] = async () => {}): InteractivePluginRuntime {
  return {
    catalog: async () => ({ revision: 1, can_manage: true, cleanup_pending: false, plugins: read() }),
    preview: async (request_id) => ({ request_id, revision: 1, status: "cancelled", preview_id: null, plugin: null }),
    mutate, page: async () => "<!doctype html><h1>Legacy snapshot</h1>",
    selection: async () => ({ revision: 1, plugin_ids: [] }), interactive,
  };
}
function Surface({ runtime, pluginId = extension.plugin_id, embedded = false, projectManagement }: {
  runtime: InteractivePluginRuntime; pluginId?: string; embedded?: boolean; projectManagement?: LocalProjectPluginManagement;
}) {
  const controller = useInteractivePlugins(runtime, true, "workspace");
  return <>
    <button onClick={() => controller.open({ kind: "manage" })}>管理夹具</button>
    <button onClick={() => controller.open({ kind: "page", pluginId })}>打开夹具</button>
    <button onClick={() => controller.open({ kind: "page", pluginId, pageId: "alpha" })}>打开甲页</button>
    <button onClick={() => controller.open({ kind: "page", pluginId, pageId: "settings" })}>尝试设置页面</button>
    <button onClick={() => controller.open({ kind: "page", pluginId, pageId: "channel" })}>尝试外部页面</button>
    <button onClick={() => controller.open({ kind: "page", pluginId: component.plugin_id, pageId: "component" })}>尝试组件页面</button>
    <button onClick={() => void controller.refresh()}>更新目录</button>
    <InteractivePluginPanel controller={controller} scope={embedded ? null : { project_id: "a".repeat(32), conversation_id: "b".repeat(32) }}
      conversationTitle="测试对话" embedded={embedded} {...(projectManagement === undefined ? {} : { projectManagement })} />
  </>;
}
type DomFixture = {
  doc: Document; react: Root; button: (label: string, region?: ParentNode) => HTMLButtonElement;
  click: (label: string, region?: ParentNode) => Promise<void>; setInput: (label: string, value: string) => Promise<void>;
  select: (value: string, region: ParentNode) => Promise<void>;
};
async function withDom(run: (fixture: DomFixture) => Promise<void>) {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/" });
  Object.defineProperties(dom.window.HTMLDialogElement.prototype, {
    showModal: { value(this: HTMLDialogElement) { this.open = true; } },
    close: { value(this: HTMLDialogElement) { this.open = false; } },
  });
  const doc = dom.window.document as Document;
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const react = createRoot(doc.getElementById("root")!);
  const button = (label: string, region: ParentNode = doc) => {
    const result = [...region.querySelectorAll<HTMLButtonElement>("button")].find(
      (item) => (item.getAttribute("aria-label") ?? item.textContent?.trim()) === label);
    assert.ok(result, label);
    return result;
  };
  const click = async (label: string, region: ParentNode = doc) => { await act(async () => button(label, region).click()); };
  const setInput = async (label: string, value: string) => {
    const element = [...doc.querySelectorAll("label")].find((item) => item.firstChild?.textContent === label)?.querySelector("input");
    assert.ok(element, label);
    await act(async () => {
      Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")?.set?.call(element, value);
      element.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
    });
  };
  const select = async (value: string, region: ParentNode) => {
    const element = region.querySelector("select");
    assert.ok(element && [...element.options].some((option) => option.value === value), value);
    await act(async () => {
      element.value = value;
      element.dispatchEvent(new dom.window.Event("change", { bubbles: true }));
    });
  };
  try { await run({ doc, react, button, click, setInput, select }); }
  finally {
    await act(async () => react.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
}

test("extension catalog offers only workbench pages and keeps blocked/headless desired state honest", async () => {
  const opens: (string | undefined)[] = [];
  const mutations: InteractivePluginMutation[] = [];
  const runtime = makeRuntime(() => [extension, component, headless], {
    open: async (_plugin, pageId) => { opens.push(pageId); return opened("1".repeat(32), pageId, "甲页记录"); },
    close: async () => {}, update: async () => { throw new Error("unexpected update"); },
    session: async () => { throw new Error("unexpected projection"); },
  }, async (operation) => {
    mutations.push(operation);
    throw new DesktopRuntimeError("conversation.framework.plugin_dependency_missing", "");
  });
  await withDom(async ({ react, doc, button, click }) => {
    await act(async () => react.render(<StrictMode><Surface runtime={runtime} /></StrictMode>));
    await click("管理夹具");
    assert.match(doc.body.textContent ?? "", /2\.3/u);
    assert.match(doc.body.textContent ?? "", /请求功能：records（声明，不代表授权）/u);
    assert.match(doc.body.textContent ?? "", /无声明页面 · 无界面插件/u);
    assert.match(doc.body.textContent ?? "", /实际状态：已阻止（plugin_dependency_missing）/u);
    assert.equal(button("打开 扩展插件 · 甲页 页面").disabled, false);
    assert.equal(button("打开 扩展插件 · 乙页 页面").disabled, false);
    assert.equal(button("打开 组件插件 · 组件页 页面").disabled, true);
    assert.match(doc.body.textContent ?? "", /组件界面尚未接入/u);
    assert.equal(doc.querySelector('[aria-label="打开 扩展插件 · 设置页 页面"]'), null);
    assert.equal(doc.querySelector('[aria-label="打开 扩展插件 · 通道页 页面"]'), null);
    assert.match(doc.body.textContent ?? "", /设置页 · 插件设置/u);
    assert.match(doc.body.textContent ?? "", /通道页 · 外部渠道控制/u);
    assert.doesNotMatch(doc.querySelector(".interactive-plugins__selection")?.textContent ?? "", /组件插件|无界面插件/u);
    const toggle = doc.querySelector<HTMLInputElement>('input[aria-label="启用 无界面插件"]');
    assert.ok(toggle && !toggle.disabled, "desired enable is allowed while effectively blocked");
    await act(async () => toggle.click());
    assert.equal(mutations.length, 1);
    assert.equal(mutations[0]?.action, "enable");
    assert.match(doc.querySelector('[role="alert"]')?.textContent ?? "", /插件操作未接纳/u);
    assert.equal([...doc.querySelectorAll("button")].some((item) => item.textContent === "核对原操作"), false);
    await click("打开夹具");
    assert.deepEqual(opens, [], "legacy callers enter a picker for a declared-page package");
    await click("打开 扩展插件 · 甲页 页面");
    assert.deepEqual(opens, ["alpha"]);
    assert.match(doc.body.textContent ?? "", /甲页记录/u);
    await click("尝试外部页面");
    await click("尝试设置页面");
    await click("尝试组件页面");
    assert.deepEqual(opens, ["alpha"], "wrong-slot and component routes never open a handle");
    assert.equal(doc.querySelector("iframe"), null);
    await act(async () => react.render(<StrictMode><Surface runtime={runtime} embedded /></StrictMode>));
    await click("管理夹具");
    assert.equal(doc.querySelector('[aria-label="打开 扩展插件 · 甲页 页面"]'), null);
    assert.equal(doc.querySelector('[aria-label="打开 扩展插件 · 通道页 页面"]'), null);
    assert.equal(doc.querySelector(".interactive-plugins__selection"), null);
    assert.deepEqual(opens, ["alpha"]);
    await click("打开 扩展插件 · 设置页 页面");
    assert.deepEqual(opens, ["alpha", "settings"]);
    assert.ok(button("新建事项"));
    await click("插件管理");
    assert.ok(button("打开 扩展插件 · 设置页 页面"));
  });
});

test("a verified auxiliary projection docks the existing primary once and only releases its own view", async () => {
  const instanceId = "instance-" + "a".repeat(32);
  const projectionId = "b".repeat(48);
  const log: string[] = [];
  const runtime: NonNullable<InteractivePluginRuntime["component"]> = {
    open: async () => {
      log.push("open");
      return { projectionId, componentId: "fixture.component", instanceId,
        componentVersion: "2.3", rendererId: "renderer.fixture", styleId: "fixture.component.style.main" };
    },
    current: async () => "c".repeat(48),
    observe: async () => {},
    close: async (id) => { assert.equal(id, projectionId); log.push("close"); },
  };
  const load = async (): Promise<ComponentRendererModule> => ({ default: function Auxiliary(props: ComponentRendererProps) {
    assert.equal(props.instanceId, instanceId);
    assert.equal(props.auxiliaryProjection?.id, projectionId);
    return <p data-auxiliary="yes">工作台呈现</p>;
  } });
  const renderer = { metadata: { rendererId: "renderer.fixture", featureId: "fixture.component", label: "Fixture", inputs: [] },
    load, Renderer: lazy(load) };
  const resolveRenderer = (id: string) => id === renderer.metadata.rendererId ? renderer : null;
  function ExistingPrimary() {
    const target = useComponentWorkbenchDock()?.target;
    const vnode = <p data-primary="yes">桌面呈现</p>;
    return target?.instanceId === instanceId ? createPortal(vnode, target.element) : vnode;
  }
  const fixture = (open: boolean) => <StrictMode><ComponentWorkbenchDockProvider>
    <ExistingPrimary />
    {open ? <PluginComponentSurface plugin={component} runtime={runtime} pageId="component" workspaceId="fixture"
      instanceId={instanceId} resolveRenderer={resolveRenderer} /> : null}
  </ComponentWorkbenchDockProvider></StrictMode>;
  await withDom(async ({ react, doc }) => {
    await act(async () => react.render(fixture(true)));
    assert.equal(doc.querySelectorAll("[data-primary]").length, 1);
    assert.ok(doc.querySelector(".plugin-component-desktop-slot [data-primary]"));
    assert.ok(doc.querySelector(".plugin-component-surface [data-auxiliary]"));
    assert.deepEqual(log, ["open"]);
    await act(async () => react.render(fixture(false)));
    assert.equal(doc.querySelectorAll("[data-primary]").length, 1);
    assert.equal(doc.querySelector("[data-auxiliary]"), null);
    assert.deepEqual(log, ["open", "close"]);
  });
});

test("catalog availability alone cannot expose an unusable component page", async () => {
  const row: InteractivePlugin = { ...component, effective_state: "available", effective_reason: null,
    pages: [{ ...component.pages![0]!, effective_state: "available", effective_reason: null }] };
  const runtime = makeRuntime(() => [row], {
    open: async () => { throw new Error("not a declarative page"); },
    close: async () => {}, update: async () => { throw new Error(); }, session: async () => { throw new Error(); },
  });
  await withDom(async ({ react, doc, click, button }) => {
    await act(async () => react.render(<Surface runtime={runtime} />));
    await click("管理夹具");
    assert.ok(button("打开 组件插件 · 组件页 页面").disabled);
    await click("尝试组件页面");
    assert.match(doc.body.textContent ?? "", /组件页面宿主不可用/u);
  });
});

test("returning to a window rechecks lifecycle selection and withdraws a disabled page", async () => {
  let selected = false, enabled = true;
  const closed: string[] = [];
  const row: InteractivePlugin = { ...extension, lifecycle: [
    { phase: "after_turn", hook_id: "done", outcome: "completed", label: "完成通知" },
  ] };
  const runtime: InteractivePluginRuntime = { ...makeRuntime(() => [{ ...row, enabled }], {
    open: async (_plugin, pageId) => opened("a".repeat(32), pageId),
    close: async (id) => { closed.push(id); }, update: async () => { throw new Error(); },
    session: async () => { throw new Error(); },
  }), selection: async () => ({ revision: Number(selected), plugin_ids: selected ? [row.plugin_id] : [] }) };
  await withDom(async ({ react, doc, click }) => {
    const refocus = () => act(async () => { window.dispatchEvent(new window.Event("focus")); });
    await act(async () => react.render(<Surface runtime={runtime} />));
    await click("管理夹具");
    const checkbox = () => doc.querySelector<HTMLInputElement>(".interactive-plugins__selection input");
    assert.equal(checkbox()?.checked, false);
    selected = true;
    await refocus();
    assert.equal(checkbox()?.checked, true);
    await click("打开 扩展插件 · 甲页 页面");
    assert.ok(doc.querySelector(".interactive-plugin-page"));
    enabled = false;
    await refocus();
    assert.deepEqual(closed, ["a".repeat(32)]);
    assert.match(doc.body.textContent ?? "", /页面不可用/u);
  });
});

test("builtin import uses the regular confirmation and is absent when installed or read-only", async () => {
  const candidate = { ...component, plugin_id: INSPIRATION_PLUGIN_ID, install_source: "built_in" as const,
    display_name: "灵感组件页", enabled: false };
  let offered = 0;
  let directoryPreviews = 0;
  let installed = false;
  let canManage = true;
  const mutations: InteractivePluginMutation[] = [];
  const base = makeRuntime(() => installed ? [candidate] : [], {
    open: async () => { throw new Error("unexpected open"); }, update: async () => { throw new Error("unexpected write"); },
    session: async () => { throw new Error("unexpected selection"); }, close: async () => {},
  }, async (mutation) => { mutations.push(mutation); installed = true; });
  const runtime: InteractivePluginRuntime = {
    ...base,
    catalog: async () => ({ ...await base.catalog(), can_manage: canManage }),
    preview: async (requestId) => { directoryPreviews += 1; return base.preview(requestId); },
    async previewBuiltinInspiration(request_id) {
      offered += 1;
      return { request_id, status: "selected", preview_id: "a".repeat(32), revision: 1, plugin: candidate };
    },
  };
  await withDom(async ({ react, doc, click, select }) => {
    await act(async () => react.render(<Surface runtime={runtime} embedded />));
    await click("管理夹具");
    const hasButton = (label: string) => [...doc.querySelectorAll("button")].some((item) => item.textContent?.trim() === label);
    assert.equal(hasButton("添加灵感组件页"), false);
    await click("导入插件");
    const chooser = doc.querySelector<HTMLDialogElement>('dialog[aria-label="导入插件"]');
    assert.ok(chooser?.open);
    assert.deepEqual([...chooser.querySelectorAll("option")].map((item) => item.textContent), ["通用插件安装目录", "内置 · 灵感组件页"]);
    await select("builtin", chooser);
    assert.equal(offered, 0, "choosing a source alone does not open or install it");
    await click("继续", chooser);
    assert.equal(offered, 1);
    assert.equal(directoryPreviews, 0);
    assert.equal(mutations.length, 0);
    const confirmation = doc.querySelector<HTMLDialogElement>('dialog[aria-label="确认安装插件"]');
    assert.ok(confirmation?.open);
    assert.match(confirmation.textContent ?? "", /安装来源：内置.*默认停用/us);
    await click("确认", confirmation);
    assert.equal(mutations[0]?.action, "import.commit");
    await click("导入插件");
    assert.equal(doc.querySelector('dialog[aria-label="导入插件"]'), null, "only the directory action remains");
    assert.equal(directoryPreviews, 1);
    assert.equal(offered, 1);
    installed = false;
    canManage = false;
    await click("更新目录");
    assert.equal(hasButton("导入插件"), false);
    assert.equal(hasButton("添加灵感组件页"), false);
  });
});

test("only a managed built-in installation can preview its bundled replacement without uninstalling", async () => {
  const old: InteractivePlugin = { ...component, plugin_id: INSPIRATION_PLUGIN_ID, display_name: "灵感组件页",
    install_source: "built_in", effective_reason: "plugin_compatibility_incompatible" };
  const replacement: InteractivePlugin = { ...old, version: "2.4", package_digest: "e".repeat(64), enabled: false,
    effective_state: "disabled", effective_reason: null };
  let row = old;
  let canManage = true;
  const writes: InteractivePluginMutation[] = [];
  const base = makeRuntime(() => [row], {
    open: async () => { throw new Error("unexpected open"); }, update: async () => { throw new Error("unexpected write"); },
    session: async () => { throw new Error("unexpected selection"); }, close: async () => {},
  }, async (mutation) => { writes.push(mutation); row = { ...replacement, enabled: true, effective_state: "available" }; });
  const runtime: InteractivePluginRuntime = {
    ...base, canUpgrade: true,
    catalog: async () => ({ ...await base.catalog(), can_manage: canManage }),
    preview: async () => { throw new Error("should not request a directory"); },
    previewBuiltinInspiration: async (request_id) => ({
      request_id, status: "selected", preview_id: "a".repeat(32), revision: 1, plugin: replacement,
    }),
  };
  await withDom(async ({ react, doc, button, click }) => {
    await act(async () => react.render(<Surface runtime={runtime} embedded />));
    await click("管理夹具");
    const check = "检查 灵感组件页 的内置版本";
    assert.match(doc.body.textContent ?? "", /与当前易辰版本不兼容/u);
    await click(check);
    assert.equal(writes.length, 0);
    const dialog = doc.querySelector<HTMLDialogElement>('dialog[aria-label="升级插件"]');
    assert.ok(dialog?.open);
    await click("确认", dialog);
    const [change] = writes;
    assert.equal(change?.action, "upgrade.commit");
    assert.equal(change.request.expected_digest, old.package_digest);
    assert.equal(change.packageDigest, replacement.package_digest);
    await click(check);
    const same = doc.querySelector<HTMLDialogElement>('dialog[aria-label="升级插件"]');
    assert.ok(same?.open);
    assert.equal(button("确认", same).disabled, true);
    await click("取消", same);
    assert.equal(writes.length, 1);
    row = { ...old, install_source: "local_directory" };
    await click("更新目录");
    assert.equal(doc.querySelector(`[aria-label="${check}"]`), null);
    row = old;
    canManage = false;
    await click("更新目录");
    assert.equal(doc.querySelector(`[aria-label="${check}"]`), null);
  });
});

test("wrong distribution ZIP reports the refusal and opens project preview only on explicit switch", async () => {
  const calls: string[] = [];
  const base = makeRuntime(() => [], {
    open: async () => { throw new Error("unexpected open"); }, close: async () => {},
    update: async () => { throw new Error("unexpected write"); }, session: async () => { throw new Error("unexpected selection"); },
  }, async () => { calls.push("unexpected install"); });
  const runtime: InteractivePluginRuntime = {
    ...base,
    catalog: async () => ({ ...await base.catalog(), can_create_generic: true }),
    preview: async (requestId) => { calls.push("directory"); return base.preview(requestId); },
  };
  const projectManagement: LocalProjectPluginManagement = {
    busy: false, entries: [], create: () => { calls.push("create"); },
    importArchive: (...args: unknown[]) => {
      assert.deepEqual(args, [], "the old ZIP or an approval must not be carried across");
      calls.push("project preview");
    },
  };
  await withDom(async ({ react, doc, click, select }) => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { value: {
      invoke: async (command: string, { request }: { request: CommandEnvelope<unknown> }) => {
        assert.equal(command, "mod_store_distribution_import");
        assert.equal(request.command, "mod_store.distribution.import");
        assert.deepEqual(request.payload, { contract_version: 1 });
        calls.push("distribution");
        throw "mod_store.distribution_invalid";
      },
    } });
    const dialog = (title: string) => {
      const element = doc.querySelector<HTMLDialogElement>(`dialog[aria-label="${title}"]`);
      assert.ok(element?.open, title);
      return element;
    };
    const options = (region: ParentNode) => [...region.querySelectorAll("option")].map((item) => item.textContent);
    await act(async () => react.render(<Surface runtime={runtime} projectManagement={projectManagement} />));
    await click("管理夹具");
    await click("创建插件");
    assert.deepEqual(options(dialog("创建插件")), ["通用插件", "易辰项目插件"]);
    await click("取消", dialog("创建插件"));
    await click("导入插件");
    const chooser = dialog("导入插件");
    assert.deepEqual(options(chooser), ["通用插件安装目录", "项目插件 ZIP", "通用分发 ZIP（模组仓库）"]);
    await select("distribution", chooser);
    assert.deepEqual(calls, []);
    await click("继续", chooser);
    assert.deepEqual(calls, ["distribution"], "refusal does not retry or open a different native picker");
    assert.ok(chooser.open);
    assert.match(chooser.querySelector('.confirmation-error[role="alert"]')?.textContent ?? "",
      /未通过通用分发 ZIP 校验.*未加入模组仓库.*请改选项目插件 ZIP/u);
    await click("改选项目插件 ZIP", chooser);
    assert.deepEqual(calls, ["distribution", "project preview"]);
    assert.equal(doc.querySelector('dialog[aria-label="导入插件"]'), null);
    assert.equal(doc.querySelector('[role="alert"]'), null);
    await click("导入插件");
    assert.equal(dialog("导入插件").querySelector("select")?.value, "directory");
    assert.equal(dialog("导入插件").querySelector('[role="alert"]'), null);
    await click("继续", dialog("导入插件"));
    assert.deepEqual(calls, ["distribution", "project preview", "directory"]);
  });
});

test("a replaced component observation cannot hide the current projection", async (t) => {
  t.mock.timers.enable({ apis: ["setInterval"] });
  const instanceId = "instance-" + "d".repeat(32);
  let rejectOld: ((cause: Error) => void) | undefined;
  let oldReads = 0;
  const build = (id: string) => ({ projectionId: id.repeat(48), componentId: "fixture.component", instanceId,
    componentVersion: "0.1.9", rendererId: "renderer.fixture", styleId: "fixture.component.style.main" });
  const port = (id: string) => ({ open: async () => build(id), current: async () => id.repeat(48), close: async () => {} });
  const old = { ...port("a"), observe: async () => {
    oldReads += 1;
    return new Promise<void>((_resolve, reject) => { rejectOld = reject; });
  } };
  const current = { ...port("b"), observe: async () => {} };
  const load = async (): Promise<ComponentRendererModule> => ({ default: (props: ComponentRendererProps) =>
    <output>{props.auxiliaryProjection?.id}</output> });
  const renderer = { metadata: { rendererId: "renderer.fixture", featureId: "fixture.component", label: "Fixture", inputs: [] },
    load, Renderer: lazy(load) };
  const render = (runtime: typeof current) => <PluginComponentSurface plugin={component} pageId="component" workspaceId="fixture"
    instanceId={instanceId} runtime={runtime} resolveRenderer={() => renderer} />;
  await withDom(async ({ react, doc }) => {
    await act(async () => react.render(render(old)));
    await act(async () => t.mock.timers.tick(8_000));
    assert.equal(oldReads, 1);
    await act(async () => react.render(render(current)));
    await act(async () => rejectOld?.(new Error("old projection was closed")));
    assert.equal(doc.querySelector("output")?.textContent, "b".repeat(48));
    assert.equal(doc.querySelector('[role="alert"]'), null);
  });
});

test("first open invokes the primary component once and reuses its exact returned instance", async () => {
  const instanceId = "instance-" + "e".repeat(32);
  const projectionId = "f".repeat(48);
  const log: Array<string | null> = [];
  const plugin: InteractivePlugin = { ...component, pages: [{ ...contribution("component", "灵感"),
    presentation_kind: "component", component_id: "yichen.inspiration_generator" }] };
  const runtime: NonNullable<InteractivePluginRuntime["component"]> = {
    async open(_plugin, _page, selection) {
      log.push(selection);
      if (selection === null) throw new DesktopRuntimeError("conversation.framework.plugin_component_instance_unavailable", "");
      assert.equal(selection, instanceId);
      return { projectionId, componentId: "yichen.inspiration_generator", instanceId,
        componentVersion: "0.1.9", rendererId: "renderer.fixture", styleId: "fixture.component.style.main" };
    },
    current: async () => { throw new Error("opening alone must not request task admission"); },
    observe: async () => {}, close: async () => {},
  };
  const load = async (): Promise<ComponentRendererModule> => ({ default: ({ instanceId: rendered }: ComponentRendererProps) => <p>{rendered}</p> });
  const renderer = { metadata: { rendererId: "renderer.fixture", featureId: "yichen.inspiration_generator", label: "Fixture", inputs: [] },
    load, Renderer: lazy(load) };
  await withDom(async ({ react, doc, click }) => {
    await act(async () => react.render(<ComponentWorkbenchDockProvider openInspiration={async () => {
      log.push("open primary");
      return instanceId;
    }}><PluginComponentSurface plugin={plugin} runtime={runtime} pageId="component" workspaceId="fixture"
      resolveRenderer={() => renderer} /></ComponentWorkbenchDockProvider>));
    await click("打开桌面灵感组件");
    assert.deepEqual(log, [null, "open primary", instanceId]);
    assert.match(doc.body.textContent ?? "", new RegExp(instanceId));
  });
});

test("switching page identity closes late old opens and never mixes drafts or old update results", async () => {
  const closed: string[] = [];
  let alphaOpens = 0;
  let betaOpens = 0;
  let finishOpen: ((value: InteractivePluginInstance) => void) | undefined;
  let finishWrite: ((value: Awaited<ReturnType<InteractivePluginPageRuntime["update"]>>) => void) | undefined;
  let writes = 0;
  const runtime: InteractivePluginPageRuntime = {
    open: async (_plugin, pageId) => {
      if (pageId === "alpha") {
        alphaOpens += 1;
        if (alphaOpens === 1) return new Promise<InteractivePluginInstance>((resolve) => { finishOpen = resolve; });
        return opened("c".repeat(32), "alpha", "甲页记录");
      }
      betaOpens += 1;
      return opened((betaOpens === 1 ? "b" : "d").repeat(32), "beta", "乙页记录", "乙页数据");
    },
    close: async (id) => { closed.push(id); },
    update: async (instance) => {
      assert.equal(instance.page_id, "alpha");
      writes += 1;
      return new Promise((resolve) => { finishWrite = resolve; });
    },
    session: async () => { throw new Error("unexpected projection"); },
  };
  const readSelection = async () => ({ revision: 1, plugin_ids: [] });
  await withDom(async ({ react, doc, click, button, setInput }) => {
    const render = async (pageId: string) => {
      await act(async () => react.render(<StrictMode><InteractivePluginPage plugin={extension} pageId={pageId} runtime={runtime}
        scope={null} scopeIdentity="none" readSelection={readSelection} /></StrictMode>));
    };
    await render("alpha");
    assert.equal(alphaOpens, 1);
    await render("beta");
    await click("新建事项");
    await setInput("标题", "乙页草稿");
    await act(async () => finishOpen?.(opened("a".repeat(32), "alpha", "迟到的甲页", "错误的旧数据")));
    assert.deepEqual(closed, ["a".repeat(32)], "a late open releases only its own handle");
    assert.equal(doc.querySelector<HTMLInputElement>("form input")?.value, "乙页草稿");
    assert.doesNotMatch(doc.body.textContent ?? "", /迟到的甲页|错误的旧数据/u);
    await render("alpha");
    assert.equal(doc.querySelector("form"), null, "a different page never inherits the previous draft");
    await click("新建事项");
    await setInput("标题", "甲页保存");
    await act(async () => { const save = button("保存"); save.click(); save.click(); });
    assert.equal(writes, 1);
    await render("beta");
    await act(async () => finishWrite?.({ ...opened("c".repeat(32), "alpha", "甲页记录", "旧写入结果"), revision: 1 }));
    assert.match(doc.body.textContent ?? "", /乙页数据/u);
    assert.doesNotMatch(doc.body.textContent ?? "", /旧写入结果/u);
    assert.equal(doc.querySelector("form"), null);
    assert.equal(writes, 1, "switching neither cancels nor replays the old task");
    assert.deepEqual(closed, ["a".repeat(32), "b".repeat(32), "c".repeat(32)]);
  });
  assert.deepEqual(closed, ["a".repeat(32), "b".repeat(32), "c".repeat(32), "d".repeat(32)]);
});

test("extension effect denials invalidate once and live catalog revocation removes the writable page", async () => {
  const denials = [
    "plugin_dependency_not_enabled", "plugin_dependency_missing", "plugin_dependency_version_mismatch",
    "plugin_dependency_cycle", "plugin_dependency_check_limit", "plugin_dependency_unavailable",
    "plugin_dependency_component_owner_unavailable", "plugin_dependency_channel_owner_unavailable", "plugin_dependency_tool_group_owner_unavailable",
    "plugin_dependency_mcp_owner_unavailable", "plugin_dependency_skill_owner_unavailable", "plugin_component_adapter_unavailable",
    "plugin_compatibility_unverified", "plugin_data_schema_unsupported",
  ];
  let catalog: readonly InteractivePlugin[] = [extension];
  let denial = denials[0]!;
  let opens = 0;
  let writes = 0;
  const closed: string[] = [];
  const runtime = makeRuntime(() => catalog, {
    open: async (_plugin, pageId) => opened((++opens).toString(16).padStart(32, "0"), pageId),
    close: async (id) => { closed.push(id); },
    update: async () => { writes += 1; throw new DesktopRuntimeError(`conversation.framework.${denial}`, ""); },
    session: async () => { throw new Error("unexpected projection"); },
  });
  await withDom(async ({ react, doc, click, button }) => {
    await act(async () => react.render(<StrictMode><Surface runtime={runtime} /></StrictMode>));
    await click("打开甲页");
    for (const [index, code] of denials.entries()) {
      denial = code;
      if (index > 0) await click("重新打开页面");
      await click("新建事项");
      await act(async () => { const save = button("保存"); save.click(); save.click(); });
      assert.match(doc.querySelector('[role="alert"]')?.textContent ?? "", /交互页面已失效/u);
      assert.equal(doc.querySelector("form"), null);
      assert.equal(writes, index + 1);
      assert.equal(opens, index + 1, "effect errors do not automatically reopen");
      assert.equal(closed.length, index + 1);
      assert.equal(new Set(closed).size, closed.length, "an invalidated handle is closed only once");
    }
    await click("重新打开页面");
    await click("新建事项");
    const beforeRevocation = opens;
    catalog = [{ ...extension, pages: extension.pages!.map((page) => page.page_id === "alpha"
      ? { ...page, effective_state: "blocked", effective_reason: "plugin_dependency_unavailable" } : page) }];
    await click("更新目录");
    assert.equal(doc.querySelector("form"), null);
    assert.match(doc.body.textContent ?? "", /plugin_dependency_unavailable/u);
    assert.equal(opens, beforeRevocation);
    assert.equal(closed.length, beforeRevocation);
    catalog = [{ ...extension, enabled: false, effective_state: "disabled", effective_reason: "plugin_not_enabled" }];
    await click("更新目录");
    catalog = [];
    await click("更新目录");
    assert.equal(closed.length, beforeRevocation);
    assert.equal(writes, denials.length, "catalog invalidation never submits or replays a draft");
  });
  assert.equal(new Set(closed).size, closed.length);
});

test("legacy page callers retain one-argument open, and disabling a static page withdraws its sandbox", async () => {
  let catalog: readonly InteractivePlugin[] = [legacy];
  const calls: unknown[][] = [];
  const closed: string[] = [];
  const runtime = makeRuntime(() => catalog, {
    open: async (...args) => { calls.push(args); return opened("1".repeat(32), undefined, "旧版记录"); },
    close: async (id) => { closed.push(id); },
    update: async () => { throw new Error("unexpected update"); },
    session: async () => { throw new Error("unexpected projection"); },
  });
  await withDom(async ({ react, doc, click }) => {
    await act(async () => react.render(<StrictMode><Surface runtime={runtime} pluginId={legacy.plugin_id} /></StrictMode>));
    await click("打开夹具");
    assert.equal(calls.length, 1);
    assert.equal(calls[0]?.length, 1, "legacy open does not supply an undefined page argument");
    assert.match(doc.body.textContent ?? "", /旧版记录/u);
    catalog = [{ ...legacy, package_digest: "f".repeat(64), has_interactive_page: false }];
    await click("更新目录");
    const frame = doc.querySelector("iframe");
    assert.ok(frame);
    assert.equal(frame.getAttribute("sandbox"), "");
    assert.equal(frame.getAttribute("referrerpolicy"), "no-referrer");
    assert.equal(frame.getAttribute("srcdoc"), "<!doctype html><h1>Legacy snapshot</h1>");
    assert.deepEqual(closed, ["1".repeat(32)]);
    catalog = [{ ...catalog[0]!, enabled: false }];
    await click("更新目录");
    assert.equal(doc.querySelector("iframe"), null);
  });
});

