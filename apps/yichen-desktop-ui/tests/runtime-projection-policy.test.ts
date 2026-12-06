import assert from "node:assert/strict";
import test from "node:test";

import {
  browserExecutionSignature,
  runningBrowserInstanceIds,
  runningComponentTargets,
} from "../src/windows/runtime-projection-policy.js";
import {
  initialWindowManagerState,
  type WindowManagerState,
} from "../src/windows/window-state.js";

function stateWithProjections(): WindowManagerState {
  return {
    ...initialWindowManagerState,
    desktops: [
      {
        desktopId: "desktop-one",
        name: "One",
        layoutStrategy: "overlap",
        hostWindowSize: initialWindowManagerState.hostWindowSize,
        activeWindowId: "browser-a",
        nextZIndex: 4,
      },
      {
        desktopId: "desktop-two",
        name: "Two",
        layoutStrategy: "overlap",
        hostWindowSize: initialWindowManagerState.hostWindowSize,
        activeWindowId: "browser-b",
        nextZIndex: 3,
      },
    ],
    activeDesktopId: "desktop-one",
    activeWindowId: "browser-a",
    nextZIndex: 4,
    windows: [
      {
        id: "browser-a",
        desktopId: "desktop-one",
        kind: "browser",
        contextRef: "browser-instance-shared",
        browserUrl: "https://example.com",
        title: "A",
        rect: { x: 0, y: 0, width: 500, height: 400 },
        minWidth: 100,
        minHeight: 100,
        maxWidth: null,
        maxHeight: null,
        resizable: true,
        locked: false,
        hidden: false,
        zIndex: 1,
        maximized: false,
        restoreRect: null,
      },
      {
        id: "browser-hidden",
        desktopId: "desktop-one",
        kind: "browser",
        contextRef: "browser-instance-hidden",
        browserUrl: null,
        title: "Hidden",
        rect: { x: 20, y: 20, width: 500, height: 400 },
        minWidth: 100,
        minHeight: 100,
        maxWidth: null,
        maxHeight: null,
        resizable: true,
        locked: false,
        hidden: true,
        zIndex: 2,
        maximized: false,
        restoreRect: null,
      },
      {
        id: "component-a",
        desktopId: "desktop-one",
        kind: "component_view",
        contextRef: "binding-a",
        bindingId: "binding-a",
        bindingRevision: 1,
        instanceId: "music-instance",
        componentId: "yichen.music_player",
        viewId: "main",
        desktopSessionId: "session-a",
        renderTarget: {
          kind: "host_builtin",
          renderer_id: "renderer.music_player",
        },
        viewportStyleId: "transport",
        styleProfileRef: "transport",
        businessObjectRef: null,
        title: "Music",
        rect: { x: 40, y: 40, width: 420, height: 280 },
        minWidth: 100,
        minHeight: 100,
        maxWidth: null,
        maxHeight: null,
        resizable: true,
        locked: false,
        hidden: false,
        zIndex: 3,
        maximized: false,
        restoreRect: null,
      },
      {
        id: "browser-b",
        desktopId: "desktop-two",
        kind: "browser",
        contextRef: "browser-instance-shared",
        browserUrl: "https://example.com",
        title: "B",
        rect: { x: 10, y: 10, width: 500, height: 400 },
        minWidth: 100,
        minHeight: 100,
        maxWidth: null,
        maxHeight: null,
        resizable: true,
        locked: false,
        hidden: false,
        zIndex: 1,
        maximized: false,
        restoreRect: null,
      },
    ],
  };
}

test("runtime activity follows desktop projections, not focus or z-order", () => {
  const state = stateWithProjections();
  assert.deepEqual(runningBrowserInstanceIds(state), [
    "browser-instance-shared",
  ]);
  assert.deepEqual(runningComponentTargets(state), [
    {
      componentId: "yichen.music_player",
      instanceId: "music-instance",
    },
  ]);

  const refocused: WindowManagerState = {
    ...state,
    activeWindowId: "component-a",
    windows: state.windows.map((window) =>
      window.id === "component-a" ? { ...window, zIndex: 99 } : window,
    ),
  };
  assert.equal(
    browserExecutionSignature(refocused),
    browserExecutionSignature(state),
  );
});

test("desktop switching reuses a shared instance id without duplicating it", () => {
  const state = stateWithProjections();
  assert.deepEqual(runningBrowserInstanceIds(state, "desktop-two"), [
    "browser-instance-shared",
  ]);
});

test("minimized projections keep a lease while closed projections do not", () => {
  const state = stateWithProjections();
  const minimized: WindowManagerState = {
    ...state,
    windows: state.windows.map((window) =>
      window.id === "browser-hidden"
        ? { ...window, presentation: "minimized", hidden: true }
        : window,
    ),
  };
  assert.deepEqual(runningBrowserInstanceIds(minimized), [
    "browser-instance-hidden",
    "browser-instance-shared",
  ]);

  const explicitlyClosed: WindowManagerState = {
    ...state,
    windows: state.windows.map((window) =>
      window.id === "browser-a"
        ? { ...window, presentation: "closed", hidden: false }
        : window,
    ),
  };
  assert.deepEqual(runningBrowserInstanceIds(explicitlyClosed), []);
});
