import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act, type ReactNode } from "react";
import { GeneralSettings, type GeneralSettingsProps } from "../src/components/settings/general-settings.js";
import { defaultGlobalVisualSurfaces, defaultVisualPreferences } from "../src/design/visual-preferences.js";

const { JSDOM } = createRequire(import.meta.url)("jsdom");

const initial: GeneralSettingsProps = {
  personId: "a".repeat(64),
  modeStatus: {
    mode: "personal",
    revision: 1,
    capability_policy: {
      desktop_workspace: true,
      personal_workspace: true,
      workspace_client: true,
      personal_device_service: true,
      personal_browser: true,
      personal_beichen: true,
      circle_service: false,
      member_registration: false,
      server_forum: false,
      service_gateway: false,
    },
  },
  autostart: { enabled: false, launches_in_background: true },
  closePreference: { behavior: "ask" },
  visualPreferences: defaultVisualPreferences,
  modeBusy: false,
  autostartBusy: false,
  closePreferenceBusy: false,
  closePreferenceError: null,
  errors: {},
  onChangeMode: async () => true,
  onChangeAutostart: async () => true,
  onChangeClosePreference: async () => true,
  onChangeVisualPreferences: () => {},
};

function required<T>(value: T | null | undefined): T {
  assert.ok(value != null);
  return value;
}

function deferred<T>() {
  let resolve!: (result: T) => void;
  const promise = new Promise<T>((accept) => { resolve = accept; });
  return { promise, resolve };
}

async function withGeneral(
  body: (view: {
    doc: Document;
    render: (child: ReactNode) => Promise<void>;
    click: (element: HTMLElement) => Promise<void>;
    button: (label: string) => HTMLButtonElement;
    choice: (label: string) => HTMLInputElement;
    dirty: () => boolean;
    pending: () => boolean;
  }) => Promise<void>,
) {
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://settings.invalid/" });
  const doc: Document = dom.window.document;
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({
    window: dom.window,
    document: doc,
    HTMLElement: dom.window.HTMLElement,
    IS_REACT_ACT_ENVIRONMENT: true,
  })) {
    previous.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(required(doc.getElementById("root")));
  try {
    await body({
      doc,
      render: async (child) => { await act(async () => root.render(child)); },
      click: async (element) => { await act(async () => element.click()); },
      button: (label) => required(Array.from(doc.querySelectorAll("button")).find((item) => item.textContent?.trim() === label)),
      choice: (label) => required(Array.from(doc.querySelectorAll("label"))
        .find((item) => item.textContent?.trim() === label)?.querySelector("input")),
      dirty: () => doc.querySelector('[data-settings-dirty="true"]') !== null,
      pending: () => doc.querySelector('[data-settings-pending="true"]') !== null,
    });
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis, key);
      else Object.defineProperty(globalThis, key, descriptor);
    }
  }
}

test("general settings retain a conflicting draft but confirmed leave can unmount and discard it", async () => {
  await withGeneral(async ({ doc, render, click, button, dirty }) => {
    const base = { ...initial, onChangeMode: async () => { assert.fail("draft must never be submitted implicitly"); } };
    await render(<GeneralSettings {...base} />);
    await click(button("混合模式"));
    assert.equal(dirty(), true);

    const incoming = { ...base, modeStatus: { ...base.modeStatus, mode: "server" as const, revision: 2 } };
    await render(<GeneralSettings {...incoming} />);
    assert.equal(button("混合模式").getAttribute("aria-pressed"), "true");
    assert.equal(button("保存设置").disabled, true);
    assert.match(doc.body.textContent ?? "", /当前草稿仍保留/u);

    await render(null);
    await render(<GeneralSettings {...incoming} />);
    assert.equal(button("服务器模式").getAttribute("aria-pressed"), "true");
    assert.equal(dirty(), false);
  });
});

test("general settings preserve operation order and retry only fields without a confirmed result", async () => {
  await withGeneral(async ({ doc, render, click, button, choice, dirty, pending }) => {
    const modeReply = deferred<boolean>();
    const calls: unknown[][] = [];
    const props: GeneralSettingsProps = {
      ...initial,
      onChangeMode: (mode) => { calls.push(["mode", mode]); return modeReply.promise; },
      onChangeAutostart: async (enabled) => { calls.push(["autostart", enabled]); return false; },
      onChangeClosePreference: async (behavior) => { calls.push(["close", behavior]); return true; },
      onChangeVisualPreferences: (visual) => { calls.push(["visual", visual]); },
    };
    await render(<GeneralSettings {...props} />);
    await click(button("混合模式"));
    await click(choice("开机后在后台启动易辰"));
    const close = required(doc.querySelector("select"));
    await act(async () => {
      close.value = "exit";
      close.dispatchEvent(new (required(doc.defaultView).Event)("change", { bubbles: true }));
    });
    await click(choice("减少动态效果"));
    await click(button("保存设置"));
    assert.equal(pending(), true);
    assert.deepEqual(calls, [["mode", "hybrid"]]);

    const visual = {
      ...defaultVisualPreferences,
      surfaces: { ...defaultGlobalVisualSurfaces, taskbar: { ...defaultGlobalVisualSurfaces.taskbar, color: "#123456" } },
    };
    const refreshed: GeneralSettingsProps = {
      ...props, modeStatus: { ...props.modeStatus, mode: "hybrid", revision: 2 }, visualPreferences: visual,
    };
    await render(<GeneralSettings {...refreshed} />);
    await act(async () => modeReply.resolve(true));
    assert.equal(pending(), false);
    assert.match(doc.body.textContent ?? "", /部分设置未确认保存/u);
    assert.deepEqual(calls, [["mode", "hybrid"], ["autostart", true], ["close", "exit"], ["visual", { ...visual, reduceMotion: true }]]);

    await render(<GeneralSettings {...refreshed} closePreference={{ behavior: "exit" }} visualPreferences={{ ...visual, reduceMotion: true }} />);
    assert.equal(dirty(), true);
    await click(button("保存设置"));
    assert.deepEqual(calls.slice(4), [["autostart", true]]);
  });
});

test("an unconfirmed result is not shown as saved or reissued, and an unmounted scope cannot start later writes", async () => {
  await withGeneral(async ({ doc, render, click, button, choice, dirty, pending }) => {
    let modeCalls = 0;
    let laterCalls = 0;
    const laterWrites = async () => { laterCalls++; return true; };
    await render(<GeneralSettings {...initial}
      onChangeMode={async () => { modeCalls++; throw new Error("reply lost"); }} onChangeAutostart={laterWrites} />);
    await click(button("混合模式"));
    await click(choice("开机后在后台启动易辰"));
    await click(button("保存设置"));
    assert.match(doc.body.textContent ?? "", /保存结果未确认/u);
    assert.equal(button("保存设置").disabled, true);
    await click(button("保存设置"));
    assert.equal(modeCalls, 1);
    assert.equal(laterCalls, 0);
    await click(button("放弃修改"));
    assert.equal(dirty(), false);

    const modeReply = deferred<boolean>();
    await render(<GeneralSettings {...initial} onChangeMode={() => modeReply.promise} onChangeAutostart={laterWrites} />);
    await click(button("混合模式"));
    await click(choice("开机后在后台启动易辰"));
    await click(button("保存设置"));
    assert.equal(pending(), true);
    await render(null);
    await act(async () => modeReply.resolve(true));
    assert.equal(laterCalls, 0);
  });
});
