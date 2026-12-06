import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { mockIPC } from "@tauri-apps/api/mocks";
import { act } from "react";
import { SupportLogsControl } from "../src/components/settings/support-logs.js";

const { JSDOM } = createRequire(import.meta.url)("jsdom");

test("support logs export one daily folder by a path-free command and report three domains", async () => {
  const dom = new JSDOM("<!doctype html><div id='root'></div>");
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({
    window: dom.window,
    document: dom.window.document,
    IS_REACT_ACT_ENVIRONMENT: true,
  })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const host = document.getElementById("root");
  assert.ok(host);
  const root = createRoot(host);
  let calls = 0;
  let finish: () => void = () => { assert.fail("no pending export"); };
  mockIPC((command, args) => {
    calls += 1;
    assert.equal(command, "yichen_support_logs_open");
    assert.ok(args !== undefined && typeof args === "object" && "request" in args);
    const request = args.request as Record<string, unknown>;
    assert.equal(request.command, "yichen.support_logs_open");
    assert.deepEqual(request.payload, {});
    return new Promise((resolve) => {
      finish = () => resolve({
        protocol_version: request.protocol_version,
        trace: request.trace,
        command_id: request.command_id,
        outcome: {
          status: "succeeded",
          data: {
            date: "2026-01-02",
            folder: "open_requested",
            yichen: "copied",
            beichen: "not_found",
            workbench: "incomplete",
            yichen_warning_code: "yichen.support_log_day_limit_reached",
            workbench_warning_code: "yichen.support_log_retention_incomplete",
          },
        },
      });
    });
  });
  try {
    await act(async () => root.render(<SupportLogsControl authenticated={false} />));
    const button = host.querySelector("button");
    assert.ok(button?.disabled);
    assert.match(button.textContent ?? "", /导出诊断日志/u);
    await act(async () => button.click());
    assert.equal(calls, 0);
    await act(async () => root.render(<SupportLogsControl authenticated />));
    assert.equal(calls, 0, "opening settings must not automatically open a folder");
    await act(async () => {
      button.click();
      button.click();
    });
    assert.equal(calls, 1);
    assert.ok(button.disabled);
    assert.match(button.textContent ?? "", /正在导出/u);
    await act(async () => finish());
    assert.equal(calls, 1);
    assert.equal(button.disabled, false);
    assert.match(host.textContent ?? "", /本地日期：2026-01-02；快照目录：已请求打开/u);
    assert.match(host.textContent ?? "", /易辰框架：已导出；北辰中枢：未找到当日日志（空文件）；LLM 工作台：已导出有效部分（不完整）/u);
    assert.match(host.textContent ?? "", /易辰框架日志可能不完整/u);
    assert.match(host.textContent ?? "", /LLM 工作台日志可能不完整/u);
  } finally {
    await act(async () => root.unmount());
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
    dom.window.close();
  }
});
