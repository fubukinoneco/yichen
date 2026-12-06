import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { act, type ComponentProps } from "react";
import { SettingsContent } from "../src/components/settings/settings-content.js";
import { defaultVisualPreferences } from "../src/design/visual-preferences.js";
import { workbenchCommandStatusRuntime } from "../src/platform/workbench-command-status.js";
import { snapshot } from "./fixtures/workbench-settings-data.js";

const name = "conversation_framework_engineering_command_status";
const status = {
  protocol: "yichen.windows-command-sandbox.elevated.v1",
  codex_commit: "092d3acd6bec3e3a14bdc7e7a2810ab628ab759d",
  state: "not_installed",
  reason: "command_helper_not_packaged",
};

test("settings only expose command status through an explicit browser port or the existing native default", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "http://127.0.0.1:12345/" });
  const doc = dom.window.document as Document;
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({ window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true, isTauri: false })) {
    previous.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const container = doc.getElementById("root");
  assert.ok(container);
  const react = createRoot(container);
  const calls: Array<[string, string, unknown]> = [];
  const props: ComponentProps<typeof SettingsContent> = {
    section: "llm", personId: "0".repeat(64), personalWorkspaceId: null, assistantName: "Local",
    modeStatus: { mode: "personal", revision: 0, capability_policy: {
      desktop_workspace: false, personal_workspace: false, workspace_client: false, personal_device_service: false,
      personal_browser: false, personal_beichen: false, circle_service: false, member_registration: false,
      server_forum: false, service_gateway: false,
    } },
    autostart: null, closePreference: null, visualPreferences: defaultVisualPreferences,
    modeBusy: false, autostartBusy: false, closePreferenceBusy: false, closePreferenceError: null, errors: {},
    onChangeMode: async () => false, onChangeAutostart: async () => false, onChangeClosePreference: async () => false,
    onChangeVisualPreferences() {}, onLoadBeichenFrontend: async () => "", onRefreshAiAppearance() {}, onSelectSection() {},
  };
  try {
    mockIPC((command, args) => {
      assert.ok(args !== null && typeof args === "object" && "request" in args);
      const request = args.request as {
        protocol_version: { major: number; minor: number }; command_id: string;
        trace: { trace_id: string; span_id: string }; command: string; payload: unknown;
      };
      const data = command === name ? status : command === "llm_workbench_control_snapshot" ? snapshot : null;
      calls.push([command, request.command, request.payload]);
      return { protocol_version: request.protocol_version, command_id: request.command_id, trace: request.trace,
        outcome: { status: "succeeded", data } };
    });
    await act(async () => react.render(<SettingsContent {...props} />));
    const tools = [...container.querySelectorAll("button")].find((button) => button.textContent === "工具与扩展");
    assert.ok(tools);
    await act(async () => tools.click());
    const refresh = container.querySelector<HTMLButtonElement>('[aria-label="刷新命令隔离状态"]');
    assert.ok(refresh);
    assert.equal(refresh.disabled, true);
    assert.match(container.textContent ?? "", /未能读取命令隔离状态 · 命令不可用/u);
    assert.deepEqual(calls.filter(([command]) => command.startsWith("conversation_framework_engineering_command_")), []);

    calls.length = 0;
    await act(async () => react.render(<SettingsContent {...props} workbenchCommandStatusRuntime={workbenchCommandStatusRuntime} />));
    const read = [name, "conversation.framework.engineering.command.status", {}];
    assert.deepEqual(calls, [read]);
    assert.equal(refresh.disabled, false);
    assert.match(container.textContent ?? "", /尚未安装 · 命令不可用/u);
    await act(async () => refresh.click());
    assert.deepEqual(calls, [read, read]);

    Object.defineProperty(globalThis, "isTauri", { value: true });
    calls.length = 0;
    await act(async () => react.render(<SettingsContent {...props} />));
    // The equivalent runtime is retained, so switching to the native default does not issue a redundant read.
    assert.deepEqual(calls, []);
    await act(async () => refresh.click());
    assert.deepEqual(calls, [read]);
  } finally {
    await act(async () => react.unmount());
    clearMocks();
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  }
});
