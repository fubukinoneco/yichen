import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { CapabilityRegistryView } from "../src/components/settings/capability-registry-view.js";
import { DependencySettings } from "../src/components/settings/dependencies.js";
import { SearchSection, OcrModelPolicy } from "../src/components/settings/llm-workbench-settings.js";
import { SettingsDiagnostic, settingsDiagnosticCode } from "../src/components/settings/settings-diagnostic.js";
import { UpdateSettings } from "../src/components/settings/update-settings.js";
import { UpgradeBackups } from "../src/components/settings/upgrade-backups.js";
import { NetworkSettings } from "../src/components/settings/network-settings.js";
import type { UpdateNetworkPolicy, UpdateNetworkSnapshot } from "../src/platform/desktop-update-runtime.js";
import { VisualCustomizationSettings } from "../src/components/settings/visual-customization-settings.js";
import { ForumOwnerSettings } from "../src/components/forum/forum-owner-settings.js";
import { defaultGlobalVisualSurfaces, defaultVisualPreferences } from "../src/design/visual-preferences.js";
import { llmWorkbenchRuntime, type LlmWorkbenchOcrModelDescriptor, type LlmWorkbenchWebManagementSnapshot } from "../src/platform/llm-workbench-runtime.js";
import type { CapabilityRegistryRuntimePort } from "../src/platform/capability-registry-runtime.js";
import type { DependencyCache } from "../src/platform/dependencies-runtime.js";
import type { ForumOwnerRuntimePort, ForumOwnerSnapshot } from "../src/platform/forum-owner-runtime.js";

const { JSDOM } = createRequire(import.meta.url)("jsdom");
type DomRoot = Awaited<ReturnType<typeof import("react-dom/client")["createRoot"]>>;

async function withDom(body: (context: {
  doc: Document;
  render: (node: ReactNode) => Promise<void>;
  input: (node: HTMLInputElement, value: string) => Promise<void>;
  click: (node: HTMLElement) => Promise<void>;
}) => Promise<void>) {
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://preview.invalid/" });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({
    window: dom.window,
    document: dom.window.document,
    HTMLElement: dom.window.HTMLElement,
    localStorage: dom.window.localStorage,
    addEventListener: dom.window.addEventListener.bind(dom.window),
    removeEventListener: dom.window.removeEventListener.bind(dom.window),
    IS_REACT_ACT_ENVIRONMENT: true,
  })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  let root: DomRoot | null = null;
  try {
    const { createRoot } = await import("react-dom/client");
    root = createRoot(required(dom.window.document.getElementById("root")));
    await body({
      doc: dom.window.document,
      render: async (node) => { await act(async () => required(root).render(node)); },
      click: async (node) => { await act(async () => node.click()); },
      input: async (node, value) => {
        await act(async () => {
          required(Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")?.set).call(node, value);
          node.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
        });
      },
    });
  } finally {
    if (root !== null) await act(async () => root?.unmount());
    clearMocks();
    dom.window.close();
    for (const [name, value] of previous) {
      if (value) Object.defineProperty(globalThis, name, value);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
}

function required<T>(value: T | null | undefined): T {
  assert.ok(value !== null && value !== undefined);
  return value;
}
function button(doc: Document, text: string) {
  return required([...doc.querySelectorAll("button")].find((node) => node.textContent?.includes(text)));
}
function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

test("upgrade backups only submit one selected ordinary backup and refresh after every outcome", async () => {
  await withDom(async ({ doc, render, click }) => {
    let reads = 0;
    const attempts: string[] = [];
    const pending = deferred<{ status: "cancelled" }>();
    const base = { version: "0.2.4", created_at_ms: 1_800_000_000_000, size_bytes: 4096 };
    const states: boolean[] = [];
    await render(<UpgradeBackups blocked={false} onRemoving={(busy) => states.push(busy)}
      listBackups={async () => ({
        listing_id: `view-${++reads}`,
        rows: [
          { ...base, backup_id: null, protection: "latest_recovery_point" as const },
          { ...base, backup_id: null, protection: "special_recovery_point" as const },
          { ...base, backup_id: null, protection: "retained_warning" as const },
          { ...base, backup_id: null, protection: "unrecognized" as const },
          { ...base, backup_id: "old", protection: "deletable" as const },
        ],
      })}
      deleteBackup={async (list, id) => {
        attempts.push(`${list}:${id}`);
        if (attempts.length === 1) return pending.promise;
        if (attempts.length === 2) throw new Error("maintenance.backup_delete_incomplete");
        return { status: "deleted" as const, receipt: { backup_id: id, removed_size_bytes: 4096 } };
      }} />);
    const choices = () => [...doc.querySelectorAll<HTMLInputElement>('input[type="radio"]')];
    const remove = () => button(doc, "删除所选备份");
    assert.deepEqual(choices().map((item) => item.disabled), [true, true, true, true, false]);
    assert.equal(remove().disabled, true);
    await click(required(choices()[4]));
    await click(remove());
    assert.equal(remove().disabled, true);
    await click(remove());
    assert.deepEqual(attempts, ["view-1:old"]);
    await act(async () => pending.resolve({ status: "cancelled" }));
    assert.match(doc.body.textContent ?? "", /已取消，备份未删除/u);
    assert.equal(remove().disabled, true);
    await click(required(choices()[4]));
    await click(remove());
    assert.match(doc.body.textContent ?? "", /未能确认全部文件已删除/u);
    assert.equal(remove().disabled, true);
    await click(required(choices()[4]));
    await click(remove());
    assert.match(doc.body.textContent ?? "", /已删除 4 KiB/u);
    assert.deepEqual(attempts, ["view-1:old", "view-2:old", "view-3:old"]);
    assert.deepEqual(states, [true, false, true, false, true, false]);
    assert.equal(reads, 4);
  });
});

test("version management checks signatures before explicitly handing off to the maintenance window", async () => {
  await withDom(async ({ doc, render, click }) => {
    const available = { status: "available" as const, version: "0.2.0", build_id: "b".repeat(64), offer_id: "c".repeat(64),
      notice: "Verified release note", known_risks: ["Test risk"], download_bytes: 2 * 1024 ** 3 };
    const checks: string[] = [];
    const handoffs: { offerId: string; buildId: string; repair: boolean }[] = [];
    const runtime = {
      check: async () => { checks.push("upgrade"); return { installed_version: "0.1.9", release: available }; },
      checkRepair: async () => { checks.push("repair"); return { installed_version: "0.1.9",
        release: { ...available, version: "0.1.9", build_id: "a".repeat(64), notice: "Exact installed build", download_bytes: null } }; },
      authorize: async () => { assert.fail("unexpected authorization"); },
      authorizationStatus: async () => ({ active: false, device_code: null }),
      openAuthorizationPage: async () => { assert.fail("unexpected browser request"); },
    };
    await render(<UpdateSettings personId="local-owner" runtime={runtime}
      onBegin={offer => handoffs.push({ offerId: offer.offer_id, buildId: offer.build_id, repair: offer.repair_current === true })} />);
    assert.deepEqual(checks, []);
    assert.match(doc.body.textContent ?? "", /更新与修复/u);
    assert.deepEqual([...doc.querySelectorAll("button")].map(node => node.textContent?.trim()), ["检查升级", "检查能否修复当前版本"]);
    await click(button(doc, "检查升级"));
    assert.deepEqual(checks, ["upgrade"]);
    assert.deepEqual(handoffs, []);
    assert.match(doc.body.textContent ?? "", /2,048 MiB/u);
    assert.match(doc.body.textContent ?? "", /当前版本：0\.1\.9.*本次升级目标 0\.2\.0.*预计下载.*独立窗口确认升级.*Verified release note.*Test risk/u);
    await click(button(doc, "退出并打开升级窗口"));
    const upgrade = { offerId: available.offer_id, buildId: available.build_id, repair: false };
    assert.deepEqual(handoffs, [upgrade]);
    await click(button(doc, "检查能否修复当前版本"));
    assert.deepEqual(checks, ["upgrade", "repair"]);
    assert.deepEqual(handoffs, [upgrade]);
    assert.match(doc.body.textContent ?? "", /当前版本 0\.1\.9.*需要修复时再确认.*Exact installed build/u);
    await click(button(doc, "退出并打开修复窗口"));
    assert.deepEqual(handoffs, [upgrade, { offerId: available.offer_id, buildId: "a".repeat(64), repair: true }]);
    assert.doesNotMatch(doc.body.textContent ?? "", /0\.2\.0/u);
    assert.equal(doc.querySelectorAll("button").length, 2);
  });
});

test("unsealed quick build has no apply or sign-in action on upgrade check failure", async () => {
  await withDom(async ({ doc, render, click }) => {
    const runtime = {
      check: async () => { throw new Error("maintenance.update.sealed_installation_required"); },
      checkRepair: async () => { assert.fail("unexpected repair"); },
      authorize: async () => { assert.fail("unexpected authorization"); },
      authorizationStatus: async () => ({ active: false, device_code: null }),
      openAuthorizationPage: async () => { assert.fail("unexpected browser request"); },
    };
    await render(<UpdateSettings personId="local-owner" runtime={runtime} />);
    await click(button(doc, "检查升级"));
    assert.match(doc.body.textContent ?? "", /未封存.*maintenance\.update\.sealed_installation_required/u);
    assert.equal(doc.querySelectorAll("button").length, 2);
  });
});

test("network settings preserve the inherited route until a valid, explicit compare-and-set", async () => {
  await withDom(async ({ doc, render, click, input }) => {
    const initial = { mode: "system", inherited: true } as const;
    const calls: unknown[] = [];
    const saved = deferred<UpdateNetworkPolicy>();
    const runtime = {
      network: async () => initial,
      saveNetwork: async (policy: UpdateNetworkPolicy, expected: UpdateNetworkSnapshot) => {
        calls.push({ policy, expected });
        return saved.promise;
      },
    };
    await render(<NetworkSettings personId="owner" runtime={runtime} />);
    assert.match(doc.body.textContent ?? "", /启动时的进程代理.*不会自动直连/u);
    assert.equal(doc.querySelector('button[aria-pressed="true"]'), null);
    assert.equal(button(doc, "保存设置").disabled, true);
    await click(button(doc, "手动代理"));
    const field = required(doc.querySelector("input"));
    for (const value of ["http://user:pass@127.0.0.1:7890", "http://proxy:8/path", "http://proxy:0",
      "http://proxy:99999", "http://proxy", "socks://proxy:123", "http://proxy:8000?token=test"]) {
      await input(field, value);
      assert.equal(button(doc, "保存设置").disabled, true);
    }
    assert.deepEqual(calls, []);
    await input(field, "HTTP://[::1]:7890");
    const manual = { mode: "manual", proxy_url: "http://[::1]:7890" } as const;
    await click(button(doc, "保存设置"));
    assert.equal(doc.querySelector("[data-settings-pending]")?.getAttribute("data-settings-pending"), "true");
    await click(button(doc, "保存设置"));
    assert.deepEqual(calls, [{ policy: manual, expected: initial }]);
    await act(async () => saved.resolve(manual));
    assert.equal(field.value, manual.proxy_url);
    assert.equal(doc.querySelector("[data-settings-dirty]")?.getAttribute("data-settings-dirty"), "false");
    await click(button(doc, "直连"));
    assert.equal(doc.querySelector("input"), null);
    await click(button(doc, "放弃修改"));
    assert.equal(doc.querySelector("input")?.value, manual.proxy_url);
  });
});

test("the unsaved Windows fallback can be pinned even before a launch proxy exists", async () => {
  await withDom(async ({ doc, render, click }) => {
    const initial = { mode: "system", inherited: false } as const;
    const calls: unknown[] = [];
    const runtime = {
      network: async () => initial,
      saveNetwork: async (policy: UpdateNetworkPolicy, expected: UpdateNetworkSnapshot) => {
        calls.push({ policy, expected });
        return policy;
      },
    };
    await render(<NetworkSettings personId="owner" runtime={runtime} />);
    assert.doesNotMatch(doc.body.textContent ?? "", /当前沿用启动时的进程代理/u);
    assert.equal(doc.querySelector('button[aria-pressed="true"]'), null);
    assert.equal(button(doc, "保存设置").disabled, true);
    await click(button(doc, "使用系统代理"));
    await click(button(doc, "保存设置"));
    assert.deepEqual(calls, [{ policy: { mode: "system" }, expected: initial }]);
    await click(button(doc, "使用系统代理"));
    assert.equal(button(doc, "保存设置").disabled, true);
  });
});

test("a busy version check rejected before writing keeps the proxy draft retryable", async () => {
  await withDom(async ({ doc, render, click, input }) => {
    const calls: unknown[] = [];
    const runtime = {
      network: async () => ({ mode: "direct" } as const),
      saveNetwork: async (policy: UpdateNetworkPolicy, expected: UpdateNetworkSnapshot) => {
        calls.push({ policy, expected });
        if (calls.length === 1) throw new Error("maintenance.managed.operation_busy");
        return policy;
      },
    };
    await render(<NetworkSettings personId="owner" runtime={runtime} />);
    await click(button(doc, "手动代理"));
    await input(required(doc.querySelector("input")), "http://127.0.0.1:9800");
    await click(button(doc, "保存设置"));
    assert.match(doc.body.textContent ?? "", /尚未保存.*重试/u);
    assert.equal(doc.querySelector("input")?.value, "http://127.0.0.1:9800");
    await click(button(doc, "保存设置"));
    assert.equal(calls.length, 2);
    assert.deepEqual(calls[1], calls[0]);
    assert.match(doc.body.textContent ?? "", /已保存/u);
  });
});

test("the settings host's owner key discards network drafts even when the next read fails", async () => {
  await withDom(async ({ doc, render, click, input }) => {
    let reads = 0;
    const next = deferred<UpdateNetworkSnapshot>();
    const runtime = {
      network: async () => ++reads === 1 ? { mode: "direct" } as const : next.promise,
      saveNetwork: async () => { throw new Error("unexpected save"); },
    };
    await render(<NetworkSettings key="owner" personId="owner" runtime={runtime} />);
    await click(button(doc, "手动代理"));
    await input(required(doc.querySelector("input")), "http://127.0.0.1:9800");
    await render(<NetworkSettings key="second" personId="second" runtime={runtime} />);
    assert.equal(doc.querySelector("input")?.value, undefined);
    await act(async () => next.reject(new Error("unavailable")));
    assert.equal(doc.querySelector("input"), null);
    assert.equal(doc.querySelector("[data-settings-dirty]")?.getAttribute("data-settings-dirty"), "false");
  });
});

test("a competing network save requires rereading the new policy and never resends the old proxy", async () => {
  await withDom(async ({ doc, render, click }) => {
    let reads = 0;
    const calls: unknown[] = [];
    const runtime = {
      network: async (): Promise<UpdateNetworkSnapshot> => ++reads === 1
        ? { mode: "manual", proxy_url: "http://127.0.0.1:8080" } : { mode: "direct" },
      saveNetwork: async (policy: UpdateNetworkPolicy) => {
        calls.push(policy);
        if (calls.length === 1) throw new Error("maintenance.network.preference_changed");
        return policy;
      },
    };
    await render(<NetworkSettings personId={null} runtime={runtime} />);
    assert.equal(reads, 0);
    await render(<NetworkSettings personId="owner" runtime={runtime} />);
    await click(button(doc, "直连"));
    await click(button(doc, "保存设置"));
    assert.match(doc.body.textContent ?? "", /其他窗口/u);
    assert.equal(doc.querySelector("input"), null);
    await click(button(doc, "放弃修改并重新读取"));
    assert.equal(button(doc, "直连").getAttribute("aria-pressed"), "true");
    await click(button(doc, "使用系统代理"));
    await click(button(doc, "保存设置"));
    assert.deepEqual(calls, [{ mode: "direct" }, { mode: "system" }]);
    assert.match(doc.body.textContent ?? "", /已保存/u);
  });
});

test("progress is live and a timeout or missing signed note is not a GitHub login failure", async () => {
  await withDom(async ({ doc, render, click }) => {
    const pending = deferred<never>();
    let count = 0;
    let navigated = false;
    const runtime = {
      check: async () => {
        if (count++ === 0) return pending.promise;
        if (count === 2) throw new Error("maintenance.update.signed_note_missing");
        if (count === 3) throw new Error("maintenance.network.proxy_invalid");
        if (count === 4) throw new Error("maintenance.network.system_proxy_unavailable");
        throw new Error("maintenance.network.preference_unavailable");
      },
      checkRepair: async () => { throw new Error("maintenance.github.authorization_required"); },
      authorize: async () => { assert.fail("unexpected authorization"); },
      authorizationStatus: async () => ({ active: false, device_code: null }),
      openAuthorizationPage: async () => { assert.fail("unexpected browser request"); },
    };
    await render(<UpdateSettings personId="owner" runtime={runtime} onNetwork={() => { navigated = true; }} />);
    await click(button(doc, "检查升级"));
    assert.ok(doc.querySelector(".update-check-progress .spin"));
    assert.ok(doc.querySelector("[role=timer]"));
    assert.equal(button(doc, "检查升级").disabled, true);
    await act(async () => pending.reject(new Error("maintenance.network.response_timeout")));
    assert.equal(doc.querySelector("[role=timer]"), null);
    assert.match(doc.body.textContent ?? "", /未能读完响应/u);
    assert.doesNotMatch(doc.body.textContent ?? "", /授权 GitHub/u);
    await click(button(doc, "网络设置"));
    assert.ok(navigated);
    await click(button(doc, "检查升级"));
    assert.match(doc.body.textContent ?? "", /缺少签名升级清单/u);
    assert.doesNotMatch(doc.body.textContent ?? "", /授权 GitHub|网络设置/u);
    await click(button(doc, "检查升级"));
    assert.match(doc.body.textContent ?? "", /代理地址不受支持.*网络设置/u);
    assert.doesNotMatch(doc.body.textContent ?? "", /授权 GitHub|签名升级清单/u);
    await click(button(doc, "检查升级"));
    assert.match(doc.body.textContent ?? "", /未自动改为直连.*手动代理或直连/u);
    assert.doesNotMatch(doc.body.textContent ?? "", /授权 GitHub/u);
    assert.ok(button(doc, "网络设置"));
    await click(button(doc, "检查升级"));
    assert.match(doc.body.textContent ?? "", /无法读取本机网络设置/u);
    assert.doesNotMatch(doc.body.textContent ?? "", /授权 GitHub|代理地址不受支持/u);
    await click(button(doc, "检查能否修复当前版本"));
    assert.ok(button(doc, "授权 GitHub"));
    assert.doesNotMatch(doc.body.textContent ?? "", /网络设置/u);
  });
});

test("a lost authorization poll clears the stale device code and resumes polling", async () => {
  await withDom(async ({ doc, render }) => {
    let polls = 0;
    const runtime = {
      check: async (): Promise<never> => assert.fail(),
      checkRepair: async (): Promise<never> => assert.fail(),
      authorize: async () => assert.fail(),
      authorizationStatus: async () => {
        if (++polls === 1) return { active: true, device_code: "fixture-code" };
        if (polls === 2) throw new Error("ipc.unavailable");
        return { active: false, device_code: null };
      },
      openAuthorizationPage: async () => assert.fail(),
    };
    await render(<UpdateSettings personId="owner" runtime={runtime} />);
    assert.match(doc.body.textContent ?? "", /正在重试/u);
    assert.doesNotMatch(doc.body.textContent ?? "", /fixture-code/u);
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 1750)); });
    assert.equal(button(doc, "检查升级").disabled, false);
    assert.doesNotMatch(doc.body.textContent ?? "", /正在重试/u);
  });
});

const web: LlmWorkbenchWebManagementSnapshot = {
  schema_version: "1.0", revision: 6, backend: "deepseek_api", default_limit: 8,
  default_region: "cn-zh", default_safesearch: "strict", default_time_range: "week",
  request_timeout_seconds: 15, credential_ref: null, credential_present: false,
  credential_generation: 0, credential_state: "missing", availability: "dormant",
  unavailable_reason: "required-credential-missing", snapshot_sha256: "fixture",
};

test("search refresh preserves drafts until one save commits policy and credential in sequence", async () => {
  await withDom(async ({ doc, render, input, click }) => {
    const later = deferred<LlmWorkbenchWebManagementSnapshot>();
    let reads = 0;
    let current = web;
    const calls: unknown[] = [];
    const runtime = {
      ...llmWorkbenchRuntime,
      webManagementSnapshot: () => ++reads === 1 ? Promise.resolve(web) : later.promise,
      webManagementApply: async (...args: Parameters<typeof llmWorkbenchRuntime.webManagementApply>) => {
        calls.push(args);
        const [revision, mutation] = args;
        if (mutation.mutation_kind === "replace_policy") {
          const { mutation_kind: _, ...policy } = mutation;
          current = { ...current, ...policy, revision: revision + 1 };
        } else {
          current = { ...current, revision: revision + 1, credential_generation: current.credential_generation + 1,
            credential_present: mutation.mutation_kind === "set_credential" };
        }
        return {
          schema_version: "1.0" as const, operation: "llm.management.web.apply.result" as const,
          disposition: "applied" as const, effect_boundary: "zero-active-rebuild" as const,
          snapshot: current,
        };
      },
    };
    await render(<SearchSection runtime={runtime} refreshToken={0} />);
    await input(required(doc.querySelector<HTMLInputElement>('input[type="number"]')), "12");
    await input(required(doc.querySelector<HTMLInputElement>('input[type="password"]')), "fixture-unsaved-secret");
    await render(<SearchSection runtime={runtime} refreshToken={1} />);
    assert.equal(required(doc.querySelector<HTMLInputElement>('input[type="number"]')).value, "12", "refresh keeps mounted input visible");
    await act(async () => later.resolve({ ...web, revision: 99, default_limit: 3 }));
    assert.equal(required(doc.querySelector<HTMLInputElement>('input[type="number"]')).value, "12");
    assert.equal(required(doc.querySelector<HTMLInputElement>('input[type="password"]')).value, "fixture-unsaved-secret");
    assert.match(doc.body.textContent ?? "", /刷新没有替换未保存/u);
    await click(button(doc, "保存搜索设置"));
    assert.equal(calls.length, 2);
    assert.equal((calls[0] as unknown[])[0], 6, "refresh must not silently advance draft CAS");
    assert.equal((calls[1] as unknown[])[0], 7, "credential write uses the confirmed policy revision");
    assert.equal(required(doc.querySelector<HTMLInputElement>('input[type="number"]')).value, "12");
    assert.equal(required(doc.querySelector<HTMLInputElement>('input[type="password"]')).value, "");
    assert.match(doc.body.textContent ?? "", /搜索设置已保存/u);
    assert.doesNotMatch(doc.body.textContent ?? "", /fixture-unsaved-secret/u);
  });
});

test("registry lazily reads prompt once per source and keeps last directory after failed refresh", async () => {
  await withDom(async ({ doc, render, click }) => {
    let promptReads = 0;
    let failRefresh = true;
    const snapshot = { schema_version: 1, generation: 4, catalog_hash: "a".repeat(64), refreshed_at_unix_ms: 100, sources: [], entries: [{
      entry_id: "module.fixture", kind: "module" as const, source_id: "module.fixture", display_name: "保留目录项", summary: "只读夹具",
      availability: "available" as const, workspace_scope: "personal" as const, exposed_to_beichen: false,
      exposure_configurable: false, provider_modules: [], tool_package_ids: [], operations: [],
    }] };
    const runtime: CapabilityRegistryRuntimePort = {
      snapshot: async () => snapshot,
      refresh: async () => { if (failRefresh) throw new Error("capability_registry.refresh_unavailable"); return snapshot; },
      save: async () => snapshot,
      updateExposure: async () => snapshot,
      promptPreview: async () => { promptReads++; return { content: "完整只读提示", generation: 4, refreshed_at_unix_ms: 100, estimated_tokens: 3, token_estimate_method: "utf8_bytes_div_3_ceiling" }; },
    };
    await render(<CapabilityRegistryView personId={"a".repeat(64)} runtime={runtime} initialSnapshot={snapshot} />);
    assert.equal(promptReads, 0);
    await click(button(doc, "手动刷新"));
    assert.match(doc.body.textContent ?? "", /保留目录项/u);
    assert.match(doc.body.textContent ?? "", /此次操作尚未确认完成/u);
    assert.equal(button(doc, "保存").disabled, true);
    failRefresh = false;
    await click(button(doc, "手动刷新"));
    await click(button(doc, "易辰框架提示词展示"));
    assert.equal(promptReads, 1);
    await click(button(doc, "模块"));
    await click(button(doc, "易辰框架提示词展示"));
    assert.equal(promptReads, 1);
  });
});

test("dependencies show a failed first check honestly and render the next explicit check result", async () => {
  await withDom(async ({ doc, render, click }) => {
    const build = "a".repeat(64);
    const catalog = "b".repeat(64);
    const failed: DependencyCache = {
      schema_version: 1, current_build_id: build, current_catalog_sha256: catalog, stale: true,
      last_success: null, last_error: { attempted_at_ms: 100, code: "maintenance.dependencies.catalog_invalid" },
    };
    const checked: DependencyCache = {
      ...failed, stale: false, last_error: null, last_success: {
        checked_at_ms: 200, build_id: build, catalog_sha256: catalog, scope: "all", managed: [],
        report: { core_ready: true, artifacts: [{ id: "ocr-runtime", kind: "optional_runtime", required_for_core: true,
          state: "satisfied", reason_code: "maintenance.dependencies.files_or_registration_only", declared_version: "3.0.3",
          observed_version: null, packaging_preference: "must_bundle" }] },
      },
    };
    const calls: string[] = [];
    mockIPC((command, args) => {
      const request = (args as { request: { protocol_version: unknown; command: string; command_id: string; trace: unknown;
        payload: { operation: string } } }).request;
      assert.equal(command, "desktop_dependencies");
      assert.equal(request.command, "desktop.dependencies");
      assert.deepEqual(Object.keys(request.payload), ["operation"]);
      calls.push(request.payload.operation);
      return { protocol_version: request.protocol_version, command_id: request.command_id, trace: request.trace,
        outcome: { status: "succeeded", data: request.payload.operation === "job" ? null
          : request.payload.operation === "hiyori_status" ? { state: "missing" }
          : request.payload.operation === "cache" ? failed : checked } };
    });
    await render(<DependencySettings personId={"c".repeat(64)} />);
    assert.deepEqual(calls, ["cache", "job", "hiyori_status"]);
    assert.match(required(doc.querySelector('[role="alert"]')).textContent ?? "", /尚无可用检查记录/u);
    assert.doesNotMatch(doc.body.textContent ?? "", /下方保留|尚未检查依赖/u);
    await click(button(doc, "检查依赖"));
    assert.deepEqual(calls, ["cache", "job", "hiyori_status", "check"]);
    assert.equal(doc.querySelector('[role="alert"]'), null);
    assert.match(required(doc.querySelector('[role="table"]')).textContent ?? "", /文字识别环境.*文件检查通过/u);
  });
});

test("appearance refresh cannot replace a dirty draft or overwrite a newer preference source", async () => {
  await withDom(async ({ doc, render, click }) => {
    const saved: unknown[] = [];
    const onChange = (value: unknown) => saved.push(value);
    await render(<VisualCustomizationSettings personId={"a".repeat(64)} preferences={defaultVisualPreferences} onChange={onChange} />);
    const selector = required(doc.querySelector<HTMLSelectElement>(".color-theme-select select"));
    await act(async () => {
      selector.value = "liuli";
      selector.dispatchEvent(new (required(doc.defaultView).Event)("change", { bubbles: true }));
    });
    const changed = { ...defaultVisualPreferences, surfaces: { ...defaultGlobalVisualSurfaces, taskbar: { ...defaultGlobalVisualSurfaces.taskbar, color: "#123456" } } };
    await render(<VisualCustomizationSettings personId={"a".repeat(64)} preferences={changed} onChange={onChange} />);
    assert.equal(selector.value, "liuli");
    assert.match(doc.body.textContent ?? "", /当前草稿没有被覆盖/u);
    assert.equal(button(doc, "保存外观").disabled, true);
    assert.equal(saved.length, 0);
    await click(button(doc, "重新读取外观"));
    assert.equal(selector.value, "custom");
    assert.match(doc.body.textContent ?? "", /#123456/u);
  });
});

test("a named appearance palette is listed immediately without saving the draft", async () => {
  await withDom(async ({ doc, render, input, click }) => {
    const view = required(doc.defaultView);
    Object.defineProperties(view.HTMLDialogElement.prototype, {
      showModal: { value(this: HTMLDialogElement) { this.open = true; }, configurable: true },
      close: { value(this: HTMLDialogElement) { this.open = false; }, configurable: true },
    });
    const first = "a".repeat(64);
    const second = "b".repeat(64);
    const saved: unknown[] = [];
    const onChange = (value: unknown) => saved.push(value);
    const page = (personId: string) => <VisualCustomizationSettings key={personId} personId={personId} preferences={defaultVisualPreferences} onChange={onChange} />;
    await render(page(first));
    const selector = required(doc.querySelector<HTMLSelectElement>(".color-theme-select select"));
    await act(async () => {
      selector.value = "night";
      selector.dispatchEvent(new view.Event("change", { bubbles: true }));
    });
    const add = required(doc.querySelector<HTMLButtonElement>('[aria-label="新建配色方案"]'));
    await click(add);
    const name = required(doc.querySelector<HTMLInputElement>(".color-palette-dialog[open] input"));
    assert.equal(doc.activeElement, name);
    await click(button(doc, "保存方案"));
    assert.match(required(doc.querySelector(".color-palette-dialog [role=alert]")).textContent ?? "", /请输入方案名称/u);
    await input(name, "夜间阅读");
    await click(button(doc, "保存方案"));
    assert.equal(doc.querySelector(".color-palette-dialog"), null);
    assert.equal(doc.activeElement, add);
    assert.equal(selector.value, "saved:夜间阅读");
    assert.equal(saved.length, 0, "saving the catalogue entry must not apply draft settings");
    await click(button(doc, "保存外观"));
    assert.equal(saved.length, 1);
    await render(page(second));
    assert.equal(doc.querySelector('option[value="saved:夜间阅读"]'), null);
    await render(page(first));
    assert.match(required(doc.querySelector('option[value="saved:夜间阅读"]')).textContent ?? "", /夜间阅读/u);
  });
});

test("OCR policy refresh preserves edits and requires resolving a changed policy baseline", async () => {
  await withDom(async ({ doc, render, input, click }) => {
    const model: LlmWorkbenchOcrModelDescriptor = {
      model_id: "fixture", display_name: "OCR fixture", channel_id: "fixture", model_kind: "lightweight_cpu", availability: "unavailable", device: "cpu",
      engine_version: null, model_revision: null, model_digest_sha256: null, dependency_digest_sha256: null, license_spdx: "Apache-2.0",
      supports_images: true, supports_pdf: false, reason_code: "llm.workbench.ocr.probe_required", detail: "尚未检测",
      config: { config_schema_version: 1, offline_only: true, downloads_allowed: false, default_timeout_ms: 1000, max_timeout_ms: 30000, max_input_bytes: 1024, max_output_bytes: 1024, default_max_rss_bytes: 268435456 },
      policy: { policy_revision: 1, timeout_ms: 1000, max_input_bytes: 1024, max_output_bytes: 1024, max_rss_bytes: 268435456 }, checked_at_unix_ms: 1,
    };
    const onUpdated = () => assert.fail("no implicit probe or write");
    await render(<OcrModelPolicy model={model} runtime={llmWorkbenchRuntime} onUpdated={onUpdated} />);
    await input(required(doc.querySelector<HTMLInputElement>('input[type="number"]')), "2000");
    await render(<OcrModelPolicy model={{ ...model, policy: { ...model.policy, policy_revision: 2, timeout_ms: 1500 } }} runtime={llmWorkbenchRuntime} onUpdated={onUpdated} />);
    assert.equal(required(doc.querySelector<HTMLInputElement>('input[type="number"]')).value, "2000");
    assert.equal(button(doc, "保存并检测").disabled, true);
    await click(button(doc, "重新读取策略"));
    assert.equal(required(doc.querySelector<HTMLInputElement>('input[type="number"]')).value, "1500");
    assert.equal(button(doc, "重新检测").disabled, false);
  });
});

test("forum failed refresh keeps same-owner form drafts and never renders an old workspace", async () => {
  await withDom(async ({ doc, render, input, click }) => {
    const first: ForumOwnerSnapshot = { schema_version: 1, workspace_id: "a".repeat(32), enabled: true, service_enabled: true, content_enabled: true, roles: [], boards: [], tags: [], refreshed_at_unix_ms: 1 };
    const next = deferred<ForumOwnerSnapshot>();
    let fail = true;
    const runtime: ForumOwnerRuntimePort = {
      snapshot: async () => { if (fail) throw new Error("fixture failure"); return next.promise; },
      createBoard: async () => first, createTag: async () => first, mergeBoard: async () => first, setBoardRoles: async () => first,
    };
    await render(<ForumOwnerSettings workspaceId={first.workspace_id} runtime={runtime} initialSnapshot={first} />);
    await input(required(doc.querySelector<HTMLInputElement>('.forum-owner-settings__board-form input')), "未保存的新建名称");
    await click(required(doc.querySelector<HTMLButtonElement>('[aria-label="刷新论坛管理状态"]')));
    assert.equal(required(doc.querySelector<HTMLInputElement>('.forum-owner-settings__board-form input')).value, "未保存的新建名称");
    assert.match(doc.body.textContent ?? "", /已保留上次读取/u);
    fail = false;
    await render(<ForumOwnerSettings workspaceId={"b".repeat(32)} runtime={runtime} />);
    assert.equal(doc.querySelector('.forum-owner-settings__board-form'), null);
    assert.doesNotMatch(doc.body.textContent ?? "", /未保存的新建名称/u);
    await act(async () => next.resolve({ ...first, workspace_id: "b".repeat(32) }));
    assert.equal(required(doc.querySelector<HTMLInputElement>('.forum-owner-settings__board-form input')).value, "");
  });
});

test("diagnostics retain machine codes without publishing exception text, endpoints or keys", () => {
  assert.equal(settingsDiagnosticCode(new Error("llm.workbench.providers.settings_conflict")), "llm.workbench.providers.settings_conflict");
  assert.equal(settingsDiagnosticCode(new Error("key=private https://supplier.invalid")), null);
  assert.equal(settingsDiagnosticCode({ code: "private-supplier-key" }), null);
  assert.equal(renderToStaticMarkup(<SettingsDiagnostic code="private-supplier-key" />), "");
  assert.match(renderToStaticMarkup(<SettingsDiagnostic code="ipc.permission_denied" />), /诊断代码.*ipc\.permission_denied/u);
});
