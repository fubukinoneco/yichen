import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { test } from "node:test";
import { act } from "react";
import { InteractiveConversationProvider, InteractiveWorkbenchPage, InteractiveWorkbenchSidebar } from "../src/modules/conversation/interactive-workbench.js";
import { interactiveConversationRuntime, type InteractiveSession } from "../src/platform/interactive-conversation-runtime.js";
import { OFFICIAL_CLI_PLUGIN_ID, type InteractivePlugin, type InteractivePluginMutation } from "../src/platform/interactive-plugin-runtime.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { WorkbenchPluginSettings } from "../src/components/settings/llm-workbench/plugins.js";

const session: InteractiveSession = {
  project_id: "a".repeat(32), logical_project: true, owner_epoch: 1, permission_mode: "full",
  session: { authority: "workbench", source_workspace_id: "workspace", conversation_id: "b".repeat(32) },
  target: { kind: "workbench" }, title: "插件验证会话", state: "open", revision: 1,
  created_at_unix_ms: 1, updated_at_unix_ms: 1, capabilities: { send: true, rename: true, close: true },
};
const selected: InteractivePlugin = {
  plugin_id: "fixture.plugin", display_name: "本机插件样例", version: "1", description: "",
  package_digest: "c".repeat(64), has_page: true, has_interactive_page: false, enabled: false, skill_count: 1,
  conversation_contribution_count: 0, tool_package_count: 1, mcp_count: 1,
  tool_packages_state: "owner_required", mcp_state: "owner_required",
};
const toolsOnly: InteractivePlugin = {
  ...selected, plugin_id: "fixture.tools-only", display_name: "仅工具包插件", package_digest: "f".repeat(64),
  has_page: false, skill_count: 0, mcp_count: 0, mcp_state: "not_declared",
};
const cliLauncher: InteractivePlugin = {
  ...toolsOnly, plugin_id: OFFICIAL_CLI_PLUGIN_ID, display_name: "官方 CLI 智能体", package_digest: "a".repeat(64),
  enabled: true, install_source: "built_in", tool_package_count: 0, tool_packages_state: "not_declared",
};

test("plugin sidebar is folded, import confirms a snapshot, and an unknown receipt reconciles only the original", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/" });
  const doc = dom.window.document as Document;
  Object.defineProperties(dom.window.HTMLDialogElement.prototype, {
    showModal: { configurable: true, value(this: HTMLDialogElement) { this.open = true; } },
    close: { configurable: true, value(this: HTMLDialogElement) { this.open = false; } },
  });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const root = doc.getElementById("root");
  assert.ok(root);
  const react = createRoot(root);
  let row: InteractivePlugin | null = null;
  let revision = 0;
  let choiceRevision = 0;
  let chosen: readonly string[] = [];
  let catalogReads = 0;
  const componentOpens: string[] = [];
  const mutations: InteractivePluginMutation[] = [];
  const receipts: InteractivePluginMutation[] = [];
  let externalCliOpens = 0;
  let loseWrite = true;
  let receiptStatus: "unknown" | "committed" = "unknown";
  const runtime: typeof interactiveConversationRuntime = {
    ...interactiveConversationRuntime,
    listProjects: async () => ({ projects: [], nextCursor: null }),
    listSessions: async () => ({ sessions: [session], nextCursor: null }),
    readEvents: async () => ({ events: [], nextSequence: 0, hasMore: false, tailIncomplete: false, retryAfterMs: null }),
    readAgents: async () => ({
      self: { agent_uid: "d".repeat(32), role: "general", state: "idle", turn_id: null },
      managerUid: null, children: [], peers: [], remaining: 0, nextCursor: null,
    }),
    modelOptions: async () => ({ default_model_option_ref: null, options: [], settings_revision: 1, catalog_revision: 1 }),
    plugins: {
      catalog: async () => {
        catalogReads += 1;
        return { revision, can_manage: true, cleanup_pending: false, plugins: row === null ? [cliLauncher, toolsOnly] : [row, cliLauncher, toolsOnly] };
      },
      preview: async (request_id) => ({ request_id, status: "selected", preview_id: "e".repeat(32), revision, plugin: selected }),
      mutate: async (operation) => {
        mutations.push(operation);
        if (loseWrite) { loseWrite = false; throw new DesktopRuntimeError("conversation.framework.plugin_result_unknown", ""); }
        if (operation.action === "import.commit") {
          assert.equal(operation.packageDigest, selected.package_digest);
          assert.equal(operation.request.preview_id, "e".repeat(32));
          row = selected;
          revision += 1;
        } else if (operation.action === "enable") {
          row = { ...selected, enabled: operation.request.enabled };
          revision += 1;
        } else if (operation.action === "selection.update") {
          assert.equal(operation.request.project_id, session.project_id);
          assert.equal(operation.request.conversation_id, session.session.conversation_id);
          chosen = operation.request.plugin_ids;
          choiceRevision += 1;
        }
      },
      readMutationReceipt: async (operation) => {
        receipts.push(operation);
        if (receiptStatus === "committed" && operation.action === "import.commit") { row = selected; revision += 1; }
        return receiptStatus;
      },
      page: async () => "<!doctype html><h1>Captured page</h1>",
      selection: async () => ({ revision: choiceRevision, plugin_ids: chosen }),
      component: {
        open: async (_plugin, pageId) => {
          componentOpens.push(pageId);
          throw new DesktopRuntimeError("conversation.framework.plugin_component_instance_unavailable", "");
        },
        current: async () => { throw new Error("not admitted"); },
        observe: async () => { throw new Error("not admitted"); }, close: async () => {},
      },
    },
  };
  const button = (label: string, region: ParentNode = doc) => {
    const result = [...region.querySelectorAll<HTMLButtonElement>("button")].find(
      (item) => (item.getAttribute("aria-label") ?? item.textContent?.trim()) === label && item.closest("[hidden]") === null);
    assert.ok(result, label);
    return result;
  };
  const click = (element: HTMLElement) => act(async () => element.click());
  try {
    await act(async () => react.render(<InteractiveConversationProvider active workspaceId="workspace" runtime={runtime}>
      <InteractiveWorkbenchSidebar />
      <InteractiveWorkbenchPage localAvailable onOpenExternalCliSettings={() => { externalCliOpens += 1; }} />
    </InteractiveConversationProvider>));
    assert.equal(catalogReads, 0);
    await click(button(session.title));
    const toggle = button("插件");
    assert.equal(toggle.getAttribute("aria-expanded"), "false");
    const manage = button("插件管理");
    assert.equal(manage.parentElement, toggle.parentElement);
    assert.equal(manage.textContent, "");
    await click(toggle);
    const pages = doc.getElementById(toggle.getAttribute("aria-controls")!);
    assert.ok(pages && pages.textContent?.includes("暂无可用的插件页面"));
    assert.equal(pages.querySelector("button"), null, "the built-in CLI settings launcher is not a workbench page");
    await click(manage);
    assert.equal(toggle.getAttribute("aria-expanded"), "false");
    const cliSettings = button("打开星核熔炉外部cli介入设置");
    assert.deepEqual([...cliSettings.closest("li")!.querySelectorAll("button,input")], [cliSettings]);
    await click(cliSettings);
    assert.equal(externalCliOpens, 1);
    assert.equal(mutations.length, 0);
    const toolsEnable = doc.querySelector<HTMLInputElement>('input[aria-label="启用 仅工具包插件"]');
    assert.ok(toolsEnable?.disabled);
    assert.match(toolsEnable.closest("li")?.textContent ?? "", /工具包 1 · 不可执行.*没有执行此类插件工具包的宿主/su);
    await click(button("导入插件"));
    const dialog = doc.querySelector("dialog");
    assert.ok(dialog?.open);
    assert.equal(mutations.length, 0);
    assert.match(dialog.textContent ?? "", /工具包 1 · 不可执行/u);
    assert.match(dialog.textContent ?? "", /待宿主接纳/u);
    await click(button("确认", dialog));
    assert.equal(mutations.length, 1);
    assert.equal(button("导入插件").disabled, true);
    await click(button("核对原操作"));
    assert.equal(button("导入插件").disabled, true);
    assert.match(doc.querySelector('[role="alert"]')?.textContent ?? "", /未找到已确认回执/u);
    receiptStatus = "committed";
    await click(button("核对原操作"));
    assert.deepEqual(receipts, [mutations[0], mutations[0]]);
    assert.equal(mutations.length, 1, "reconciliation never invokes the write again");
    const enable = doc.querySelector<HTMLInputElement>('input[aria-label="启用 本机插件样例"]');
    assert.ok(enable && !enable.disabled);
    await click(enable);
    const use = doc.querySelector<HTMLInputElement>(".interactive-plugins__selection input");
    assert.ok(use);
    await click(use);
    assert.deepEqual(chosen, [selected.plugin_id]);
    await click(toggle);
    await click(button(selected.display_name));
    const iframe = doc.querySelector("iframe");
    assert.ok(iframe);
    assert.equal(iframe.getAttribute("sandbox"), "");
    assert.equal(iframe.getAttribute("srcdoc"), "<!doctype html><h1>Captured page</h1>");
    assert.equal(toggle.getAttribute("aria-expanded"), "false");
    await click(button("返回对话"));
    assert.equal(doc.querySelector("iframe"), null);

    // A catalog-admitted component uses the same sidebar as other business pages.
    row = { ...selected, enabled: true, pages: [{ page_id: "aux", name: "附属页面",
      slot: "workbench_plugin", presentation_kind: "component", required_features: [], dependency_ids: [],
      effective_state: "available", effective_reason: null }] };
    await act(async () => dom.window.dispatchEvent(new dom.window.Event("focus")));
    await click(toggle);
    await click(button("本机插件样例 · 附属页面"));
    assert.deepEqual(componentOpens, ["aux"]);
    assert.equal(doc.querySelector("iframe"), null);
    row = { ...selected, enabled: true };

    // The settings branch uses the same owner and mutation state but exposes
    // no per-conversation scope or static plugin page.
    await act(async () => react.render(<WorkbenchPluginSettings runtime={runtime.plugins} />));
    const embedded = doc.querySelector<HTMLElement>(".interactive-plugins--settings");
    assert.ok(embedded);
    assert.equal(embedded.getAttribute("data-settings-pending"), "false");
    assert.equal(embedded.querySelector(".interactive-plugins__selection"), null);
    assert.equal(embedded.querySelector('[aria-label="打开 本机插件样例 页面"]'), null);
    assert.equal(button("导入插件", embedded).disabled, false);
    assert.equal(embedded.querySelector<HTMLInputElement>('input[aria-label="启用 仅工具包插件"]')?.disabled, true);
    await click(button("导入插件", embedded));
    assert.equal(embedded.querySelector('dialog[aria-label="导入插件"]'), null, "directory-only settings do not gain ZIP import");
    const settingsConfirmation = embedded.querySelector<HTMLDialogElement>('dialog[aria-label="确认安装插件"]');
    assert.ok(settingsConfirmation?.open);
    await click(button("取消", settingsConfirmation));
    loseWrite = true;
    receiptStatus = "unknown";
    const enabled = embedded.querySelector<HTMLInputElement>('input[aria-label="启用 本机插件样例"]');
    assert.ok(enabled);
    await click(enabled);
    assert.equal(embedded.getAttribute("data-settings-pending"), "true");
    await click(button("核对原操作", embedded));
    assert.deepEqual(receipts.at(-1), mutations.at(-1));
    assert.equal(embedded.getAttribute("data-settings-pending"), "true");
    receiptStatus = "committed";
    const writes = mutations.length;
    await click(button("核对原操作", embedded));
    assert.equal(mutations.length, writes);
    assert.equal(embedded.getAttribute("data-settings-pending"), "false");
  } finally {
    await act(async () => react.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});
