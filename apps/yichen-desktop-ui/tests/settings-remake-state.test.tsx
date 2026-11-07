import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { CapabilityRegistryView } from "../src/components/settings/capability-registry-view.js";
import { SearchSection, OcrModelPolicy } from "../src/components/settings/llm-workbench-settings.js";
import { SettingsDiagnostic, settingsDiagnosticCode } from "../src/components/settings/settings-diagnostic.js";
import { VersionMaintenanceSettings } from "../src/components/settings/version-maintenance.js";
import { VisualCustomizationSettings } from "../src/components/settings/visual-customization-settings.js";
import { ForumOwnerSettings } from "../src/components/forum/forum-owner-settings.js";
import { defaultGlobalVisualSurfaces, defaultVisualPreferences } from "../src/design/visual-preferences.js";
import { llmWorkbenchRuntime, type LlmWorkbenchOcrModelDescriptor, type LlmWorkbenchWebManagementSnapshot } from "../src/platform/llm-workbench-runtime.js";
import type { CapabilityRegistryRuntimePort } from "../src/platform/capability-registry-runtime.js";
import type { ForumOwnerRuntimePort, ForumOwnerSnapshot } from "../src/platform/forum-owner-runtime.js";
import type { MaintenanceStatus } from "../src/platform/version-maintenance-runtime.js";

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

test("maintenance refresh is one read and does not relabel the installed release as a candidate", async () => {
  await withDom(async ({ doc, render, click }) => {
    const state: MaintenanceStatus = {
      release: { schema_version: 1, version: "0.1.1", build_id: "a".repeat(64), built_at_utc: null, model_assets: null, postgres_major_version: 17 },
      program_root: "I:/fixture/program", data_root: "I:/fixture/data", candidate_root: null, backup_root: null, pending: null,
    };
    const calls: string[] = [];
    mockIPC((_command, args) => {
      const request = (args as { request: { protocol_version: unknown; command_id: string; trace: unknown; payload: { operation: string } } }).request;
      calls.push(request.payload.operation);
      return { protocol_version: request.protocol_version, command_id: request.command_id, trace: request.trace, outcome: { status: "succeeded", data: state } };
    });
    await render(<VersionMaintenanceSettings onPrepareExit={async () => assert.fail("read must never exit")} />);
    assert.deepEqual(calls, ["status"]);
    await click(required(doc.querySelector<HTMLButtonElement>('[aria-label="刷新版本与更新状态"]')));
    assert.deepEqual(calls, ["status", "status"]);
    const source = required(doc.querySelector('.maintenance-source-row'));
    assert.match(source.textContent ?? "", /尚未选择/u);
    assert.doesNotMatch(source.textContent ?? "", /0\.1\.1/u);
  });
});

test("appearance refresh cannot replace a dirty draft or overwrite a newer preference source", async () => {
  await withDom(async ({ doc, render, click }) => {
    const saved: unknown[] = [];
    const onChange = (value: unknown) => saved.push(value);
    await render(<VisualCustomizationSettings personId={"a".repeat(64)} preferences={defaultVisualPreferences} onChange={onChange} />);
    await click(button(doc, "琉璃风"));
    const changed = { ...defaultVisualPreferences, surfaces: { ...defaultGlobalVisualSurfaces, taskbar: { ...defaultGlobalVisualSurfaces.taskbar, color: "#123456" } } };
    await render(<VisualCustomizationSettings personId={"a".repeat(64)} preferences={changed} onChange={onChange} />);
    assert.equal(button(doc, "琉璃风").getAttribute("aria-pressed"), "true");
    assert.match(doc.body.textContent ?? "", /当前草稿没有被覆盖/u);
    assert.equal(button(doc, "保存外观").disabled, true);
    assert.equal(saved.length, 0);
    await click(button(doc, "重新读取外观"));
    assert.equal(button(doc, "默认主题").getAttribute("aria-pressed"), "true");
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
