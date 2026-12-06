import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";
import { DependencySettings } from "../src/components/settings/dependencies.js";
import type { DependencyCache, DependencyJob } from "../src/platform/dependencies-runtime.js";

test("settings never offers to retry an unconfirmed install shutdown", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM('<div id="root"></div>');
  const globals = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({
    window: dom.window, document: dom.window.document, IS_REACT_ACT_ENVIRONMENT: true,
  })) {
    globals.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const node = (dom.window.document as Document).getElementById("root")!;
  const root = createRoot(node);
  const cache: DependencyCache = { schema_version: 1, current_build_id: "test-build",
    current_catalog_sha256: null, stale: false, last_success: null, last_error: null };
  const calls: string[] = [];
  let job: DependencyJob = { phase: "failed", code: "maintenance.dependencies.install_shutdown_unconfirmed",
    output: "", output_truncated: false, output_incomplete: true, exit_code: null };
  dom.window.__TAURI_INTERNALS__ = { invoke: async (_: string, { request }: {
    request: { payload: { operation: string }; protocol_version: string; trace: unknown; command_id: string };
  }) => {
    const operation = request.payload.operation;
    calls.push(operation);
    return { protocol_version: request.protocol_version, trace: request.trace, command_id: request.command_id,
      outcome: { status: "succeeded", data: operation === "job" ? job : cache } };
  } };
  const installButton = () => {
    const button = node.querySelector<HTMLButtonElement>(".settings-group:last-child button");
    assert.ok(button);
    return button;
  };
  const mount = (key: string) => act(async () => { root.render(<DependencySettings key={key} personId="test-owner" />); });
  try {
    await mount("unknown");
    assert.deepEqual(calls, ["cache", "job"]);
    assert.equal(installButton().disabled, true);
    assert.match(node.textContent ?? "", /maintenance\.dependencies\.install_shutdown_unconfirmed/u);
    assert.doesNotMatch(node.textContent ?? "", /\u8fdb\u7a0b\u5df2\u9000\u51fa/u);
    await act(async () => installButton().click());
    assert.deepEqual(calls, ["cache", "job"]);

    job = { ...job, code: "maintenance.dependencies.install_timeout_old_environment_preserved", exit_code: 21, output_incomplete: false };
    await mount("confirmed");
    assert.equal(installButton().disabled, false);
    assert.match(node.textContent ?? "", /maintenance\.dependencies\.install_timeout_old_environment_preserved/u);
  } finally {
    await act(async () => root.unmount());
    for (const [key, descriptor] of globals) {
      if (descriptor !== undefined) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
    dom.window.close();
  }
});
