import assert from "node:assert/strict";
import test from "node:test";

import type { LogicalWindowResize, LogicalWindowSize } from "../src/platform/desktop-window-runtime.js";
import { workbenchPresentationStorage } from "../src/platform/workbench-presentation-storage.js";
import { createWorkbenchResizeSave } from "../src/ui/use-desktop-host-geometry.js";
import type { WindowViewport } from "../src/windows/window-state.js";

const sample = (width: number, height: number, scaleFactor = 1): LogicalWindowSize => ({
  size: { width, height }, scaleFactor,
});

function event(size: LogicalWindowSize, source: LogicalWindowResize["source"] = "resize"): LogicalWindowResize {
  return { ...size, source };
}

test("workbench persists the last normal size exactly after two quiet seconds", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let live = sample(1_200, 800);
  const saved: WindowViewport[] = [];
  const autosave = createWorkbenchResizeSave(live, async () => live, (size) => saved.push(size), () => true);
  autosave.observe(event(live)); // Programmatic restore duplicate.
  t.mock.timers.tick(2_000);
  assert.deepEqual(saved, []);
  live = sample(1_160, 760);
  autosave.observe(event(live));
  t.mock.timers.tick(1_999);
  live = sample(1_100, 720);
  autosave.observe(event(live));
  t.mock.timers.tick(1_999);
  await Promise.resolve();
  assert.equal(saved.length, 0);
  t.mock.timers.tick(1);
  await Promise.resolve();
  assert.deepEqual(saved, [live.size]);
});

test("surface switch cancels both pending debounce and an already issued read", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let active = true;
  let reads = 0;
  let finish!: (value: LogicalWindowSize) => void;
  const saved: WindowViewport[] = [];
  const autosave = createWorkbenchResizeSave(sample(1_200, 800), () => {
    reads += 1;
    return new Promise((resolve) => { finish = resolve; });
  }, (size) => saved.push(size), () => active);
  autosave.observe(event(sample(1_300, 900)));
  t.mock.timers.tick(1_999);
  autosave.cancel();
  t.mock.timers.tick(1);
  assert.equal(reads, 0);
  autosave.observe(event(sample(1_300, 900)));
  t.mock.timers.tick(2_000);
  assert.equal(reads, 1);
  active = false;
  autosave.cancel();
  finish(sample(1_300, 900));
  await Promise.resolve();
  assert.deepEqual(saved, []);
});

test("non-normal, changed-DPI and mismatched late resize observations never replace saved size", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let live: LogicalWindowSize | null = null;
  const saved: WindowViewport[] = [];
  const autosave = createWorkbenchResizeSave(null, async () => live, (size) => saved.push(size), () => true);
  const flush = async () => { t.mock.timers.tick(2_000); await Promise.resolve(); };
  autosave.observe(event(sample(1_920, 1_080)));
  await flush();
  assert.deepEqual(saved, []);
  live = sample(1_400, 800, 1.25);
  autosave.observe(event(live, "scale"));
  autosave.observe(event(live));
  await flush();
  assert.deepEqual(saved, []);
  live = sample(1_260, 720, 1.25);
  autosave.observe(event(sample(1_250, 720, 1.25)));
  await flush();
  assert.deepEqual(saved, []);
  autosave.observe(event(live));
  await flush();
  assert.deepEqual(saved, [live.size]);
});

test("workbench presentation uses an identity-owned sidecar and preserves independently updated fields", (t) => {
  const records = new Map<string, string>();
  const original = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  const storage: Storage = {
    get length() { return records.size; },
    key: (index: number) => [...records.keys()][index] ?? null,
    getItem: (key: string) => records.get(key) ?? null,
    setItem: (key: string, value: string) => { records.set(key, value); },
    removeItem: (key: string) => { records.delete(key); },
    clear: () => records.clear(),
  };
  Object.defineProperty(globalThis, "localStorage", { configurable: true, value: storage });
  t.after(() => {
    if (original === undefined) Reflect.deleteProperty(globalThis, "localStorage");
    else Object.defineProperty(globalThis, "localStorage", original);
  });
  const alice = "a".repeat(64);
  const bob = "b".repeat(64);
  const inspector = { open: false, width: 580 };
  const hostWindow = { width: 1_050, height: 680 };
  assert.equal(workbenchPresentationStorage.save(alice, { inspector }), true);
  assert.equal(workbenchPresentationStorage.save(alice, { hostWindow }), true);
  assert.deepEqual(workbenchPresentationStorage.load(alice), { hostWindow, inspector });
  assert.deepEqual(workbenchPresentationStorage.load(bob), { hostWindow: null, inspector: null });
  assert.equal(workbenchPresentationStorage.save("shared", { hostWindow }), false);
  assert.equal(records.size, 1);
  const key = `yichen.workbench-presentation.v1.${alice}`;
  assert.deepEqual(JSON.parse(records.get(key) ?? "{}"), { version: 1, hostWindow, inspector });
  records.set(key, '{"version":2}');
  assert.deepEqual(workbenchPresentationStorage.load(alice), { hostWindow: null, inspector: null });
  assert.equal(workbenchPresentationStorage.save(alice, { hostWindow }), false);
  assert.equal(records.get(key), '{"version":2}');
});
