import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";
import { ToolsSection } from "../src/components/settings/llm-workbench/tools.js";
import { checkedWorkbenchCommandStatus, createWorkbenchCommandStatusRuntime } from "../src/platform/workbench-command-status.js";
import { llmWorkbenchRuntime } from "../src/platform/llm-workbench-runtime.js";

const identity = {
  protocol: "yichen.windows-command-sandbox.elevated.v1",
  codex_commit: "092d3acd6bec3e3a14bdc7e7a2810ab628ab759d",
} as const;
const absent = { ...identity, state: "not_installed", reason: "command_helper_not_packaged" };
const ready = { ...identity, state: "available", reason: "machine_installation_ready" };

test("command status uses only the private read with fixed identity and does not pass raw environment fields", async () => {
  const calls: unknown[] = [];
  const port = createWorkbenchCommandStatusRuntime(async (...args) => {
    calls.push(args);
    return { ...absent, path: "C:\\owner\\credentials", account: "owner" };
  });
  assert.deepEqual(await port.read(), absent);
  assert.deepEqual(calls, [["conversation_framework_engineering_command_status", "conversation.framework.engineering.command.status", {}]]);
  assert.deepEqual(checkedWorkbenchCommandStatus(ready), ready);
  for (const invalid of [{ ...ready, reason: absent.reason }, { ...absent, reason: ready.reason }, { ...ready, codex_commit: "unknown" },
    { ...absent, state: "failed" },
    { ...absent, reason: "C:\\owner" }, { ...absent, protocol: "public" }, { ...absent, state: "installing" }]) {
    assert.throws(() => checkedWorkbenchCommandStatus(invalid));
  }
});

test("MXC status has its own pinned identity and never impersonates legacy machine setup", () => {
  const mxc = { protocol: "yichen.windows-command-sandbox.codex-mxc.v1",
    codex_commit: "4ca5e9756092085ab0e250a8e69598d226446a94" };
  const available = { ...mxc, state: "available", reason: "codex_mxc_ready" };
  const unavailable = { ...mxc, state: "failed", reason: "codex_mxc_unavailable" };
  assert.deepEqual(checkedWorkbenchCommandStatus(available), available);
  assert.deepEqual(checkedWorkbenchCommandStatus(unavailable), unavailable);
  assert.throws(() => checkedWorkbenchCommandStatus({ ...available, reason: ready.reason }));
  assert.throws(() => checkedWorkbenchCommandStatus({ ...available, codex_commit: identity.codex_commit }));
});

test("tool-only status refreshes on demand, ignores late reads, and failures do not block the catalog", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/" });
  const doc = dom.window.document as Document;
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const container = doc.getElementById("root");
  assert.ok(container);
  const react = createRoot(container);
  let reads = 0;
  let catalogReads = 0;
  const pending: { resolve: (value: unknown) => void; reject: (cause: unknown) => void }[] = [];
  const commandStatus = createWorkbenchCommandStatusRuntime(async () => {
    reads += 1;
    return new Promise((resolve, reject) => pending.push({ resolve, reject }));
  });
  const runtime = { ...llmWorkbenchRuntime, managedCatalogSnapshot: async () => {
    catalogReads += 1;
    throw new Error("catalog temporarily unavailable");
  } };
  const render = (page: "tools" | "skills" | "mcp", visible = true, native = true) =>
    act(async () => react.render(<ToolsSection page={page} visible={visible} refreshToken={0}
      runtime={runtime} {...(native ? { commandStatus } : {})} />));
  const refresh = () => {
    const button = doc.querySelector<HTMLButtonElement>('button[aria-label="刷新命令隔离状态"]');
    assert.ok(button);
    return button;
  };
  try {
    await render("skills");
    assert.equal(reads, 0);
    await render("tools");
    assert.equal(reads, 1);
    assert.equal(refresh().disabled, true);
    await act(async () => pending[0]?.resolve({ ...identity, state: "authorization_required", reason: "machine_setup_not_enabled_in_this_artifact" }));
    assert.match(container.textContent ?? "", /尚未获得安装授权 · 命令不可用/u);
    assert.equal(catalogReads, 1, "status does not reload or change the catalog");
    await act(async () => refresh().click());
    assert.equal(reads, 2);
    await render("mcp");
    await act(async () => pending[1]?.resolve(ready));
    assert.doesNotMatch(container.textContent ?? "", /命令隔离状态|已就绪/u);

    await render("tools");
    await act(async () => pending[2]?.reject(new Error("C:\\private\\machine-status")));
    assert.match(container.textContent ?? "", /未能读取命令隔离状态 · 命令不可用/u);
    assert.doesNotMatch(container.textContent ?? "", /尚未安装|private/u);
    await act(async () => refresh().click());
    await act(async () => pending[3]?.resolve(ready));
    assert.match(container.textContent ?? "", /已就绪/u);
    assert.doesNotMatch(container.textContent ?? "", /命令不可用/u);
    assert.equal(catalogReads, 1);
    await render("tools", false);
    assert.doesNotMatch(container.textContent ?? "", /命令隔离状态/u);
    await render("tools", true, false);
    assert.equal(reads, 4, "absent native port does not poll or fabricate an installation state");
    assert.equal(refresh().disabled, true);
    assert.match(container.textContent ?? "", /未能读取命令隔离状态 · 命令不可用/u);
  } finally {
    await act(async () => react.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});
