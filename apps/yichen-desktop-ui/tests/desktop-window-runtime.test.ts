import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { DesktopWindowLayoutCoordinator, desktopWindowRuntime } from "../src/platform/desktop-window-runtime.js";
import { useDesktopHostGeometry } from "../src/ui/use-desktop-host-geometry.js";
import { initialWindowManagerState, windowReducer, type WindowAction } from "../src/windows/window-state.js";

type NativeLayoutStage = "resizable" | "scale" | "size";

function createNativeLayoutHarness() {
  const operations: string[] = [];
  const physical = {
    resizable: false,
    uiScale: 1,
    hostWindowSize: { width: 900, height: 600 },
  };
  const hooks: {
    afterApply: (stage: NativeLayoutStage) => Promise<void>;
  } = { afterApply: async () => {} };
  const coordinator = new DesktopWindowLayoutCoordinator({
    setResizable: async (resizable) => {
      operations.push(`resizable:${resizable}`);
      physical.resizable = resizable;
      await hooks.afterApply("resizable");
    },
    setUiScale: async (scale) => {
      operations.push(`scale:${scale}`);
      physical.uiScale = scale;
      await hooks.afterApply("scale");
    },
    restoreLogicalSize: async (size) => {
      operations.push(`size:${size.width}x${size.height}`);
      physical.hostWindowSize = { ...size };
      await hooks.afterApply("size");
    },
  });
  return { coordinator, operations, physical, hooks };
}

function deferred() {
  let resolve!: () => void;
  const promise = new Promise<void>((finish) => {
    resolve = finish;
  });
  return { promise, resolve };
}

test("editing host resize observations do not reapply native controls", async () => {
  const { coordinator, operations, physical } = createNativeLayoutHarness();
  const layout = {
    surfaceKey: "desktop-one",
    resizable: true,
    uiScale: 1,
    restoreSize: null,
  };
  assert.equal(await coordinator.apply(layout, () => true), true);
  for (const hostWindowSize of [
    { width: 1200, height: 800 },
    { width: 1200, height: 900 },
    { width: 900, height: 600 },
  ]) {
    physical.hostWindowSize = hostWindowSize;
    assert.equal(await coordinator.apply(layout, () => true), true);
    assert.deepEqual(physical.hostWindowSize, hostWindowSize);
  }
  assert.equal(
    await coordinator.apply(
      { ...layout, restoreSize: { width: 1600, height: 1000 } },
      () => false,
    ),
    false,
  );
  assert.equal(await coordinator.apply(layout, () => true), true);
  assert.deepEqual(operations, ["resizable:true", "scale:1"]);
});

test("scale changes and locked size changes retain the native application order", async () => {
  const { coordinator, operations, physical } = createNativeLayoutHarness();
  const layout = {
    surfaceKey: "desktop-one",
    resizable: true,
    uiScale: 1,
    restoreSize: null,
  };
  assert.equal(await coordinator.apply(layout, () => true), true);
  assert.equal(
    await coordinator.apply({ ...layout, uiScale: 1.25 }, () => true),
    true,
  );
  const locked = {
    ...layout,
    resizable: false,
    uiScale: 1.25,
    restoreSize: { width: 1200, height: 800 },
  };
  assert.equal(await coordinator.apply(locked, () => true), true);
  const taller = { ...locked, restoreSize: { width: 1200, height: 900 } };
  assert.equal(await coordinator.apply(taller, () => true), true);
  assert.equal(await coordinator.apply(taller, () => true), true);
  assert.deepEqual(physical, { resizable: false, uiScale: 1.25, hostWindowSize: taller.restoreSize });
  assert.deepEqual(operations, [
    "resizable:true",
    "scale:1",
    "resizable:true",
    "scale:1.25",
    "resizable:false",
    "scale:1.25",
    "size:1200x800",
    "resizable:false",
    "scale:1.25",
    "size:1200x900",
  ]);
});

test("saving while maximized locks the host without restoring normal bounds", async (t) => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM('<div id="root"></div>');
  const globals = { window: dom.window, document: dom.window.document, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.keys(globals).map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
  Object.assign(globalThis, globals);
  const root = createRoot(dom.window.document.getElementById("root"));
  t.after(async () => {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  });
  let maximized = false;
  const operations: string[] = [];
  t.mock.method(desktopWindowRuntime, "isMaximized", async () => maximized);
  t.mock.method(desktopWindowRuntime, "setResizable", async (value: boolean) => { operations.push(`resize:${value}`); });
  t.mock.method(desktopWindowRuntime, "restoreLogicalSize", async () => { operations.push("restore"); });
  let manager = initialWindowManagerState;
  const dispatch = () => {};
  function Host() {
    useDesktopHostGeometry({
      manager, dispatch, workbench: false, desktopViewportAvailable: false,
      workspaceId: "local", personId: "test", workbenchOwnerId: null, workbenchSaveEnabled: false,
    });
    return null;
  }
  const apply = async (action: WindowAction) => {
    manager = windowReducer(manager, action);
    await act(async () => root.render(createElement(Host)));
  };
  await act(async () => root.render(createElement(Host)));
  assert.deepEqual(operations.splice(0), ["resize:false", "restore"]);
  await apply({ type: "layout.edit_started" });
  maximized = true;
  await apply({ type: "layout.save_succeeded", revision: 1 });
  assert.deepEqual(operations.splice(0), ["resize:true", "resize:false"]);
  await apply({ type: "layout.edit_started" });
  await apply({ type: "layout.edit_cancelled" });
  assert.deepEqual(operations.splice(0), ["resize:true", "resize:false", "restore"]);
  maximized = false;
  await apply({ type: "layout.edit_started" });
  await apply({ type: "layout.save_succeeded", revision: 2 });
  assert.deepEqual(operations, ["resize:true", "resize:false", "restore"]);
});

test("editing save and cancel restore their requested mode, scale and size", async (t) => {
  for (const exit of ["save", "cancel"] as const) {
    await t.test(exit, async () => {
      const { coordinator, operations, physical } = createNativeLayoutHarness();
      const baseline = {
        surfaceKey: "desktop-one",
        resizable: false,
        uiScale: 1,
        restoreSize: { width: 900, height: 600 },
      };
      assert.equal(await coordinator.apply(baseline, () => true), true);
      operations.length = 0;
      const editing = { ...baseline, resizable: true, uiScale: 1.25, restoreSize: null };
      assert.equal(await coordinator.apply(editing, () => true), true);
      physical.hostWindowSize = { width: 1600, height: 1000 };
      assert.equal(await coordinator.apply(editing, () => true), true);
      const requested =
        exit === "save" ? { ...editing, resizable: false, restoreSize: physical.hostWindowSize } : baseline;
      assert.equal(await coordinator.apply(requested, () => true), true);
      assert.deepEqual(physical, { resizable: false, uiScale: requested.uiScale, hostWindowSize: requested.restoreSize });
      assert.deepEqual(operations, [
        "resizable:true",
        "scale:1.25",
        "resizable:false",
        `scale:${requested.uiScale}`,
        `size:${requested.restoreSize.width}x${requested.restoreSize.height}`,
      ]);
    });
  }
});

test("an interrupted native operation invalidates the last completed layout", async (t) => {
  for (const stage of ["resizable", "scale", "size"] as const) {
    await t.test(stage, async () => {
      const { coordinator, operations, physical, hooks } =
        createNativeLayoutHarness();
      const baseline = {
        surfaceKey: "desktop-one",
        resizable: true,
        uiScale: 1,
        restoreSize: null,
      };
      const originalSize = physical.hostWindowSize;
      assert.equal(await coordinator.apply(baseline, () => true), true);
      operations.length = 0;
      const started = deferred(),
        finish = deferred();
      let block = true;
      hooks.afterApply = async (issuedStage) => {
        if (block && issuedStage === stage) {
          block = false;
          started.resolve();
          await finish.promise;
        }
      };
      let oldCurrent = true;
      const old = coordinator.apply(
        {
          ...baseline,
          resizable: false,
          uiScale: 1.25,
          restoreSize: { width: 1400, height: 900 },
        },
        () => oldCurrent,
      );
      await started.promise;
      const issued = [...operations];
      oldCurrent = false;
      const skipped = coordinator.apply(
        { ...baseline, uiScale: 0.75 },
        () => true,
      );
      const latest = coordinator.apply(baseline, () => true);
      await Promise.resolve();
      assert.deepEqual(
        operations,
        issued,
        "new work must wait for the issued native operation",
      );
      finish.resolve();
      assert.equal(await old, false);
      assert.equal(await skipped, false);
      assert.equal(await latest, true);
      assert.deepEqual(operations, [
        "resizable:false",
        ...(stage === "resizable" ? [] : ["scale:1.25"]),
        ...(stage === "size" ? ["size:1400x900"] : []),
        "resizable:true",
        "scale:1",
      ]);
      assert.deepEqual(physical, {
        resizable: true,
        uiScale: baseline.uiScale,
        hostWindowSize:
          stage === "size"
            ? { width: 1400, height: 900 }
            : originalSize,
      });
    });
  }
});

test("partial native failures permit a complete retry at every application stage", async (t) => {
  for (const stage of ["resizable", "scale", "size"] as const) {
    await t.test(stage, async () => {
      const { coordinator, operations, physical, hooks } =
        createNativeLayoutHarness();
      const baseline = {
        surfaceKey: "desktop-one",
        resizable: true,
        uiScale: 1,
        restoreSize: null,
      };
      assert.equal(await coordinator.apply(baseline, () => true), true);
      const requested = {
        ...baseline,
        resizable: false,
        uiScale: 1.25,
        restoreSize: { width: 1400, height: 900 },
      };
      let fail = true;
      hooks.afterApply = async (issuedStage) => {
        if (fail && issuedStage === stage) {
          fail = false;
          throw new Error(`native ${stage} failed`);
        }
      };
      await assert.rejects(
        coordinator.apply(requested, () => true),
        /native .* failed/,
      );
      operations.length = 0;
      assert.equal(await coordinator.apply(requested, () => true), true);
      assert.equal(await coordinator.apply(requested, () => true), true);
      assert.deepEqual(physical, { resizable: false, uiScale: 1.25, hostWindowSize: requested.restoreSize });
      assert.deepEqual(operations, [
        "resizable:false",
        "scale:1.25",
        "size:1400x900",
      ]);
    });
  }
});

test("an already-issued old resize finishes before the latest native surface is applied", async () => {
  let finishOld!: () => void;
  let oldStarted!: () => void;
  const started = new Promise<void>((resolve) => {
    oldStarted = resolve;
  });
  const pending = new Promise<void>((resolve) => {
    finishOld = resolve;
  });
  const sizes: number[] = [];
  const coordinator = new DesktopWindowLayoutCoordinator({
    setResizable: async () => {},
    setUiScale: async () => {},
    restoreLogicalSize: async (size) => {
      if (size.width === 900) {
        oldStarted();
        await pending;
      }
      sizes.push(size.width);
    },
  });
  const layout = {
    surfaceKey: "desktop-one",
    resizable: false,
    uiScale: 1,
    restoreSize: { width: 900, height: 600 },
  };
  let oldCurrent = true;
  const old = coordinator.apply(layout, () => oldCurrent);
  await started;
  oldCurrent = false;
  const current = coordinator.apply(
    { ...layout, surfaceKey: "workbench", restoreSize: { width: 1600, height: 1000 } },
    () => true,
  );
  finishOld();
  assert.equal(await old, false);
  assert.equal(await current, true);
  assert.deepEqual(sizes, [900, 1600]);
});

test("superseded queued layouts are skipped and native failure does not poison subsequent work", async () => {
  const sizes: number[] = [];
  let fail = true;
  const coordinator = new DesktopWindowLayoutCoordinator({
    setResizable: async () => {
      if (fail) {
        fail = false;
        throw new Error("native failed");
      }
    },
    setUiScale: async () => {},
    restoreLogicalSize: async (size) => {
      sizes.push(size.width);
    },
  });
  const layout = {
    surfaceKey: "desktop-one",
    resizable: false,
    uiScale: 1,
    restoreSize: { width: 900, height: 600 },
  };
  await assert.rejects(
    coordinator.apply(layout, () => true),
    /native failed/,
  );
  const skipped = coordinator.apply(layout, () => true);
  const latest = coordinator.apply(
    { ...layout, restoreSize: { width: 1200, height: 800 } },
    () => true,
  );
  assert.equal(await skipped, false);
  assert.equal(await latest, true);
  assert.deepEqual(sizes, [1200]);
});

test("switching surfaces reapplies the same saved size after a live resize", async () => {
  const { coordinator, operations, physical } = createNativeLayoutHarness();
  const layout = {
    surfaceKey: "workbench-one",
    resizable: true,
    uiScale: 1,
    restoreSize: { width: 1200, height: 800 },
  };
  assert.equal(await coordinator.apply(layout, () => true), true);
  operations.length = 0;
  physical.hostWindowSize = { width: 1600, height: 1000 };
  assert.equal(await coordinator.apply({ ...layout, surfaceKey: "workbench-two" }, () => true), true);
  assert.deepEqual(physical.hostWindowSize, layout.restoreSize);
  assert.deepEqual(operations, ["resizable:true", "scale:1", "size:1200x800"]);
});
