import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act, type ComponentProps, type ReactNode } from "react";
import type { ExternalIndexV2Entry, ExternalIndexV2ModuleStatus, LocalFileEntryView, LocalFileShortcutView, WorkspacePageDeclaration } from "../../../.tmp/yichen-contracts/index.js";
import { ModStoreReviewPanel } from "../src/components/mod-store/mod-store-review-panel.js";
import { ExternalIndexView, externalKnowledgeIndexMarker, externalKnowledgeIndexStatus } from "../src/components/resources/external-index-view.js";
import { LocalFilesView } from "../src/modules/local-files/local-files-view.js";
import { LocalFilesWindowSessions } from "../src/modules/local-files/local-files-window-sessions.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { modStoreInstallationRuntime, modStoreReviewRuntime, type ModStoreLocalConfirmation } from "../src/platform/mod-store-review-runtime.js";
import { resourceManagerRuntime, type ResourceManagerRuntimePort } from "../src/platform/resource-manager-runtime.js";

async function withView(work: (view: {
  mount(node: ReactNode): Promise<void>;
  node: HTMLElement;
  button(label: string): HTMLButtonElement;
  click(label: string): Promise<void>;
  change(selector: string, value: string): Promise<void>;
}) => Promise<void>) {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<div id='root'></div>", { url: "https://validation.invalid/", pretendToBeVisual: true });
  const globals = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({ window: dom.window, document: dom.window.document, IS_REACT_ACT_ENVIRONMENT: true })) {
    globals.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  }
  const node = (dom.window.document as Document).getElementById("root")!;
  dom.window.confirm = () => true;
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(node);
  const button = (label: string) => {
    const found = Array.from(node.querySelectorAll("button")).find(item => item.textContent?.trim() === label || item.getAttribute("aria-label") === label);
    assert.ok(found, `Missing button: ${label}`);
    return found;
  };
  try {
    await work({ mount: async item => { await act(async () => root.render(item)); }, node, button,
      click: async label => { await act(async () => button(label).click()); },
      change: async (selector, value) => {
        const control = node.querySelector<HTMLSelectElement>(selector);
        assert.ok(control);
        await act(async () => { control.value = value; control.dispatchEvent(new dom.window.Event("change", { bubbles: true })); });
      },
    });
  } finally {
    await act(async () => root.unmount());
    for (const [key, descriptor] of globals) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
    dom.window.close();
  }
}

function packageRow(id: number, label: string): ExternalIndexV2Entry {
  return { module_id: "web_page", module_resource_id: id, role: "package", resource_kind: "web_page",
    remote_provider: null, remote_id: `package:${label}`, canonical_url: null, user_display_name: null,
    mechanical_name: label, source_fields: {}, source_content: { author: null, description: null },
    user_content: { author: null, description: null, comments: null }, effective_content: { author: null, description: null, comments: null },
    content_is_preview: false, cover_ref: null, usage_pipeline: null, parent_module_resource_id: null, remote_status: "available",
    row_revision: 1, created_at_unix_ms: id + 1, updated_at_unix_ms: id + 1, knowledge_indexed: false };
}

function externalFixture(rows: Map<number, ExternalIndexV2Entry>, overrides: Partial<ResourceManagerRuntimePort> = {}): ResourceManagerRuntimePort {
  return { ...resourceManagerRuntime,
    externalV2Catalog: async () => ({ modules: [] }),
    externalV2LoginStatus: async () => ({ logged_in: false, account_name: null, expires_at_unix_ms: null }),
    externalV2List: async request => ({ entries: request.module_id === "web_page" ? [...rows.values()] : [],
      has_more: false, next_after_module_resource_id: null, total_count: rows.size,
      source_updated_at_unix_ms: null, module_status: [] }),
    externalV2BrowserDetect: async () => ({ browsers: [{ browser: "chrome", display_name: "Chrome", available: true, reason: null, profiles: [] }] }),
    externalV2GetDetail: async ({ module_resource_id }) => {
      const entry = rows.get(module_resource_id);
      if (!entry) throw new DesktopRuntimeError("resource.external_index_not_found", "detail", { category: "not_found", retryability: "manual", safe_params: {} });
      return { entry };
    },
    ...overrides };
}

test("external lists distinguish a hidden aggregate from a short page stopped at the quarantine budget", async () => {
  await withView(async view => {
    const runtime = externalFixture(new Map(), {
      externalV2List: async ({ module_id, after_module_resource_id }) => {
        const overview = module_id === null;
        const next = !overview && after_module_resource_id === null;
        return {
          entries: after_module_resource_id === 1024 ? [packageRow(1025, "tail")] : [],
          has_more: next, next_after_module_resource_id: next ? 1024 : null,
          total_count: overview ? 0 : 1, source_updated_at_unix_ms: null,
          module_status: [{ module_id: "web_page", status: overview ? "error" : "degraded",
            error_code: null, error_message: null, entry_count: 1, last_aggregate_sync_at_unix_ms: null }],
        };
      },
    });
    await view.mount(<ExternalIndexView runtime={runtime} />);
    assert.match(view.node.textContent ?? "", /重建总表/);
    await view.click("外部资源子模块");
    await view.click("网页");
    assert.doesNotMatch(view.node.textContent ?? "", /自动恢复|尚未引入资源包/);
    assert.match(view.node.textContent ?? "", /本页没有可显示的资源/);
    const next = view.node.querySelector<HTMLElement>('[aria-label="已引入资源"]');
    const button = [...(next?.querySelectorAll("button") ?? [])].find(item => item.textContent?.trim() === "下一页");
    assert.ok(button && !button.disabled);
    await act(async () => button.click());
    assert.ok(view.node.querySelector('[aria-label="选择 tail"]'));
  });
});

test("external aggregate rebuild is explicit, observes refusal, and reloads without replay", async () => {
  await withView(async view => {
    const status = (module_id: string, state: string): ExternalIndexV2ModuleStatus => ({
      module_id, status: state, error_code: null, error_message: null, entry_count: 0,
      last_aggregate_sync_at_unix_ms: null,
    });
    const healthy = { ...status("web_page", "healthy"), entry_count: 1 };
    const nativeCalls: string[] = [];
    let web = status("web_page", "error");
    let listReads = 0;
    let finish!: (result: ExternalIndexV2ModuleStatus | null) => void;
    const runtime = externalFixture(new Map(), {
      externalV2List: async () => {
        listReads++;
        return { entries: web.status === "healthy" ? [packageRow(1, "rebuilt row")] : [],
          has_more: false, next_after_module_resource_id: null, total_count: web.entry_count,
          source_updated_at_unix_ms: null, module_status: [web, status("bilibili", "degraded"), status("netmusic_music", "unknown")] };
      },
      externalV2Rebuild: async ({ module_id }) => {
        nativeCalls.push(module_id);
        if (nativeCalls.length === 1) return null;
        if (nativeCalls.length === 2) throw new DesktopRuntimeError("resource.external_index.rebuild_commit_unknown", "test");
        return new Promise(resolve => { finish = resolve; });
      },
    });
    await view.mount(<ExternalIndexView runtime={runtime} />);
    const target = "重建网页总表";
    assert.deepEqual(nativeCalls, []);
    assert.equal(view.node.querySelectorAll(".external-index__rebuild").length, 1);
    const beforeCancel = listReads;
    await view.click(target);
    assert.equal(listReads, beforeCancel);
    assert.doesNotMatch(view.node.textContent ?? "", /已从现存原始记录重建/);

    await view.click(target);
    assert.deepEqual(nativeCalls, ["web_page", "web_page"]);
    assert.equal(listReads, beforeCancel + 1);
    assert.match(view.node.textContent ?? "", /未能确认重建结果/);
    assert.doesNotMatch(view.node.textContent ?? "", /已从现存原始记录重建/);

    await view.click(target);
    assert.equal(view.button(target).disabled, true);
    await view.click(target);
    assert.deepEqual(nativeCalls, ["web_page", "web_page", "web_page"]);
    web = healthy;
    await act(async () => finish(healthy));
    assert.equal(view.node.querySelector('[aria-label="重建网页总表"]'), null);
    assert.match(view.node.textContent ?? "", /已从现存原始记录重建网页总表/);
    assert.ok(view.node.querySelector('[aria-label="选择 rebuilt row"]'));

    const { externalV2Rebuild: _localAction, ...projectionRuntime } = runtime;
    web = status("web_page", "error");
    await view.mount(<ExternalIndexView runtime={projectionRuntime} />);
    assert.match(view.node.textContent ?? "", /子模块的表发生错误/);
    assert.equal(view.node.querySelector(".external-index__rebuild"), null);
  });
});

test("external deletion retires confirmed selections and only retries the remainder after checking exact state", async () => {
  await withView(async view => {
    const rows = new Map([1, 2, 3].map(id => [id, packageRow(id, String(id))]));
    const deletes: number[] = [];
    let failOnce = true;
    const runtime = externalFixture(rows, { externalV2Delete: async (request) => {
      const id = request.module_resource_id;
      assert.deepEqual(request, { module_id: "web_page", module_resource_id: id,
        expected_remote_id: `package:${id}`, expected_created_at_unix_ms: id + 1,
        expected_row_revision: 1 });
      deletes.push(id);
      if (id === 2 && failOnce) { failOnce = false; throw new Error("temporary failure"); }
      assert.ok(rows.delete(id), "Deleted package must never be retried.");
      return { deleted_count: 1 };
    } });
    await view.mount(<ExternalIndexView runtime={runtime} />);
    await view.click("外部资源子模块");
    await view.click("网页");
    await view.click("全选本页");
    await view.click("删除选中");
    assert.deepEqual(deletes, [1, 2]);
    assert.equal(view.node.querySelector('[aria-label="选择 1"]') === null, true);
    assert.equal(view.node.querySelector<HTMLInputElement>('[aria-label="选择 2"]')?.checked, true);
    assert.equal(view.node.querySelector<HTMLInputElement>('[aria-label="选择 3"]')?.checked, true);
    assert.match(view.node.textContent ?? "", /已确认删除 1 个/);
    await view.click("删除选中");
    assert.deepEqual(deletes, [1, 2, 2, 3]);
  });
});

test("external knowledge marker preserves unknown instead of reporting not built", () => {
  const entry = packageRow(1, "package");
  assert.deepEqual([true, false, null].map(knowledge_indexed => {
    const current = { ...entry, knowledge_indexed };
    return [externalKnowledgeIndexMarker(current), externalKnowledgeIndexStatus(current)];
  }), [["√", "已建立"], ["×", "未建立"], ["－", "未核对"]]);
});

test("an external delete with a lost reply and recycled ID does not delete the new package", async () => {
  await withView(async view => {
    const rows = new Map([[1, packageRow(1, "old")]]);
    let deletes = 0;
    const runtime = externalFixture(rows, { externalV2Delete: async () => {
      deletes++;
      rows.set(1, packageRow(1, "replacement"));
      throw new Error("lost response");
    } });
    await view.mount(<ExternalIndexView runtime={runtime} />);
    await view.click("外部资源子模块");
    await view.click("网页");
    await view.click("全选本页");
    await view.click("删除选中");
    assert.equal(view.node.querySelector<HTMLInputElement>('[aria-label="选择 replacement"]')?.checked, false);
    assert.equal(view.button("删除选中").disabled, true);
    assert.equal(deletes, 1);
  });
});

test("an unavailable deletion readback blocks writes until an explicit successful recheck", async () => {
  await withView(async view => {
    const rows = new Map([[1, packageRow(1, "pending")], [2, packageRow(2, "later")]]);
    const calls: number[] = [];
    let readbackUnavailable = false;
    const fixture = externalFixture(rows);
    const runtime = externalFixture(rows, {
      externalV2GetDetail: async request => {
        if (readbackUnavailable) throw new Error("read unavailable");
        return fixture.externalV2GetDetail(request);
      },
      externalV2Delete: async ({ module_resource_id: id }) => {
        calls.push(id);
        if (id === 1) { rows.delete(id); readbackUnavailable = true; throw new Error("lost reply"); }
        rows.delete(id); return { deleted_count: 1 };
      },
    });
    await view.mount(<ExternalIndexView runtime={runtime} />);
    await view.click("外部资源子模块");
    await view.click("网页");
    await view.click("全选本页");
    await view.click("删除选中");
    await view.click("核对删除结果");
    assert.deepEqual(calls, [1]);
    readbackUnavailable = false;
    await view.click("核对删除结果");
    assert.deepEqual(calls, [1], "Readback cannot itself write.");
    await view.click("删除选中");
    assert.deepEqual(calls, [1, 2]);
  });
});

for (const exit of ["cancel", "unmount"] as const) {
  test(`browser capture ${exit} retires the exact in-flight polling response with zero writes`, { timeout: 5000 }, async () => {
    await withView(async view => {
      type Capture = Awaited<ReturnType<ResourceManagerRuntimePort["externalV2BrowserCaptureActiveTab"]>>;
      let reply!: (result: Capture) => void;
      const pending = new Promise<Capture>(resolve => { reply = resolve; });
      let polling!: () => void;
      const pollStarted = new Promise<void>(resolve => { polling = resolve; });
      let calls = 0, writes = 0;
      const runtime = externalFixture(new Map(), { externalV2BrowserCaptureActiveTab: async () => {
        if (++calls === 1) return { status: "needs_pairing", port: 1, pairing_code: "fake", message: "test" };
        polling(); return pending;
      }, externalV2CreateWebPage: async () => { writes++; return { entry: packageRow(1, "Captured") }; } });
      await view.mount(<ExternalIndexView runtime={runtime} />);
      await view.click("外部资源子模块");
      await view.click("网页");
      await view.click("同步打开页面");
      await pollStarted;
      if (exit === "cancel") await view.click("取消等待");
      else await view.mount(null);
      await act(async () => reply({ status: "captured", url: "https://fixture.invalid/", title: "Captured" }));
      assert.equal(writes, 0);
      if (exit === "cancel") assert.equal(view.button("同步打开页面").disabled, false);
    });
  });
}

test("browser capture does not offer cancellation after the confirmed page creation has been submitted", async () => {
  await withView(async view => {
    let settle!: () => void;
    const submission = new Promise<void>(resolve => { settle = resolve; });
    let writes = 0;
    const runtime = externalFixture(new Map(), {
      externalV2BrowserCaptureActiveTab: async () => ({ status: "captured", url: "https://fixture.invalid/", title: "Captured" }),
      externalV2CreateWebPage: async () => { writes++; await submission; return { entry: packageRow(1, "Captured") }; },
    });
    await view.mount(<ExternalIndexView runtime={runtime} />);
    await view.click("外部资源子模块");
    await view.click("网页");
    await view.click("同步打开页面");
    assert.equal(writes, 1);
    assert.equal(view.button("同步打开页面").disabled, true);
    assert.doesNotMatch(view.node.textContent ?? "", /取消等待|已取消等待/u);
    await act(async () => settle());
    assert.match(view.node.textContent ?? "", /已添加当前页面：Captured/u);
    assert.equal(writes, 1);
  });
});

test("the same local files window can save, delete, and save its directory with a fresh operation", async () => {
  await withView(async view => {
    const folder: LocalFileEntryView = { entry_ref: "directory", display_name: "Documents", revision: "r1",
      kind: "directory", byte_length: null, allowed_actions: ["list"] };
    const disk = { key: "root", displayName: "Disk", selector: "disk", availability: "available" as const };
    const workspace: WorkspacePageDeclaration = { schema_version: 1, workspace_id: "local", display_name: "Personal",
      kind: "local_personal", fixed_modules: [], components: [], missing_components: [] };
    let metadata: LocalFileShortcutView[] = [];
    const operations: string[] = [];
    const lookups: string[] = [];
    const sessions = new LocalFilesWindowSessions(() => ({
      source: "native_owner", open: async () => ({ view_ref: "view", page_generation: 1 }), close: async () => {},
      replace: async lease => lease, home: async lease => lease, roots: async () => ({ roots: [disk], after: null }),
      enter: async () => folder, list: async () => ({ directory_ref: folder.entry_ref, revision: "r1", entries: [], next_cursor: null }),
      navigate: async lease => ({ view: lease, directory: folder }), parent: async lease => ({ view: lease, directory: folder }),
      refresh: async lease => ({ view: lease, directory: folder }), shortcuts: async () => metadata,
      deleteShortcut: async () => { metadata = []; },
      saveShortcut: async (_lease, request) => {
        operations.push(request.operation_id);
        const result = { shortcut_id: `shortcut-${operations.length}`, display_name: request.display_name };
        metadata = [result];
        if (operations.length === 3) throw new Error("lost shortcut receipt");
        return result;
      },
      lookupShortcut: async (_lease, request) => { lookups.push(request.operation_id); return metadata[0] ?? null; },
    }));
    const session = sessions.session("same-window");
    try {
      await session.start();
      await session.controller.enter(disk);
      await sessions.loadShortcuts();
      await view.mount(<LocalFilesView workspace={workspace} personId="fixture" runtimeScope="fixture" windowSession={session} windowSessions={sessions} />);
      await view.click("保存当前目录为快捷路径");
      await act(async () => sessions.deleteShortcut("shortcut-1", "delete-1"));
      await view.click("保存当前目录为快捷路径");
      assert.equal(new Set(operations).size, 2);
      assert.equal(session.controller.snapshot().directory?.revision, "r1");
      assert.equal(sessions.shortcutSnapshot().shortcuts[0]?.shortcut_id, "shortcut-2");
      await act(async () => sessions.deleteShortcut("shortcut-2", "delete-2"));
      await view.click("保存当前目录为快捷路径");
      await view.click("查询原快捷路径");
      assert.deepEqual(lookups, [operations[2]]);
      assert.equal(new Set(operations).size, 3);
      assert.equal(sessions.shortcutSnapshot().shortcuts[0]?.shortcut_id, "shortcut-3");
    } finally {
      await view.mount(null);
      sessions.dispose();
    }
  });
});

test("component activation unlocks the saved-review panel only after its original receipt is verified", async context => {
  const records = ["A", "B"].map(pending_id => ({ pending_id, status: "needs_llm_review",
    package: { display_name: pending_id, package_kind: "component" } } as ComponentProps<typeof ModStoreReviewPanel>["records"][number]));
  const confirmation: ModStoreLocalConfirmation = { confirmation_id: "confirmation-A", review_id: "review-A", pending_id: "A",
    zip_sha256: "zip-A", version_digest: "version-A", permissions_digest: "permissions-A",
    approved_features: [], confirmed_previous_head: null, confirmed_at_unix_ms: 1 };
  const activated: string[] = [];
  let refreshed = 0;
  const history: string[] = [];
  context.mock.method(modStoreReviewRuntime, "list", async () => []);
  context.mock.method(modStoreInstallationRuntime, "savedReviews", async (pending_id: string) => {
    history.push(pending_id);
    return { pending_id, reviews: [{ review_id: `review-${pending_id}`, accepted_ack_stored: true, collected_at_unix_ms: 1 }], next_cursor: null };
  });
  context.mock.method(modStoreInstallationRuntime, "reviewMaterial", async (pending_id: string) => ({
    pending_id, pending_status: "llm_reviewed", preview: { pending_id, component_id: `component-${pending_id}`, component_version: "1",
      provider_id: "fixture", zip_sha256: "zip-A", version_digest: "version-A", permissions_digest: "permissions-A", requested_features: [] },
    material: { review_id: `review-${pending_id}` }, content_kind: "terminal_result_summary", result_summary: "Reviewed", confirmations: [], next_confirmation_cursor: null,
  }));
  context.mock.method(modStoreInstallationRuntime, "confirmLocal", async () => confirmation);
  context.mock.method(modStoreInstallationRuntime, "activateConfirmed", async ({ confirmation_id }: { confirmation_id: string }) => {
    activated.push(confirmation_id);
    if (activated.length === 1) throw new Error("lost receipt");
    if (activated.length === 2) return { activation_id: "wrong", component_id: "component-B", component_version: "1",
      version_digest: "version-A", generation: 1, confirmation_id, activated_at_unix_ms: 1 };
    return { activation_id: "activation-A", component_id: "component-A", component_version: "1",
      version_digest: "version-A", generation: 1, confirmation_id, activated_at_unix_ms: 1 };
  });
  await withView(async view => {
    const selector = 'select[aria-label="选择候选组件的审查历史"]';
    const completion = () => Array.from(view.node.querySelectorAll("button")).find(button => button.textContent?.trim() === "完成本次安装");
    await view.mount(<ModStoreReviewPanel records={records} onInstalled={async () => { refreshed++; }} />);
    await view.change(selector, "A");
    await view.click("查看摘要与权限");
    const consent = view.node.querySelector<HTMLInputElement>(".mod-store-install-consent input")!;
    await act(async () => consent.click());
    await view.click("确认本机安装权限");
    await view.click("安装并激活");
    assert.equal(view.node.querySelector<HTMLSelectElement>(selector)?.disabled, true);
    assert.equal(Boolean(completion()), false);
    assert.equal(refreshed, 0);
    await view.click("按原编号核对激活");
    assert.equal(view.node.querySelector<HTMLSelectElement>(selector)?.disabled, true);
    assert.equal(Boolean(completion()), false);
    assert.equal(refreshed, 0);
    await view.click("按原编号核对激活");
    await view.click("完成本次安装");
    assert.equal(view.node.querySelector<HTMLSelectElement>(selector)?.disabled, false);
    await view.change(selector, "B");
    assert.deepEqual(history, ["A", "B"]);
    assert.deepEqual(activated, ["confirmation-A", "confirmation-A", "confirmation-A"]);
    assert.equal(refreshed, 1);
  });
});
