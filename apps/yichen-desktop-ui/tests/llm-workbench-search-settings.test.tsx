import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";
import type {
  LlmWorkbenchRuntimePort,
  LlmWorkbenchWebManagementApplyResult,
  LlmWorkbenchWebManagementSnapshot,
} from "../src/platform/llm-workbench-runtime.js";

const { JSDOM } = createRequire(import.meta.url)("jsdom");
const fixture = (patch: Partial<LlmWorkbenchWebManagementSnapshot> = {}): LlmWorkbenchWebManagementSnapshot => ({
  schema_version: "1.0", revision: 6, backend: "local_no_api", default_limit: 8,
  default_region: "cn-zh", default_safesearch: "strict", default_time_range: "week",
  request_timeout_seconds: 15, credential_ref: null, credential_present: false,
  credential_generation: 0, credential_state: "no-credential", availability: "available",
  unavailable_reason: null, snapshot_sha256: "fixture", ...patch,
});
const deepseek = fixture({ backend: "deepseek_api", credential_ref: "credential:workbench-search",
  credential_present: true, credential_generation: 4, credential_state: "present" });
function required<T>(value: T | null | undefined): T {
  assert.ok(value !== null && value !== undefined);
  return value;
}
function deferred<T>() {
  let resolve!: (value: T) => void, reject!: (error: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

async function harness(initial = fixture()) {
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://preview.invalid/" });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: dom.window.document,
    HTMLElement: dom.window.HTMLElement, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const { SearchSection } = await import("../src/components/settings/llm-workbench-settings.js");
  const { llmWorkbenchRuntime } = await import("../src/platform/llm-workbench-runtime.js");
  const { DesktopRuntimeError } = await import("../src/platform/ipc-client.js");
  const doc = dom.window.document as Document;
  const root = createRoot(required(doc.getElementById("root")));
  let current = initial, reads = 0, nextRead: ReturnType<typeof deferred<LlmWorkbenchWebManagementSnapshot>> | null = null;
  const pending: Array<ReturnType<typeof deferred<LlmWorkbenchWebManagementApplyResult>>> = [];
  const calls: Array<Parameters<LlmWorkbenchRuntimePort["webManagementApply"]>> = [];
  const port: LlmWorkbenchRuntimePort = {
    ...llmWorkbenchRuntime,
    webManagementSnapshot: async () => {
      reads += 1;
      if (nextRead !== null) { const read = nextRead; nextRead = null; return read.promise; }
      return current;
    },
    webManagementApply: async (...args) => {
      calls.push(args);
      const task = deferred<LlmWorkbenchWebManagementApplyResult>();
      pending.push(task);
      return task.promise;
    },
  };
  const button = (text: string) => required([...doc.querySelectorAll("button")].find(item => item.textContent?.includes(text)));
  const radio = (text: string) => required([...doc.querySelectorAll<HTMLInputElement>('input[type="radio"]')]
    .find(item => item.closest("label")?.textContent?.includes(text)));
  const key = () => required(doc.querySelector<HTMLInputElement>('input[type="password"]'));
  const number = () => required(doc.querySelector<HTMLInputElement>('input[type="number"]'));
  const input = async (element: HTMLInputElement, value: string) => {
    await act(async () => {
      required(Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")?.set).call(element, value);
      element.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
    });
  };
  const click = async (element: HTMLElement) => { await act(async () => element.click()); };
  const render = async (token = 0) => { await act(async () => root.render(<SearchSection runtime={port} refreshToken={token} />)); };
  const finish = async (patch: Partial<LlmWorkbenchWebManagementSnapshot> = {}) => {
    const mutation = required(calls.at(-1))[1];
    if (mutation.mutation_kind === "replace_policy") {
      const { mutation_kind: _, ...policy } = mutation;
      current = { ...current, ...policy, credential_ref: policy.backend === "deepseek_api" ? "credential:workbench-search" : null };
    } else {
      const present = mutation.mutation_kind === "set_credential";
      current = { ...current, credential_present: present, credential_generation: current.credential_generation + 1,
        credential_state: present ? "present" : "missing", availability: present ? "available" : "dormant",
        unavailable_reason: present ? null : "required-credential-missing" };
    }
    current = { ...current, revision: current.revision + 1, ...patch };
    await act(async () => required(pending.shift()).resolve({ schema_version: "1.0", operation: "llm.management.web.apply.result",
      disposition: "applied", snapshot: current, effect_boundary: "zero-active-rebuild" }));
  };
  await render();
  return { doc, dom, calls, button, radio, key, number, input, click, render, finish,
    reads: () => reads,
    current: () => current,
    fail: async (code: string | null) => { await act(async () => required(pending.shift()).reject(code === null
      ? new Error("raw-private-error-placeholder") : new DesktopRuntimeError(code, "fixture-trace"))); },
    deferRead: () => { nextRead = deferred<LlmWorkbenchWebManagementSnapshot>(); return nextRead; },
    setCurrent: (value: LlmWorkbenchWebManagementSnapshot) => { current = value; },
    close: async () => {
      await act(async () => root.unmount());
      dom.window.close();
      for (const [name, descriptor] of previous) {
        if (descriptor) Object.defineProperty(globalThis, name, descriptor);
        else Reflect.deleteProperty(globalThis, name);
      }
    },
  };
}

test("selecting DeepSeek immediately exposes an in-memory Key and one save awaits policy then credential CAS", async () => {
  const h = await harness();
  try {
    assert.equal(h.doc.querySelectorAll('input[type="radio"]').length, 2);
    assert.equal(h.radio("360 搜索").checked, true);
    assert.doesNotMatch(h.doc.body.textContent ?? "", /Brave|百度|地区|安全搜索|时间范围/u);
    assert.equal(h.button("保存搜索设置").disabled, true);
    await h.click(h.radio("DeepSeek Search API"));
    assert.equal(h.key().autocomplete, "off");
    assert.equal(h.key().value, "");
    assert.doesNotMatch(h.doc.body.textContent ?? "", /先保存搜索设置|更新凭据/u);
    await h.input(h.number(), "12");
    const secret = "workbench-only-test-placeholder";
    await h.input(h.key(), secret);
    await h.click(h.radio("360 搜索"));
    await h.click(h.radio("DeepSeek Search API"));
    assert.equal(h.key().value, secret, "channel selection must not discard an unsaved Key");
    await h.click(h.button("保存搜索设置"));
    await h.click(h.button("保存搜索设置"));
    assert.equal(h.calls.length, 1);
    assert.deepEqual(h.calls[0], [6, { mutation_kind: "replace_policy", backend: "deepseek_api", default_limit: 12,
      default_region: "cn-zh", default_safesearch: "strict", default_time_range: "week", request_timeout_seconds: 15 }]);
    assert.equal(h.key().disabled, true);
    await h.finish({ credential_generation: 9, availability: "dormant" });
    assert.deepEqual(h.calls[1], [7, { mutation_kind: "set_credential", expected_credential_generation: 9, credential_value: secret }]);
    assert.equal(h.button("保存搜索设置").disabled, true);
    assert.equal(h.key().value, secret, "policy completion must not clear the pending credential");
    assert.doesNotMatch(h.doc.body.textContent ?? "", /搜索设置已保存/u);
    assert.equal(h.reads(), 1, "no refresh may interrupt the two-step save");
    await h.finish();
    assert.equal(h.key().value, "");
    assert.match(h.key().placeholder, /留空保留/u);
    assert.match(h.doc.body.textContent ?? "", /搜索设置已保存/u);
    assert.equal(h.doc.body.textContent?.includes(secret), false);
    assert.equal(h.dom.window.location.href.includes(secret), false);
    assert.equal(h.dom.window.localStorage.length, 0);
    assert.equal(h.dom.window.sessionStorage.length, 0);
  } finally { await h.close(); }
});

for (const present of [false, true]) {
  test(`360 startup with hidden DeepSeek credential ${present ? "reuses" : "reports missing"} a blank Key after the policy reply`, async () => {
    const h = await harness();
    try {
      await h.click(h.radio("DeepSeek Search API"));
      assert.match(h.doc.body.textContent ?? "", /留空保留已保存的密钥；尚未配置时需填写/u);
      await h.click(h.button("保存搜索设置"));
      await h.finish({ credential_present: present, credential_generation: present ? 8 : 0,
        credential_state: present ? "present" : "missing", availability: present ? "available" : "dormant" });
      assert.equal(h.calls.length, 1, "blank Key can never set or clear a dormant credential");
      assert.equal(h.calls[0]?.[1].mutation_kind, "replace_policy");
      if (present) assert.equal(h.doc.querySelector('[role="alert"]'), null);
      else {
        assert.match(h.doc.body.textContent ?? "", /搜索设置已保存，但尚未配置 API Key/u);
        assert.match(h.doc.querySelector('[role="alert"]')?.textContent ?? "", /尚未配置 API Key/u);
        assert.equal(h.radio("DeepSeek Search API").checked, true);
      }
      assert.equal(h.key().value, "");
    } finally { await h.close(); }
  });
}

test("existing DeepSeek uses the same save for rotation, preserves a blank Key, and clears only on explicit confirmation", async () => {
  const h = await harness(deepseek);
  try {
    await h.input(h.number(), "10");
    await h.click(h.button("保存搜索设置"));
    await h.finish();
    assert.equal(h.calls.length, 1);
    assert.equal(h.calls[0]?.[1].mutation_kind, "replace_policy", "blank Key must not set or clear a saved credential");
    await h.input(h.key(), "new-placeholder-key");
    await h.click(h.button("保存搜索设置"));
    assert.deepEqual(h.calls[1], [7, { mutation_kind: "set_credential", expected_credential_generation: 4, credential_value: "new-placeholder-key" }]);
    await h.finish();
    h.dom.window.confirm = () => false;
    await h.click(h.button("清除凭据"));
    assert.equal(h.calls.length, 2);
    h.dom.window.confirm = () => true;
    await h.click(h.button("清除凭据"));
    assert.deepEqual(h.calls[2], [8, { mutation_kind: "clear_credential", expected_credential_generation: 5 }]);
    await h.finish();
    assert.equal(h.button("清除凭据").disabled, true);
    assert.match(h.doc.body.textContent ?? "", /待配置 API Key/u);
  } finally { await h.close(); }
  const local = await harness(deepseek);
  try {
    await local.click(local.radio("360 搜索"));
    await local.click(local.button("保存搜索设置"));
    await local.finish();
    assert.equal(local.calls.length, 1);
    assert.equal(local.calls[0]?.[1].mutation_kind, "replace_policy", "switching to 360 never clears an existing Key");
  } finally { await local.close(); }
});

for (const step of [1, 2]) for (const unknown of [false, true]) {
  test(`save step ${step} ${unknown ? "unknown" : "rejected"} retains drafts without false success or automatic retry`, async () => {
    const h = await harness();
    try {
      await h.click(h.radio("DeepSeek Search API"));
      await h.input(h.key(), "preserved-placeholder-key");
      await h.click(h.button("保存搜索设置"));
      if (step === 2) await h.finish({ credential_generation: 3, availability: "dormant" });
      await h.fail(unknown ? null : "llm.workbench.web.settings_conflict");
      assert.equal(h.calls.length, step);
      assert.equal(h.key().value, "preserved-placeholder-key");
      assert.equal(h.radio("DeepSeek Search API").checked, true);
      assert.doesNotMatch(h.doc.body.textContent ?? "", /raw-private|preserved-placeholder-key/u);
      if (step === 2) assert.match(h.doc.body.textContent ?? "", /搜索设置已保存，但凭据/u);
      else assert.doesNotMatch(h.doc.body.textContent ?? "", /搜索设置已保存/u);
      assert.match(h.doc.body.textContent ?? "", step === 2 ? /设置版本 r7/u : /设置版本 r6/u);
      if (unknown) assert.match(h.doc.body.textContent ?? "", /结果尚未确认/u);
      else assert.doesNotMatch(h.doc.body.textContent ?? "", /结果尚未确认/u);
      assert.equal(h.button("保存搜索设置").disabled, true);
      await h.click(h.button("保存搜索设置"));
      assert.equal(h.calls.length, step);
      h.setCurrent({ ...h.current(), revision: 20, credential_generation: 11 });
      await h.click(h.button("核对保存状态"));
      assert.equal(h.calls.length, step, "reconciliation is read-only, never an automatic retry");
      assert.equal(h.key().value, "preserved-placeholder-key");
      assert.equal(h.button("保存搜索设置").disabled, false);
      assert.match(h.doc.body.textContent ?? "", /设置版本 r20/u);
    } finally { await h.close(); }
  });
}

test("late refreshes cannot replace a dirty draft or a completed save, and unknown rebuild results require reconciliation", async () => {
  const h = await harness(deepseek);
  try {
    const later = h.deferRead();
    await h.render(1);
    await h.input(h.number(), "11");
    await h.input(h.key(), "pending-placeholder-key");
    await act(async () => later.resolve(fixture({ revision: 90, default_limit: 2 })));
    assert.equal(h.number().value, "11");
    assert.equal(h.key().value, "pending-placeholder-key");
    assert.match(h.doc.body.textContent ?? "", /刷新没有替换未保存/u);
    const stale = h.deferRead();
    await h.render(2);
    await h.click(h.button("保存搜索设置"));
    await h.finish();
    await h.finish();
    await h.input(h.key(), "newer-placeholder-key");
    await act(async () => stale.resolve(fixture({ revision: 1 })));
    assert.equal(h.number().value, "11");
    assert.equal(h.key().value, "newer-placeholder-key");
    assert.match(h.doc.body.textContent ?? "", /设置版本 r8/u);
    await h.click(h.button("保存搜索设置"));
    await h.fail("llm.workbench.web.persisted_rebuild_failed");
    assert.match(h.doc.body.textContent ?? "", /结果尚未确认/u);
    assert.equal(h.button("保存搜索设置").disabled, true);
    const count = h.calls.length;
    h.setCurrent({ ...h.current(), revision: 9, credential_generation: 6 });
    await h.click(h.button("核对保存状态"));
    assert.equal(h.calls.length, count);
    assert.equal(h.key().value, "newer-placeholder-key");
    assert.match(h.doc.body.textContent ?? "", /设置版本 r9/u);
  } finally { await h.close(); }
});
