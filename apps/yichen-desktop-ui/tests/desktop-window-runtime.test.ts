import assert from "node:assert/strict";
import test from "node:test";
import { DesktopWindowLayoutCoordinator } from "../src/platform/desktop-window-runtime.js";

type NativeLayoutStage = "editing" | "scale" | "size";

function createNativeLayoutHarness() {
  const operations: string[] = [];
  const physical = {
    editing: false,
    uiScale: 1,
    hostWindowSize: { width: 900, height: 600 },
  };
  const hooks: {
    afterApply: (stage: NativeLayoutStage) => Promise<void>;
  } = { afterApply: async () => {} };
  const coordinator = new DesktopWindowLayoutCoordinator({
    setLayoutEditing: async (editing) => {
      operations.push(`editing:${editing}`);
      physical.editing = editing;
      await hooks.afterApply("editing");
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
  const operations: string[] = [];
  const coordinator = new DesktopWindowLayoutCoordinator({
    setLayoutEditing: async (editing) => {
      operations.push(`editing:${editing}`);
    },
    setUiScale: async (scale) => {
      operations.push(`scale:${scale}`);
    },
    restoreLogicalSize: async () => {
      assert.fail("editing must not restore the observed host size");
    },
  });
  const layout = {
    editing: true,
    uiScale: 1,
    hostWindowSize: { width: 900, height: 600 },
  };
  assert.equal(await coordinator.apply(layout, () => true), true);
  for (const hostWindowSize of [
    { width: 1200, height: 800 },
    { width: 1200, height: 900 },
    { width: 900, height: 600 },
  ]) {
    assert.equal(
      await coordinator.apply({ ...layout, hostWindowSize }, () => true),
      true,
    );
  }
  assert.equal(
    await coordinator.apply(
      { ...layout, hostWindowSize: { width: 1600, height: 1000 } },
      () => false,
    ),
    false,
  );
  assert.equal(await coordinator.apply(layout, () => true), true);
  assert.deepEqual(operations, ["editing:true", "scale:1"]);
});

test("scale changes and locked size changes retain the native application order", async () => {
  const { coordinator, operations, physical } = createNativeLayoutHarness();
  const layout = {
    editing: true,
    uiScale: 1,
    hostWindowSize: { width: 900, height: 600 },
  };
  assert.equal(await coordinator.apply(layout, () => true), true);
  assert.equal(
    await coordinator.apply({ ...layout, uiScale: 1.25 }, () => true),
    true,
  );
  const locked = {
    editing: false,
    uiScale: 1.25,
    hostWindowSize: { width: 1200, height: 800 },
  };
  assert.equal(await coordinator.apply(locked, () => true), true);
  const taller = { ...locked, hostWindowSize: { width: 1200, height: 900 } };
  assert.equal(await coordinator.apply(taller, () => true), true);
  assert.equal(await coordinator.apply(taller, () => true), true);
  assert.deepEqual(physical, taller);
  assert.deepEqual(operations, [
    "editing:true",
    "scale:1",
    "editing:true",
    "scale:1.25",
    "editing:false",
    "scale:1.25",
    "size:1200x800",
    "editing:false",
    "scale:1.25",
    "size:1200x900",
  ]);
});

test("editing save and cancel restore their requested mode, scale and size", async (t) => {
  for (const exit of ["save", "cancel"] as const) {
    await t.test(exit, async () => {
      const { coordinator, operations, physical } = createNativeLayoutHarness();
      const baseline = {
        editing: false,
        uiScale: 1,
        hostWindowSize: { width: 900, height: 600 },
      };
      assert.equal(await coordinator.apply(baseline, () => true), true);
      operations.length = 0;
      const editing = { ...baseline, editing: true, uiScale: 1.25 };
      assert.equal(await coordinator.apply(editing, () => true), true);
      const resized = {
        ...editing,
        hostWindowSize: { width: 1600, height: 1000 },
      };
      assert.equal(await coordinator.apply(resized, () => true), true);
      const requested =
        exit === "save" ? { ...resized, editing: false } : baseline;
      assert.equal(await coordinator.apply(requested, () => true), true);
      assert.deepEqual(physical, requested);
      assert.deepEqual(operations, [
        "editing:true",
        "scale:1.25",
        "editing:false",
        `scale:${requested.uiScale}`,
        `size:${requested.hostWindowSize.width}x${requested.hostWindowSize.height}`,
      ]);
    });
  }
});

test("an interrupted native operation invalidates the last completed layout", async (t) => {
  for (const stage of ["editing", "scale", "size"] as const) {
    await t.test(stage, async () => {
      const { coordinator, operations, physical, hooks } =
        createNativeLayoutHarness();
      const baseline = {
        editing: true,
        uiScale: 1,
        hostWindowSize: { width: 900, height: 600 },
      };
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
          editing: false,
          uiScale: 1.25,
          hostWindowSize: { width: 1400, height: 900 },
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
      const latest = coordinator.apply(
        {
          ...baseline,
          hostWindowSize: { width: 1600, height: 1000 },
        },
        () => true,
      );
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
        "editing:false",
        ...(stage === "editing" ? [] : ["scale:1.25"]),
        ...(stage === "size" ? ["size:1400x900"] : []),
        "editing:true",
        "scale:1",
      ]);
      assert.deepEqual(physical, {
        ...baseline,
        hostWindowSize:
          stage === "size"
            ? { width: 1400, height: 900 }
            : baseline.hostWindowSize,
      });
    });
  }
});

test("partial native failures permit a complete retry at every application stage", async (t) => {
  for (const stage of ["editing", "scale", "size"] as const) {
    await t.test(stage, async () => {
      const { coordinator, operations, physical, hooks } =
        createNativeLayoutHarness();
      const baseline = {
        editing: true,
        uiScale: 1,
        hostWindowSize: { width: 900, height: 600 },
      };
      assert.equal(await coordinator.apply(baseline, () => true), true);
      const requested = {
        editing: false,
        uiScale: 1.25,
        hostWindowSize: { width: 1400, height: 900 },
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
      assert.deepEqual(physical, requested);
      assert.deepEqual(operations, [
        "editing:false",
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
    setLayoutEditing: async () => {},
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
    editing: false,
    uiScale: 1,
    hostWindowSize: { width: 900, height: 600 },
  };
  let oldCurrent = true;
  const old = coordinator.apply(layout, () => oldCurrent);
  await started;
  oldCurrent = false;
  const current = coordinator.apply(
    { ...layout, hostWindowSize: { width: 1600, height: 1000 } },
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
    setLayoutEditing: async () => {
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
    editing: false,
    uiScale: 1,
    hostWindowSize: { width: 900, height: 600 },
  };
  await assert.rejects(
    coordinator.apply(layout, () => true),
    /native failed/,
  );
  const skipped = coordinator.apply(layout, () => true);
  const latest = coordinator.apply(
    { ...layout, hostWindowSize: { width: 1200, height: 800 } },
    () => true,
  );
  assert.equal(await skipped, false);
  assert.equal(await latest, true);
  assert.deepEqual(sizes, [1200]);
});
