import assert from "node:assert/strict";
import test from "node:test";

import {
  deriveRuntimeLeaseSnapshot,
  planRuntimeLeaseTransition,
  type RuntimeLeaseTarget,
} from "../src/windows/runtime-lease-coordinator.js";
import {
  type DesktopWindowRecord,
  initialWindowManagerState,
  type WindowManagerState,
  type WindowPresentation,
} from "../src/windows/window-state.js";

function componentWindow(
  id: string,
  desktopId: string,
  instanceId: string,
  presentation: WindowPresentation,
): DesktopWindowRecord {
  return {
    id,
    desktopId,
    presentation,
    hidden: presentation !== "desktop",
    kind: "component_view",
    contextRef: instanceId,
    bindingId: id,
    bindingRevision: 1,
    instanceId,
    componentId: "yichen.research_reader",
    viewId: "main",
    desktopSessionId: `session:${desktopId}`,
    renderTarget: {
      kind: "host_builtin",
      renderer_id: "renderer.yichen_research_reader_main",
    },
    viewportStyleId: "default",
    styleProfileRef: "default",
    businessObjectRef: null,
    title: "Research Reader",
    rect: { x: 0, y: 0, width: 640, height: 480 },
    minWidth: 320,
    minHeight: 240,
    maxWidth: null,
    maxHeight: null,
    resizable: true,
    locked: false,
    zIndex: 1,
    maximized: false,
    restoreRect: null,
  };
}

function state(
  activeDesktopId: string,
  windows: ReadonlyArray<DesktopWindowRecord>,
): WindowManagerState {
  return {
    ...initialWindowManagerState,
    desktops: [
      {
        desktopId: "desktop-one",
        name: "One",
        layoutStrategy: "overlap",
        hostWindowSize: initialWindowManagerState.hostWindowSize,
        activeWindowId: null,
        nextZIndex: 3,
      },
      {
        desktopId: "desktop-two",
        name: "Two",
        layoutStrategy: "overlap",
        hostWindowSize: initialWindowManagerState.hostWindowSize,
        activeWindowId: null,
        nextZIndex: 3,
      },
    ],
    activeDesktopId,
    windows,
  };
}

test("desktop and minimized projections aggregate one lease per runtime owner", () => {
  const windows = [
    componentWindow("reader-a", "desktop-one", "reader-shared", "desktop"),
    componentWindow(
      "reader-a-minimized",
      "desktop-one",
      "reader-shared",
      "minimized",
    ),
    componentWindow("reader-closed", "desktop-one", "reader-closed", "closed"),
    componentWindow("reader-other", "desktop-two", "reader-other", "desktop"),
  ];

  const snapshot = deriveRuntimeLeaseSnapshot(state("desktop-one", windows));
  assert.equal(snapshot.length, 1);
  assert.deepEqual(snapshot[0]?.target, {
    kind: "component",
    definitionId: "yichen.research_reader",
    instanceId: "reader-shared",
  });
  assert.deepEqual(snapshot[0]?.sourceIds, [
    "projection:desktop-one:reader-a",
    "projection:desktop-one:reader-a-minimized",
  ]);
});

test("same instance desktop transfer is retained without acquire or release", () => {
  const windows = [
    componentWindow("reader-one", "desktop-one", "reader-shared", "desktop"),
    componentWindow("reader-two", "desktop-two", "reader-shared", "desktop"),
  ];
  const previous = deriveRuntimeLeaseSnapshot(state("desktop-one", windows));
  const next = deriveRuntimeLeaseSnapshot(state("desktop-two", windows));
  const plan = planRuntimeLeaseTransition(previous, next);

  assert.equal(plan.acquired.length, 0);
  assert.equal(plan.released.length, 0);
  assert.equal(plan.retained.length, 1);
  assert.equal(plan.transferred.length, 1);
  assert.deepEqual(plan.retained[0]?.previousSourceIds, [
    "projection:desktop-one:reader-one",
  ]);
  assert.deepEqual(plan.retained[0]?.nextSourceIds, [
    "projection:desktop-two:reader-two",
  ]);
});

test("missing target releases while a registry-provided intrinsic module stays leased", () => {
  const target: RuntimeLeaseTarget = {
    kind: "module",
    definitionId: "system.conversation",
    instanceId: "system.conversation",
  };
  const running = deriveRuntimeLeaseSnapshot(state("desktop-one", []), {
    intrinsicLeases: [{ sourceId: "permanent-module", target }],
  });
  const retained = deriveRuntimeLeaseSnapshot(state("desktop-two", []), {
    intrinsicLeases: [{ sourceId: "permanent-module", target }],
  });
  assert.equal(
    planRuntimeLeaseTransition(running, retained).retained.length,
    1,
  );

  const released = planRuntimeLeaseTransition(
    running,
    deriveRuntimeLeaseSnapshot(state("desktop-two", [])),
  );
  assert.equal(released.released.length, 1);
  assert.equal(released.acquired.length, 0);
});
