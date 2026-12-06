import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";
import {
  ModelConnectionTestButton,
  modelConnectionTestLabel,
} from "../src/components/settings/model-connection-test.js";
import type { ModelConnectionTestResult } from "../src/platform/llm-workbench-runtime.js";

function required<T>(value: T | null | undefined): T {
  assert.ok(value);
  return value;
}

test("model probe is explicit, saved-only, duplicate-safe and never echoes provider errors", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>");
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({
    window: dom.window,
    document: dom.window.document,
    HTMLElement: dom.window.HTMLElement,
    IS_REACT_ACT_ENVIRONMENT: true,
  })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, {
      configurable: true,
      writable: true,
      value,
    });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(required(dom.window.document.getElementById("root")));
  const calls: string[][] = [];
  let finish: ((result: ModelConnectionTestResult) => void) | undefined;
  const probe = (channel: string, model: string) => {
    calls.push([channel, model]);
    return new Promise<ModelConnectionTestResult>((resolve) => {
      finish = resolve;
    });
  };
  const button = () =>
    dom.window.document.querySelector("button") as HTMLButtonElement;
  try {
    await act(async () =>
      root.render(
        <ModelConnectionTestButton
          channelId="saved"
          modelId="model"
          disabled
          test={probe}
        />,
      ),
    );
    assert.equal(calls.length, 0);
    button().click();
    assert.equal(calls.length, 0);
    await act(async () =>
      root.render(
        <ModelConnectionTestButton
          channelId="saved"
          modelId="model"
          disabled={false}
          test={probe}
        />,
      ),
    );
    assert.equal(calls.length, 0);
    await act(async () => {
      button().click();
      button().click();
    });
    assert.deepEqual(calls, [["saved", "model"]]);
    assert.equal(button().disabled, true);
    assert.match(dom.window.document.body.textContent, /正在测试连接/u);
    await act(async () =>
      required(finish)({
        status: "success",
        code: "connection_ok",
        operation: "chat",
        elapsed_ms: 8,
      }),
    );
    assert.match(
      dom.window.document.body.textContent,
      /连接成功 · chat · 8 ms/u,
    );
    assert.equal(button().disabled, false);
    await act(async () =>
      root.render(
        <ModelConnectionTestButton
          channelId="new"
          modelId="model"
          disabled={false}
          test={async () => {
            throw new Error("private supplier key and endpoint");
          }}
        />,
      ),
    );
    await act(async () => button().click());
    assert.match(dom.window.document.body.textContent, /连接测试失败/u);
    assert.doesNotMatch(
      dom.window.document.body.textContent,
      /private|supplier/u,
    );
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});

test("unsupported, silence transcription and unknown failures are not capability claims", () => {
  assert.match(
    modelConnectionTestLabel({
      status: "unsupported",
      code: "operation_unsupported",
      operation: null,
      elapsed_ms: 0,
    }),
    /尚无/u,
  );
  assert.match(
    modelConnectionTestLabel({
      status: "success",
      code: "connection_ok",
      operation: "speech_to_text",
      elapsed_ms: 1,
    }),
    /连接成功/u,
  );
  assert.equal(
    modelConnectionTestLabel({
      status: "failed",
      code: "raw-secret-error",
      operation: null,
      elapsed_ms: 0,
    }),
    "连接测试失败，请核对渠道配置",
  );
});
