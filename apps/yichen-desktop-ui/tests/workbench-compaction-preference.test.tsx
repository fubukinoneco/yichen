import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";
import { CompactionPreferenceSettings } from "../src/components/settings/llm-workbench/compaction-preference.js";
import { createCompactionPreferenceRuntime } from "../src/platform/workbench-compaction-preference.js";

test("compaction uses private commands and confirms the saved value and revision", async () => {
  const calls: unknown[] = [];
  const runtime = createCompactionPreferenceRuntime(async (name, operation, payload) => {
    calls.push({ name, operation, payload });
    return operation.endsWith(".get") ? { retain_percent: 15, revision: 0 }
      : { retain_percent: 20, max_output_tokens: 18000, revision: 1 };
  });
  assert.deepEqual(await runtime.read(), { retain_percent: 15, max_output_tokens: 32000, revision: 0 });
  assert.deepEqual(await runtime.write(20, 18000, 0), { retain_percent: 20, max_output_tokens: 18000, revision: 1 });
  assert.deepEqual(calls, [
    { name: "conversation_framework_compaction_preferences_get", operation: "conversation.framework.compaction.preferences.get", payload: {} },
    { name: "conversation_framework_compaction_preferences_set", operation: "conversation.framework.compaction.preferences.set",
      payload: { retain_percent: 20, max_output_tokens: 18000, expected_revision: 0 } },
  ]);
  await assert.rejects(createCompactionPreferenceRuntime(async () => ({ retain_percent: 0, revision: 1 })).read());
  await assert.rejects(createCompactionPreferenceRuntime(async () => ({ retain_percent: 20, revision: 1 })).write(20, 32000, 0));
  await assert.rejects(createCompactionPreferenceRuntime(async () => ({ retain_percent: 20, max_output_tokens: 18000, revision: 4 }))
    .write(20, 18000, 0));
});

test("invalid retention cannot be saved and an unconfirmed write is read back, not retried", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<div id='root'></div>");
  const original = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({ window: dom.window, document: dom.window.document, IS_REACT_ACT_ENVIRONMENT: true })) {
    original.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { value, configurable: true, writable: true });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(dom.window.document.getElementById("root")!);
  let count = 0;
  let current = { retain_percent: 15, max_output_tokens: 32000, revision: 0 };
  try {
    await act(async () => root.render(<CompactionPreferenceSettings refreshToken={0} runtime={{
      read: async () => current,
      write: async (retain_percent, max_output_tokens, revision) => {
        assert.equal(revision, 0);
        count += 1;
        current = { retain_percent, max_output_tokens, revision: 1 };
        throw new Error("reply_lost");
      },
    }} />));
    const input = dom.window.document.querySelector("input")!;
    const output = dom.window.document.querySelectorAll("input")[1]!;
    const submit = dom.window.document.querySelector("button[type=submit]")!;
    const change = (field: HTMLInputElement, value: string) => act(async () => {
      Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")?.set?.call(field, value);
      field.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
    });
    const retentionHelp = input.closest("label")?.querySelector("small")?.textContent ?? "";
    assert.match(retentionHelp, /软目标，默认 15%.*直接工作台对话按实际被替换的历史正文 UTF-8 字节数计算，不计 JSON 包装和转义开销/u);
    assert.match(retentionHelp, /其他交互对话仍按压缩前的整包输入估算/u);
    assert.equal(input.value, "15");
    assert.equal(output.value, "32000");
    await change(input, "101");
    assert.equal(submit.disabled, true);
    await change(input, "20");
    await change(output, "0");
    assert.equal(submit.disabled, true);
    await change(output, "18000");
    assert.equal(submit.disabled, false);
    await act(async () => submit.click());
    assert.equal(count, 1);
    assert.equal(input.disabled, true);
    assert.equal(submit.disabled, true);
    assert.ok(dom.window.document.querySelector("[role=alert]")?.textContent.includes("保存结果未确认"));
    await act(async () => dom.window.document.querySelector("button[type=button]")!.click());
    assert.equal(input.value, "20");
    assert.equal(output.value, "18000");
    assert.equal(input.disabled, false);
    assert.equal(submit.disabled, true);
    assert.equal(count, 1);
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [key, descriptor] of original) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis, key);
      else Object.defineProperty(globalThis, key, descriptor);
    }
  }
});
