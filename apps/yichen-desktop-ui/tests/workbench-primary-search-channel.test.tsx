import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";
import type { BeichenSearchChannels, BeichenSearchMutation } from "../src/platform/beichen-channels-runtime.js";
import { llmWorkbenchRuntime } from "../src/platform/llm-workbench-runtime.js";
import { snapshot } from "./fixtures/workbench-settings-data.js";

const { JSDOM } = createRequire(import.meta.url)("jsdom");
const fixture: BeichenSearchChannels = {
  schema_version: "2.0", revision: 7,
  primary: { beichen: "local_no_api", workbench: "local_no_api" },
  channels: [
    { channel_id: "local_no_api", enabled: true, default_limit: 5, request_timeout_seconds: 10,
      credential_present: false, availability: "available" },
    { channel_id: "deepseek_api", enabled: true, default_limit: 8, request_timeout_seconds: 24,
      credential_present: true, availability: "available" },
  ],
};

async function harness({ badReceipt = false, firstRefreshFails = false } = {}) {
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://settings.invalid/" });
  const doc = dom.window.document as Document;
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: doc,
    HTMLElement: dom.window.HTMLElement, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const { LlmWorkbenchSettingsPanel } = await import("../src/components/settings/llm-workbench-settings.js");
  const root = createRoot(doc.getElementById("root")!);
  const mutations: Array<[number, BeichenSearchMutation]> = [];
  let current = fixture, refreshes = 0, statusReads = 0;
  const runtime = {
    searchSnapshot: async () => current,
    searchApply: async (revision: number, mutation: BeichenSearchMutation) => {
      mutations.push([revision, mutation]);
      assert.equal(mutation.mutation_kind, "set_primary");
      if (mutation.mutation_kind !== "set_primary") return current;
      current = { ...current, revision: current.revision + 1, primary: {
        ...current.primary, workbench: mutation.channel_id,
        ...(badReceipt ? { beichen: "deepseek_api" as const } : {}),
      } };
      return current;
    },
  };
  const status = () => ({ status: "ready" as const, catalog_revision: 1, catalog_sha256: "a".repeat(64),
      search_revision: current.revision, refreshed_at_unix_ms: 1, stale: false });
  const channelCache = { status: async () => { statusReads++; return status(); }, refresh: async () => {
    refreshes++;
    if (refreshes === 1 && firstRefreshFails) throw new Error("private-fixture-do-not-display");
    return status();
  } };
  await act(async () => root.render(<LlmWorkbenchSettingsPanel initialSnapshot={snapshot} searchRuntime={runtime} channelCache={channelCache}
    runtime={{ ...llmWorkbenchRuntime, snapshot: async () => snapshot, apply: async () => assert.fail("saving search must not change control") }} />));
  const select = () => doc.querySelector<HTMLSelectElement>("[data-workbench-primary-search] select")!;
  const button = (text: string) => [...doc.querySelectorAll("button")].find(item => item.textContent?.includes(text))!;
  return {
    doc, mutations, button, select, refreshes: () => refreshes, completed: () => statusReads - 1,
    async choose() { await act(async () => {
      select().value = "deepseek_api";
      select().dispatchEvent(new dom.window.Event("change", { bubbles: true }));
    }); },
    async click(text: string) { await act(async () => button(text).click()); },
    async close() {
      await act(async () => root.unmount());
      dom.window.close();
      for (const [name, descriptor] of previous) {
        if (descriptor) Object.defineProperty(globalThis, name, descriptor);
        else Reflect.deleteProperty(globalThis, name);
      }
    },
  };
}

test("Workbench primary selects only its own shared channel and retries a refresh without resubmitting the preference", async () => {
  const h = await harness({ firstRefreshFails: true });
  try {
    assert.equal(h.select().value, "local_no_api");
    assert.equal(h.doc.querySelector('input[type="password"]'), null);
    assert.equal(h.button("保存本页设置").disabled, true);
    await h.choose();
    await h.click("保存本页设置");
    assert.deepEqual(h.mutations, [[7, { mutation_kind: "set_primary", consumer: "workbench", channel_id: "deepseek_api" }]]);
    assert.equal(h.select().value, "deepseek_api");
    assert.equal(h.refreshes(), 1);
    assert.match(h.doc.body.textContent ?? "", /已保存，但工作台快照刷新尚未确认/u);
    assert.doesNotMatch(h.doc.body.textContent ?? "", /private-fixture/u);
    await h.click("重试刷新工作台");
    assert.equal(h.mutations.length, 1);
    assert.equal(h.refreshes(), 2);
    assert.equal(h.completed(), 1);
    assert.match(h.doc.body.textContent ?? "", /工作台快照已刷新/u);
  } finally { await h.close(); }
});

test("Workbench primary does not publish an unknown receipt that also changes Beichen's selection", async () => {
  const h = await harness({ badReceipt: true });
  try {
    await h.choose();
    await h.click("保存本页设置");
    assert.equal(h.mutations.length, 1);
    assert.equal(h.refreshes(), 0);
    assert.equal(h.select().value, "deepseek_api");
    assert.equal(h.button("保存本页设置").disabled, true);
    assert.match(h.doc.body.textContent ?? "", /尚未确认/u);
  } finally { await h.close(); }
});
