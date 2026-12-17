import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { setImmediate as nextTurn } from "node:timers/promises";
import test from "node:test";
import { act } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import {
  appReducer,
  initialAppState,
  selectForegroundStartup,
} from "../src/app/app-state.js";
import { loadWorkspaceScopedLayout, readPrivateSystemStage } from "../src/app/private-system-startup.js";
import {
  backgroundStartupProgress,
  type BackgroundStartupObservation,
  type BackgroundStartupSnapshot,
  initialBackgroundStartupObservation,
  observeBackgroundStartup,
  parseBackgroundStartupSnapshot,
  summarizeStartup,
} from "../src/app/startup-progress.js";
import { DesktopStartupStatusView } from "../src/ui/desktop-startup-status.js";
import { SystemErrorPage, SystemLoadingPage } from "../src/ui/system-pages.js";

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((complete) => { resolve = complete; });
  return { promise, resolve };
}

const background: BackgroundStartupSnapshot = {
  generation: 3,
  stages: {
    postgres: "ready",
    server_listener: "not_applicable",
    workspace_services: "ready",
    beichen: "ready",
    workbench: "failed",
    personal_listener: "not_applicable",
  },
};

const configurationOnly: BackgroundStartupSnapshot = {
  ...background,
  stages: { ...background.stages, workbench: "configuration_only" },
};

function observeSnapshot(snapshot: BackgroundStartupSnapshot, delayed = false): BackgroundStartupObservation {
  return { snapshot, tracking: true, delayed };
}

test("startup tracks a real sequential workspace read and never finishes a failed layout", async () => {
  const list = deferred<{ entries: { workspace_id: string; is_current: boolean }[] }>();
  const page = deferred<{ workspace_id: string; kind: string }>();
  const observed: string[] = [];
  const observe = (stage: string, status: string) => { observed.push(stage + ":" + status); };
  const result = loadWorkspaceScopedLayout({
    listWorkspaces: () => list.promise,
    loadWorkspacePage: (id) => {
      assert.equal(id, "fixture-workspace");
      return readPrivateSystemStage("workspace_page", () => page.promise, observe);
    },
    layoutIdForWorkspace: (id) => id,
    loadLayout: () => readPrivateSystemStage("layout", () => { throw new Error("fixture layout error"); }, observe),
    observeStartup: observe,
  });
  assert.deepEqual(observed, ["workspace_snapshot:loading"]);
  list.resolve({ entries: [{ workspace_id: "fixture-workspace", is_current: true }] });
  await nextTurn();
  assert.deepEqual(observed, ["workspace_snapshot:loading", "workspace_snapshot:ready", "workspace_page:loading"]);
  page.resolve({ workspace_id: "fixture-workspace", kind: "local_personal" });
  await assert.rejects(result, /private.layout_read_failed/);
  assert.deepEqual(observed.slice(3), ["workspace_page:ready", "layout:loading", "layout:failed"]);
  await assert.rejects(loadWorkspaceScopedLayout({
    listWorkspaces: async () => ({ entries: [] }),
    loadWorkspacePage: async () => assert.fail("page not admitted without an active workspace"),
    layoutIdForWorkspace: (id) => id,
    loadLayout: async () => assert.fail("layout not admitted without an active workspace"),
    observeStartup: observe,
  }), /private.workspace_snapshot_read_failed/);
  assert.deepEqual(observed.slice(6), ["workspace_snapshot:loading", "workspace_snapshot:failed"]);
});

test("a foreground failure keeps observed completion and rejects results from the previous attempt", () => {
  let state = appReducer(initialAppState, {
    type: "startup.bootstrap_read", attempt: 0, stage: "desktop_core", status: "ready",
  });
  state = appReducer(state, {
    type: "startup.bootstrap_read", attempt: 0, stage: "identity", status: "failed",
  });
  state = appReducer(state, { type: "bootstrap.failed", attempt: 0, message: "fixture error" });
  const progress = selectForegroundStartup(state, "pending");
  assert.equal(progress.find(({ id }) => id === "desktop_core")?.status, "ready");
  assert.equal(progress.find(({ id }) => id === "identity")?.status, "failed");
  const html = renderToStaticMarkup(<SystemErrorPage message="fixture error" onRetry={() => {}} progress={progress} />);
  assert.match(html, /加载失败/);
  assert.doesNotMatch(html, /剩余约 0%/);
  state = appReducer(state, { type: "retry" });
  const stale = appReducer(state, {
    type: "startup.bootstrap_read", attempt: 0, stage: "identity", status: "ready",
  });
  assert.equal(stale, state);
  const loading = renderToStaticMarkup(
    <SystemLoadingPage title="启动" detail="连接" progress={selectForegroundStartup(stale, "pending")} />,
  );
  assert.match(loading, /剩余约 100%/);
});

test("a desktop may be usable while a real background failure remains unresolved", () => {
  const observation = observeSnapshot(background);
  const { applicable, ...counts } = summarizeStartup(backgroundStartupProgress(observation));
  assert.deepEqual(counts, {
    planned: 4, ready: 3, waiting: 0, remaining: 25,
  });
  assert.deepEqual(applicable.map(({ id }) => id), [
    "postgres", "workspace_services", "beichen", "workbench",
  ]);
  const html = renderToStaticMarkup(<DesktopStartupStatusView observation={observation} refresh={() => {}} />);
  assert.match(html, /部分后台服务未就绪/);
  assert.match(html, /加载失败/);
  assert.match(html, /北辰中枢/);
  assert.match(html, /对话工作台/);
  assert.match(html, /<progress[^>]*value="3"[^>]*max="4"/);
  assert.match(html, /剩余约 25%/);
  assert.doesNotMatch(html, /已完成加载|不适用|not_applicable|个人设备服务恢复|工作区服务恢复/);
  for (const [status, copy] of [["repair", "修复模式"], ["unavailable", "未就绪"]] as const) {
    const unavailable = observeSnapshot({
      ...background,
      stages: { ...background.stages, beichen: status, workbench: "ready" },
    });
    const markup = renderToStaticMarkup(<DesktopStartupStatusView observation={unavailable} refresh={() => {}} />);
    assert.match(markup, new RegExp(`data-status="${status}"[^>]*>.*<span>${copy}</span>`));
    assert.match(markup, /剩余约 25%/);
    assert.doesNotMatch(markup, /已完成加载/);
  }
  const unread = renderToStaticMarkup(<DesktopStartupStatusView
    observation={initialBackgroundStartupObservation} refresh={() => {}} />);
  assert.match(unread, /后台启动状态待确认/);
  assert.doesNotMatch(unread, /<progress|正在加载|剩余约/);
});

test("configuration-only workbench shows the settings path, not failed or unfinished loading", () => {
  const html = renderToStaticMarkup(<DesktopStartupStatusView
    observation={observeSnapshot(configurationOnly)} refresh={() => {}} />);
  assert.match(html, /工作台已启动，待配置对话模型/);
  assert.match(html, /仅配置模式/);
  assert.match(html, /设置 → 对话工作台 → 默认模型设置 → 对话模型/);
  assert.match(html, /已就绪 3 \/ 4 项 · 1 项待配置/);
  assert.doesNotMatch(html, /加载失败|正在加载|剩余约|已完成加载/);
});

test("background rows describe the observed serial branch without implying that parallel branches wait", () => {
  const observation = observeSnapshot({
    ...background,
    stages: {
      postgres: "ready",
      server_listener: "ready",
      workspace_services: "ready",
      beichen: "loading",
      workbench: "loading",
      personal_listener: "loading",
    },
  });
  const html = renderToStaticMarkup(<DesktopStartupStatusView observation={observation} refresh={() => {}} />);
  assert.match(html, /本机工作区数据库.*工作区服务恢复.*本机组件与服务准备.*北辰中枢.*对话工作台.*共享服务就绪后并行.*个人设备服务恢复.*登录后独立启动/);
  assert.match(html, /后台正在加载/);
  assert.match(html, /剩余约 50%/);
  assert.doesNotMatch(html, /已完成加载/);
});

test("the completion overlay holds once per generation and rejects unconfirmed readiness", async (context) => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>");
  const descriptors = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({
    window: dom.window,
    document: dom.window.document,
    IS_REACT_ACT_ENVIRONMENT: true,
  })) {
    descriptors.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(dom.window.document.getElementById("root")!);
  const ready: BackgroundStartupSnapshot = {
    ...background,
    stages: { ...background.stages, workbench: "ready" },
  };
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const panel = () => dom.window.document.querySelector(".desktop-startup-status");
  const render = (observation: BackgroundStartupObservation, reduceMotion = false) => act(async () => {
    root.render(<DesktopStartupStatusView observation={observation} refresh={() => {}} reduceMotion={reduceMotion} />);
  });
  const tick = (ms: number) => act(async () => { context.mock.timers.tick(ms); });
  try {
    await render(observeSnapshot(configurationOnly));
    const closeHint = '[aria-label="关闭配置提示"]';
    assert.equal(panel()?.querySelector("details")?.open, false);
    await act(async () => panel().querySelector(closeHint).click());
    await render(observeSnapshot({ ...configurationOnly }));
    assert.equal(panel(), null);
    for (const beichen of ["failed", "repair", "loading", "unknown"] as const) {
      await render(observeSnapshot({ ...configurationOnly, stages: { ...configurationOnly.stages, beichen } }));
      assert.ok(panel());
      assert.equal(panel().querySelector(closeHint), null);
    }
    await render(observeSnapshot(ready));
    assert.equal(panel()?.textContent, "已完成加载");
    await tick(1_000);
    await render(observeSnapshot({ ...ready }));
    await tick(999);
    assert.equal(panel()?.dataset.fading, "false");
    await tick(1);
    assert.equal(panel()?.dataset.fading, "true");
    await tick(179);
    assert.equal(panel()?.textContent, "已完成加载");
    await tick(1);
    assert.equal(panel(), null);

    await render(initialBackgroundStartupObservation);
    assert.equal(panel(), null);
    await render(observeSnapshot(ready));
    assert.equal(panel(), null);
    const nextGeneration = ready.generation + 1;
    await render(observeSnapshot({ ...configurationOnly, generation: nextGeneration }));
    assert.ok(panel()?.querySelector(closeHint));
    await render(observeSnapshot({ ...background, generation: nextGeneration }));
    await tick(2_400);
    assert.match(panel()?.textContent ?? "", /加载失败/);

    const next = { ...ready, generation: nextGeneration };
    await render(observeSnapshot(next));
    await tick(2_000);
    assert.equal(panel()?.dataset.fading, "true");
    await render(observeSnapshot(next, true));
    assert.equal(panel()?.dataset.fading, "false");
    assert.match(panel()?.textContent ?? "", /后台启动状态待确认/);
    assert.equal(panel()?.querySelector("progress"), null);
    await tick(2_400);
    assert.ok(panel());
    await render(observeSnapshot(next), true);
    await tick(1_999);
    assert.equal(panel()?.textContent, "已完成加载");
    await tick(1);
    assert.equal(panel(), null);
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [key, descriptor] of descriptors) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  }
});

test("the native summary rejects extra or incorrectly shaped fields", () => {
  assert.deepEqual(parseBackgroundStartupSnapshot(background), background);
  assert.deepEqual(parseBackgroundStartupSnapshot(configurationOnly), configurationOnly);
  assert.equal(parseBackgroundStartupSnapshot({
    ...configurationOnly, stages: { ...configurationOnly.stages, beichen: "configuration_only" },
  }), null);
  assert.equal(parseBackgroundStartupSnapshot({ ...background, person_id: "not a visible field" }), null);
  assert.equal(parseBackgroundStartupSnapshot({
    ...background, stages: { ...background.stages, workbench: false },
  }), null);
  assert.equal(parseBackgroundStartupSnapshot({ ...background, generation: 0 }), null);
});

test("native events can finish the same startup after retry and configuration-only readiness", async () => {
  let current: BackgroundStartupSnapshot = {
    ...background, stages: { ...background.stages, workbench: "loading" },
  };
  let changed: (() => void) | undefined;
  const reports: BackgroundStartupObservation[] = [];
  const watch = observeBackgroundStartup({
    read: async () => parseBackgroundStartupSnapshot(current),
    subscribe: async (listener) => { changed = listener; return () => {}; },
    publish: (observation) => reports.push(observation),
    readWaitMs: 1_000,
  });
  const workbenchStatus = () => reports.at(-1)?.snapshot?.stages.workbench;
  try {
    await nextTurn();
    assert.equal(workbenchStatus(), "loading");
    current = configurationOnly;
    changed?.();
    await nextTurn();
    assert.equal(workbenchStatus(), "configuration_only");
    current = { ...configurationOnly, stages: { ...configurationOnly.stages, workbench: "ready" } };
    changed?.();
    await nextTurn();
    assert.equal(workbenchStatus(), "ready");
    assert.equal(reports.at(-1)?.snapshot?.generation, background.generation);
  } finally {
    watch.dispose();
  }
});

test("observation timeout reports unknown without starting another read or completing work", async () => {
  const read = deferred<BackgroundStartupSnapshot>();
  const delayed = deferred<BackgroundStartupObservation>();
  let reads = 0;
  const watch = observeBackgroundStartup({
    read: () => { reads += 1; return read.promise; },
    subscribe: async () => () => {},
    publish: (observation) => { if (observation.delayed) delayed.resolve(observation); },
    readWaitMs: 5,
  });
  try {
    const rows = backgroundStartupProgress(await delayed.promise);
    assert.ok(rows.every(({ status }) => status === "unknown"));
    assert.equal(summarizeStartup(rows).remaining, 100);
    assert.equal(reads, 1);
  } finally {
    watch.dispose();
    read.resolve(background);
  }
});

test("native startup pulses coalesce in-flight reads and disposal rejects late completions", async () => {
  const initial = deferred<BackgroundStartupSnapshot>();
  const followUp = deferred<BackgroundStartupSnapshot>();
  let changed: (() => void) | undefined;
  let stopped = false;
  let reads = 0;
  const reports: BackgroundStartupObservation[] = [];
  const watch = observeBackgroundStartup({
    read: () => (++reads === 1 ? initial.promise : followUp.promise),
    subscribe: async (callback) => { changed = callback; return () => { stopped = true; }; },
    publish: (report) => reports.push(report),
    readWaitMs: 1_000,
  });
  changed?.();
  changed?.();
  await nextTurn();
  assert.equal(reads, 1);
  initial.resolve(background);
  await nextTurn();
  assert.equal(reads, 2);
  assert.equal(reports.at(-1)?.snapshot?.generation, background.generation);
  watch.dispose();
  const retained = reports.length;
  followUp.resolve({ ...background, generation: 4 });
  await nextTurn();
  assert.equal(reports.length, retained);
  assert.equal(stopped, true);
});
