import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { test } from "node:test";
import { act } from "react";
import type { ProjectPluginSkillLimit } from "../src/platform/project-plugin-skill-limit.js";
import { ProjectPluginSkillLimitSetting } from "../src/components/settings/llm-workbench/project-plugin-skill-limit.js";

test("an unknown save never grants another Skill or replays; a read reconciles the setting", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>");
  const doc: Document = dom.window.document;
  const keys = ["window", "document", "IS_REACT_ACT_ENVIRONMENT"];
  const old = new Map(keys.map(key => [key, Object.getOwnPropertyDescriptor(globalThis, key)]));
  for (const [key, value] of Object.entries({ window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true }))
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  const { createRoot } = await import("react-dom/client");
  const host = doc.getElementById("root")!;
  const root = createRoot(host);
  let current: ProjectPluginSkillLimit = { limit: 1, minimum: 1, maximum: 8, revision: 0 };
  const writes: number[][] = [];
  let reads = 0;
  try {
    const runtime = {
      read: async () => { reads++; return current; },
      write: async (limit: number, revision: number): Promise<ProjectPluginSkillLimit> => {
        writes.push([limit, revision]); current = { ...current, limit, revision: revision + 1 };
        throw Error("reply_lost");
      },
    };
    await act(async () => root.render(<ProjectPluginSkillLimitSetting runtime={runtime} />));
    const input = host.querySelector("input")!;
    assert.equal(input.value, "1");
    const save = host.querySelector<HTMLButtonElement>('[title="保存绑定上限"]')!;
    assert.ok(save.disabled);
    await act(async () => {
      Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")!.set!.call(input, "2");
      input.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
    });
    assert.equal(save.disabled, false);
    await act(async () => save.click());
    assert.match(host.querySelector('[role="alert"]')?.textContent ?? "", /未能确认/);
    const reconcile = host.querySelector("button")!;
    await act(async () => reconcile.click());
    assert.equal(host.querySelector("input")!.value, "2");
    assert.deepEqual(writes, [[2, 0]]);
    assert.equal(reads, 2);
  } finally {
    await act(async () => root.unmount());
    for (const key of keys) {
      const before = old.get(key);
      if (before) Object.defineProperty(globalThis, key, before); else Reflect.deleteProperty(globalThis, key);
    }
    dom.window.close();
  }
});
