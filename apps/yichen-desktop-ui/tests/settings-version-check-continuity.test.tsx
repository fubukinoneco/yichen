import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { act, type ComponentProps, useState } from "react";
import { SettingsContent } from "../src/components/settings/settings-content.js";
import { defaultVisualPreferences } from "../src/design/visual-preferences.js";
import type { AvailableUpdate, DesktopUpdateCheck } from "../src/platform/desktop-update-runtime.js";

type SettingsProps = ComponentProps<typeof SettingsContent>;
type Access = { personId?: string | null; ownerScope?: string | null; canBegin?: boolean };
const settingsProps = {
  assistantName: "Local",
  personalWorkspaceId: "personal-fixture",
  modeStatus: { mode: "personal", revision: 0, capability_policy: {
    desktop_workspace: true, personal_workspace: true, workspace_client: false, personal_device_service: false,
    personal_browser: false, personal_beichen: false, circle_service: false, member_registration: false,
    server_forum: false, service_gateway: false,
  } },
  autostart: null, closePreference: null, visualPreferences: defaultVisualPreferences,
  modeBusy: false, autostartBusy: false, closePreferenceBusy: false, closePreferenceError: null, errors: {},
  onChangeMode: async () => false, onChangeAutostart: async () => false, onChangeClosePreference: async () => false,
  onChangeVisualPreferences() {}, onLoadBeichenFrontend: async () => "", onRefreshAiAppearance() {},
} satisfies Omit<SettingsProps, "section" | "personId" | "onSelectSection">;

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

function offer(notice: string): DesktopUpdateCheck {
  return { installed_version: "0.2.6", release: { status: "available", version: "0.2.7",
    build_id: "b".repeat(64), offer_id: "c".repeat(64), notice, known_risks: [], download_bytes: 1024 } };
}

async function withSettings(reply: (operation: string) => unknown, body: (fixture: {
  render: (access?: Access) => Promise<void>;
  click: (label: string) => Promise<void>;
  button: (label: string) => HTMLButtonElement;
  updates: () => string[];
  handoffs: AvailableUpdate[];
  doc: Document;
}) => Promise<void>) {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://preview.invalid/" });
  const doc: Document = dom.window.document;
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: doc, isTauri: true, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const container = doc.getElementById("root");
  assert.ok(container);
  const root = createRoot(container);
  const calls: string[] = [];
  const handoffs: AvailableUpdate[] = [];
  function Fixture({ personId = "owner", ownerScope = "first-session", canBegin = true }: Access) {
    const [section, select] = useState<SettingsProps["section"]>("update");
    return <SettingsContent {...settingsProps} section={section} personId={personId} updateOwnerScope={ownerScope}
      onSelectSection={select} {...(canBegin ? { onBeginUpgrade: (target: AvailableUpdate) => handoffs.push(target) } : {})} />;
  }
  function button(label: string) {
    const node = [...doc.querySelectorAll("button")].find((candidate) => candidate.textContent?.trim() === label);
    assert.ok(node, `missing button: ${label}`);
    return node;
  }
  try {
    mockIPC(async (command, args) => {
      const { request } = args as { request: { protocol_version: unknown; command: string; command_id: string; trace: unknown;
        payload: { operation: string } } };
      assert.equal(command, "desktop_update");
      assert.equal(request.command, "desktop.update");
      if (request.payload.operation === "backup_list") {
        assert.deepEqual(request.payload, { operation: "backup_list" });
        return { protocol_version: request.protocol_version, command_id: request.command_id, trace: request.trace,
          outcome: { status: "succeeded", data: { listing_id: "local", rows: [] } } };
      }
      calls.push(request.payload.operation);
      const data = await reply(request.payload.operation);
      return { protocol_version: request.protocol_version, command_id: request.command_id, trace: request.trace,
        outcome: { status: "succeeded", data } };
    });
    await body({
      doc, handoffs, button,
      updates: () => calls.filter((call) => call !== "authorization_status"),
      render: async (access = {}) => { await act(async () => root.render(<Fixture {...access} />)); },
      click: async (label) => { await act(async () => button(label).click()); },
    });
  } finally {
    await act(async () => root.unmount());
    clearMocks();
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
}

const noAuthorization = { active: false, device_code: null };

test("local Setup installation distinguishes unavailable online upgrades and repair from current", async () => {
  await withSettings((operation) => {
    if (operation === "authorization_status") return noAuthorization;
    const status = operation === "check" ? "no_signed_successor" : "local_repair_only";
    return { installed_version: "0.2.6", release: { status, version: "0.2.6" } } satisfies DesktopUpdateCheck;
  }, async ({ render, click, doc, updates, handoffs }) => {
    await render();
    await click("检查升级");
    assert.match(doc.body.textContent!, /本机版本比公开版本新/);
    assert.doesNotMatch(doc.body.textContent!, /没有可用的新版本|退出并打开|授权 GitHub/);
    await click("检查能否修复当前版本");
    assert.match(doc.body.textContent!, /不支持在线修复/);
    assert.match(doc.body.textContent!, /安装当前版本时的同一套完整安装包.*修复此版本/);
    assert.doesNotMatch(doc.body.textContent!, /本机版本比公开版本新|退出并打开|授权 GitHub/);
    assert.equal(doc.querySelector('[role="alert"]'), null);
    assert.deepEqual(updates(), ["check", "check_repair"]);
    assert.deepEqual(handoffs, []);
  });
});

test("version checks retain elapsed progress and actionable timeouts across settings navigation", async () => {
  const pending = deferred<DesktopUpdateCheck>();
  let checks = 0;
  await withSettings((operation) => {
    if (operation === "authorization_status") return noAuthorization;
    if (operation === "network_get") return { mode: "direct" };
    if (operation === "check" && ++checks === 1) return pending.promise;
    if (operation === "check" && checks === 2) throw "maintenance.update.signature_missing";
    assert.fail(`unexpected operation: ${operation}`);
  }, async ({ doc, render, click, button, handoffs, updates }) => {
    await render();
    assert.deepEqual(updates(), []);
    await click("检查升级");
    assert.ok(doc.querySelector(".update-check-progress .spin"));
    await click("网络");
    assert.equal(doc.querySelector("[role=timer]"), null);
    await new Promise((resolve) => setTimeout(resolve, 1100));
    await click("更新与修复");
    assert.match(doc.querySelector("[role=timer]")?.textContent ?? "", /已用 [1-9][0-9]* 秒/u);
    assert.equal(button("检查升级").disabled, true);
    assert.equal(button("检查能否修复当前版本").disabled, true);
    await click("检查升级");
    assert.deepEqual(updates(), ["check", "network_get"]);
    await click("网络");
    await act(async () => pending.reject("maintenance.network.response_timeout"));
    assert.doesNotMatch(doc.body.textContent ?? "", /未能读完响应/u);
    await click("更新与修复");
    assert.match(doc.body.textContent ?? "", /未能读完响应.*maintenance\.network\.response_timeout/u);
    assert.equal(doc.querySelector("[role=timer]"), null);
    assert.equal(button("检查升级").disabled, false);
    assert.deepEqual(handoffs, []);
    await click("网络设置");
    await click("更新与修复");
    assert.match(doc.body.textContent ?? "", /未能读完响应/u);
    await click("检查升级");
    assert.match(doc.body.textContent ?? "", /升级清单缺少签名文件.*maintenance\.update\.signature_missing/u);
    assert.doesNotMatch(doc.body.textContent ?? "", /授权 GitHub|未能读完响应|退出并打开升级窗口/u);
    assert.equal(checks, 2);
  });
});

test("a route save discards an older result without replacing or automatically handing off the next check", async () => {
  const previous = deferred<DesktopUpdateCheck>();
  const next = deferred<DesktopUpdateCheck>();
  let checks = 0;
  let saves = 0;
  await withSettings((operation) => {
    if (operation === "authorization_status") return noAuthorization;
    if (operation === "network_get") return { mode: "direct" };
    if (operation === "check") return ++checks === 1 ? previous.promise : next.promise;
    if (operation === "network_set" && ++saves === 1) throw "maintenance.managed.operation_busy";
    if (operation === "network_set") return { mode: "system" };
    assert.fail(`unexpected operation: ${operation}`);
  }, async ({ doc, render, click, button, handoffs }) => {
    await render();
    await click("检查升级");
    await click("网络");
    await click("使用系统代理");
    await click("保存设置");
    assert.match(doc.body.textContent ?? "", /尚未保存.*稍后重试/u);
    await click("保存设置");
    assert.match(doc.body.textContent ?? "", /已保存/u);
    await click("更新与修复");
    assert.equal(doc.querySelector("[role=timer]"), null);
    assert.equal(checks, 1);
    await click("检查升级");
    await act(async () => previous.resolve(offer("discarded old route")));
    assert.equal(button("检查升级").disabled, true);
    assert.doesNotMatch(doc.body.textContent ?? "", /discarded old route/u);
    await click("网络");
    await act(async () => next.resolve(offer("verified on new route")));
    assert.doesNotMatch(doc.body.textContent ?? "", /verified on new route/u);
    await click("更新与修复");
    assert.match(doc.body.textContent ?? "", /verified on new route/u);
    assert.equal(checks, 2);
    assert.equal(handoffs.length, 0);
    await click("退出并打开升级窗口");
    assert.equal(handoffs.length, 1);
    assert.equal(handoffs[0]?.notice, "verified on new route");
  });
});

test("a replaced owner session and a lost handoff permission cannot replay a previous result", async () => {
  const previous = deferred<DesktopUpdateCheck>();
  const next = deferred<DesktopUpdateCheck>();
  await withSettings((operation) => {
    if (operation === "authorization_status") return noAuthorization;
    if (operation === "network_get") return { mode: "direct" };
    if (operation === "check") return previous.promise;
    if (operation === "check_repair") return next.promise;
    assert.fail(`unexpected operation: ${operation}`);
  }, async ({ doc, render, click, button, handoffs, updates }) => {
    await render();
    await click("检查升级");
    await click("网络");
    await render({ personId: "other", ownerScope: "other-session" });
    await click("更新与修复");
    assert.equal(doc.querySelector("[role=timer]"), null);
    await render({ personId: "owner", ownerScope: null });
    assert.equal(button("检查升级").disabled, true);
    await render({ personId: "owner", ownerScope: "renewed-session" });
    await click("检查能否修复当前版本");
    await act(async () => previous.resolve(offer("previous owner's result")));
    assert.doesNotMatch(doc.body.textContent ?? "", /previous owner's result/u);
    assert.match(doc.body.textContent ?? "", /正在检查能否修复当前版本/u);
    await act(async () => next.resolve(offer("renewed owner result")));
    assert.match(doc.body.textContent ?? "", /renewed owner result/u);
    await render({ ownerScope: "renewed-session", canBegin: false });
    await render({ ownerScope: "renewed-session" });
    assert.doesNotMatch(doc.body.textContent ?? "", /renewed owner result|退出并打开修复窗口/u);
    assert.deepEqual(handoffs, []);
    assert.deepEqual(updates(), ["check", "network_get", "network_get", "check_repair"]);
  });
});

test("a restored offer is not shown before checking for an active GitHub authorization", async () => {
  let authorization: unknown = noAuthorization;
  const pending = deferred<{ active: boolean; device_code: string | null }>();
  await withSettings((operation) => {
    if (operation === "authorization_status") return authorization;
    if (operation === "network_get") return { mode: "direct" };
    if (operation === "check") return offer("prior authorization result");
    assert.fail(`unexpected operation: ${operation}`);
  }, async ({ doc, render, click, button, handoffs, updates }) => {
    await render();
    await click("检查升级");
    assert.match(doc.body.textContent ?? "", /prior authorization result/u);
    await click("网络");
    authorization = pending.promise;
    await click("更新与修复");
    assert.equal(button("检查升级").disabled, true);
    assert.doesNotMatch(doc.body.textContent ?? "", /prior authorization result|退出并打开升级窗口/u);
    authorization = { active: true, device_code: "local-fixture-code" };
    await act(async () => pending.resolve({ active: true, device_code: "local-fixture-code" }));
    assert.match(doc.body.textContent ?? "", /local-fixture-code/u);
    assert.doesNotMatch(doc.body.textContent ?? "", /prior authorization result/u);
    await click("网络");
    authorization = noAuthorization;
    await click("更新与修复");
    assert.doesNotMatch(doc.body.textContent ?? "", /local-fixture-code|prior authorization result/u);
    assert.equal(button("检查升级").disabled, false);
    assert.deepEqual(updates(), ["check", "network_get", "network_get"]);
    assert.deepEqual(handoffs, []);
  });
});
