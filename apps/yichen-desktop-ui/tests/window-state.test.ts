import assert from "node:assert/strict";
import test from "node:test";

import type {
  ComponentViewBinding,
  DesktopLayoutSnapshot,
  DesktopLayoutWindow,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  activeDesktopWindows,
  componentWindowFromBinding,
  createLayoutSnapshot,
  designDesktopWindowInput,
  hasLocalFilesWindowLayoutCapacity,
  initialWindowManagerState,
  invalidPendingComponentProjections,
  MAX_DESKTOP_LAYOUT_WINDOWS,
  pendingComponentProjections,
  type WindowManagerState,
  windowPresentation,
  windowReducer,
} from "../src/windows/window-state.js";

function withViewport(width = 900, height = 600): WindowManagerState {
  return windowReducer(initialWindowManagerState, {
    type: "window.viewport_changed",
    viewport: { width, height },
  });
}

function openWindow(state: WindowManagerState, id: string): WindowManagerState {
  return windowReducer(state, {
    type: "window.open",
    window: {
      id,
      kind: "workspace_summary",
      contextRef: id,
      title: id,
      rect: { x: 80, y: 60, width: 500, height: 320 },
      minWidth: 360,
      minHeight: 240,
    },
  });
}

test("equal layout revisions from different workspaces cannot accept an old restore callback", () => {
  const snapshot = {
    ...createLayoutSnapshot(withViewport(), "desktop.personal"),
    saved_at_unix_ms: 1,
  };
  const first = windowReducer(withViewport(), {
    type: "layout.loaded",
    snapshot,
    personalWorkspaceId: null,
  });
  const second = windowReducer(first, {
    type: "layout.loaded",
    snapshot,
    personalWorkspaceId: null,
  });
  assert.equal(first.layoutRevision, second.layoutRevision);
  assert.notEqual(first.layoutEpoch, second.layoutEpoch);
  const late = windowReducer(second, {
    type: "layout.host_restore_completed",
    revision: first.layoutRevision,
    layoutEpoch: first.layoutEpoch,
    desktopId: first.activeDesktopId,
    viewport: { width: 500, height: 400 },
  });
  assert.equal(late, second);
  assert.equal(
    windowReducer(second, {
      type: "layout.host_restore_aborted",
      revision: first.layoutRevision,
      layoutEpoch: first.layoutEpoch,
      desktopId: first.activeDesktopId,
    }),
    second,
  );
});

test("multiple windows retain independent records and focus order", () => {
  let state = openWindow(withViewport(), "one");
  state = windowReducer(state, { type: "layout.edit_started" });
  state = openWindow(state, "two");
  assert.equal(state.windows.length, 2);
  assert.equal(state.activeWindowId, "two");
  assert.deepEqual(
    state.windows.map((window) => [window.id, window.zIndex]),
    [
      ["one", 1],
      ["two", 2],
    ],
  );

  state = windowReducer(state, { type: "window.focus", windowId: "one" });
  assert.equal(state.activeWindowId, "one");
  assert.equal(state.windows.find((window) => window.id === "one")?.zIndex, 3);

  state = openWindow(state, "two");
  assert.equal(state.windows.length, 2);
  assert.equal(state.activeWindowId, "two");
});

test("new windows are unlocked, per-window locks block ordinary geometry, and edit cancel restores", () => {
  let state = openWindow(withViewport(), "one");
  const original = state.windows[0]?.rect;
  state = windowReducer(state, {
    type: "window.move",
    windowId: "one",
    x: 300,
    y: 230,
  });
  assert.notDeepEqual(state.windows[0]?.rect, original);
  state = windowReducer(state, {
    type: "window.lock_toggled",
    windowId: "one",
  });
  const lockedRect = state.windows[0]?.rect;
  state = windowReducer(state, {
    type: "window.move",
    windowId: "one",
    x: 260,
    y: 210,
  });
  assert.deepEqual(state.windows[0]?.rect, lockedRect);

  state = windowReducer(state, { type: "layout.edit_started" });
  state = windowReducer(state, {
    type: "window.move",
    windowId: "one",
    x: 200,
    y: 180,
  });
  state = windowReducer(state, {
    type: "layout.strategy_changed",
    strategy: "magnetic",
  });
  assert.notDeepEqual(state.windows[0]?.rect, lockedRect);
  state = windowReducer(state, { type: "layout.edit_cancelled" });
  assert.equal(state.layoutMode, "locked");
  assert.equal(state.layoutStrategy, "overlap");
  assert.deepEqual(state.windows[0]?.rect, lockedRect);
  assert.equal(state.windows[0]?.locked, true);
});

test("the design window keeps its personal desktop layout, lock and restore rectangle", () => {
  const input = designDesktopWindowInput();
  const windowId = input.id;
  let state = windowReducer(withViewport(), { type: "window.open", window: input });
  state = windowReducer(state, { type: "layout.edit_started" });
  const rect = { x: 36, y: 48, width: 800, height: 500 };
  state = windowReducer(state, { type: "window.resize", windowId, rect });
  state = windowReducer(state, { type: "layout.save_succeeded", revision: 1 });
  assert.equal(state.windows[0]?.locked, true);
  state = windowReducer(state, { type: "window.maximized_changed", windowId, maximized: true });
  assert.deepEqual(state.windows[0]?.restoreRect, rect);
  state = windowReducer(state, { type: "window.presentation_changed", windowId, presentation: "minimized" });
  assert.equal(windowPresentation(state.windows[0]!), "minimized");

  const snapshot = createLayoutSnapshot(state);
  const originalDesktop = state.activeDesktopId;
  state = windowReducer(initialWindowManagerState, { type: "layout.loaded", snapshot, personalWorkspaceId: "test.person" });
  assert.equal(state.windows[0]?.desktopId, originalDesktop);
  assert.equal(state.windows[0]?.locked, true);
  state = windowReducer(state, { type: "desktop.created" });
  assert.ok(activeDesktopWindows(state, true).every((window) => window.id !== windowId));
  state = windowReducer(state, { type: "desktop.switched", desktopId: originalDesktop });
  state = windowReducer(state, { type: "window.presentation_changed", windowId, presentation: "desktop" });
  state = windowReducer(state, { type: "window.maximized_changed", windowId, maximized: false });
  assert.deepEqual(activeDesktopWindows(state)[0]?.rect, rect);
});

test("the design projection refuses a forged target in remote layouts or a noncanonical window ID", () => {
  const window = designDesktopWindowInput();
  const personal = windowReducer(withViewport(), { type: "window.open", window });
  const remoteId = "desktop.workspace_0011223344556677";
  const snapshot = createLayoutSnapshot(personal);
  const remote = windowReducer(withViewport(), {
    type: "layout.loaded",
    snapshot: { ...snapshot, desktop_id: remoteId },
    personalWorkspaceId: "test.person",
  });
  assert.equal(remote.windows.length, 0);
  assert.equal(windowReducer(remote, { type: "window.open", window }), remote);
  assert.equal(createLayoutSnapshot(personal, remoteId).desktops[0]?.windows.length, 0);
  const local = withViewport();
  assert.equal(windowReducer(local, { type: "window.open", window: { ...window, id: "forged" } }), local);
  assert.equal(openWindow(local, window.id), local);
});

test("layout editing starts in overlap mode and magnetic commit snaps", () => {
  let state = openWindow(withViewport(), "one");
  state = windowReducer(state, {
    type: "window.open",
    window: {
      id: "two",
      kind: "workspace_summary",
      contextRef: "two",
      title: "two",
      rect: { x: 588, y: 60, width: 300, height: 320 },
      minWidth: 200,
      minHeight: 200,
    },
  });
  state = windowReducer(state, { type: "layout.edit_started" });
  assert.equal(state.layoutStrategy, "overlap");
  state = windowReducer(state, {
    type: "layout.strategy_changed",
    strategy: "magnetic",
  });
  state = windowReducer(state, {
    type: "window.snap_commit",
    windowId: "two",
  });
  assert.equal(state.windows[1]?.rect.x, 586);
  assert.equal(
    windowReducer(state, { type: "window.snap_commit", windowId: "two" }),
    state,
  );
});

for (const editing of [false, true]) {
  test(`unchanged clamped geometry preserves window state with editing=${editing}`, () => {
    const opened = openWindow(withViewport(), "one");
    const initial = editing
      ? windowReducer(opened, { type: "layout.edit_started" })
      : opened;
    const moved = windowReducer(initial, {
      type: "window.move",
      windowId: "one",
      x: -500,
      y: 900,
    });
    assert.notEqual(moved, initial);
    assert.deepEqual(moved.windows[0]?.rect, {
      x: 0,
      y: 280,
      width: 500,
      height: 320,
    });
    assert.deepEqual(initial.windows[0]?.rect, {
      x: 80,
      y: 60,
      width: 500,
      height: 320,
    });
    assert.equal(
      windowReducer(moved, {
        type: "window.move",
        windowId: "one",
        x: -600,
        y: 1_000,
      }),
      moved,
    );

    for (const [firstSize, nextSize, width, height] of [
      [0, -100, 360, 240],
      [2_000, 3_000, 900, 600],
    ] as const) {
      const resized = windowReducer(initial, {
        type: "window.resize",
        windowId: "one",
        rect: { x: 0, y: 0, width: firstSize, height: firstSize },
      });
      assert.notEqual(resized, initial);
      assert.deepEqual(resized.windows[0]?.rect, { x: 0, y: 0, width, height });
      assert.equal(
        windowReducer(resized, {
          type: "window.resize",
          windowId: "one",
          rect: { x: 0, y: 0, width: nextSize, height: nextSize },
        }),
        resized,
      );
    }
  });
}

test("manual layout snapshot contains references and save locks the draft", () => {
  let state = openWindow(withViewport(), "one");
  state = windowReducer(state, { type: "layout.edit_started" });
  state = windowReducer(state, {
    type: "layout.strategy_changed",
    strategy: "magnetic",
  });
  const snapshot = createLayoutSnapshot(state);
  assert.equal(snapshot.revision, 0);
  assert.equal(snapshot.desktops[0]?.layout_strategy, "magnetic");
  assert.equal(snapshot.desktops[0]?.windows[0]?.target_id, "one");
  assert.equal(JSON.stringify(snapshot).includes("title"), false);
  state = windowReducer(state, {
    type: "layout.save_succeeded",
    revision: 1,
  });
  assert.equal(state.layoutMode, "locked");
  assert.equal(state.layoutStrategy, "magnetic");
  assert.equal(state.layoutRevision, 1);
  assert.equal(state.windows[0]?.locked, true);
  state = windowReducer(state, { type: "layout.edit_started" });
  assert.equal(state.layoutStrategy, "magnetic");
});

test("saved layout strategies remain isolated per desktop and survive reload", () => {
  let state = openWindow(withViewport(), "main-window");
  state = windowReducer(state, { type: "layout.edit_started" });
  state = windowReducer(state, {
    type: "layout.strategy_changed",
    strategy: "magnetic",
  });
  state = windowReducer(state, { type: "layout.save_succeeded", revision: 1 });

  state = windowReducer(state, { type: "desktop.created", name: "桌面 2" });
  state = windowReducer(state, {
    type: "desktop.switched",
    desktopId: "desktop.1",
  });
  assert.equal(state.layoutStrategy, "overlap");
  state = windowReducer(state, { type: "layout.edit_started" });
  state = windowReducer(state, { type: "layout.save_succeeded", revision: 2 });

  state = windowReducer(state, {
    type: "desktop.switched",
    desktopId: "desktop.main",
  });
  assert.equal(state.layoutStrategy, "magnetic");
  const snapshot = createLayoutSnapshot(state);
  assert.deepEqual(
    snapshot.desktops.map((desktop) => [
      desktop.desktop_id,
      desktop.layout_strategy,
    ]),
    [
      ["desktop.main", "magnetic"],
      ["desktop.1", "overlap"],
    ],
  );

  const reloaded = windowReducer(initialWindowManagerState, {
    type: "layout.loaded",
    snapshot,
    personalWorkspaceId: null,
  });
  assert.equal(reloaded.layoutStrategy, "magnetic");
  assert.equal(
    windowReducer(reloaded, {
      type: "desktop.switched",
      desktopId: "desktop.1",
    }).layoutStrategy,
    "overlap",
  );
});

test("editing close remains a cancelable draft and survives an explicit save", () => {
  let state = openWindow(withViewport(), "draft-close");
  state = windowReducer(state, { type: "layout.edit_started" });
  state = windowReducer(state, {
    type: "window.presentation_changed",
    windowId: "draft-close",
    presentation: "closed",
  });
  let draftWindow = state.windows[0];
  assert.ok(draftWindow);
  assert.equal(windowPresentation(draftWindow), "closed");

  state = windowReducer(state, { type: "layout.edit_cancelled" });
  draftWindow = state.windows[0];
  assert.ok(draftWindow);
  assert.equal(windowPresentation(draftWindow), "desktop");

  state = windowReducer(state, { type: "layout.edit_started" });
  state = windowReducer(state, {
    type: "window.presentation_changed",
    windowId: "draft-close",
    presentation: "closed",
  });
  state = windowReducer(state, {
    type: "layout.save_succeeded",
    revision: 1,
  });
  draftWindow = state.windows[0];
  assert.ok(draftWindow);
  assert.equal(windowPresentation(draftWindow), "closed");
});

test("a pristine first desktop receives the default conversation projection", () => {
  assert.equal(initialWindowManagerState.desktops[0]?.name, "默认桌面");
  const state = windowReducer(withViewport(), {
    type: "layout.loaded",
    snapshot: layoutSnapshot([], null, 0),
    personalWorkspaceId: "workspace-01",
  });

  assert.deepEqual(
    state.desktops.map(({ desktopId, name }) => [desktopId, name]),
    [["desktop.main", "桌面 1"]],
  );
  assert.equal(state.windows.length, 1);
  assert.deepEqual(
    state.windows.map((window) => ({
      desktopId: window.desktopId,
      id: window.id,
      kind: window.kind,
      presentation: windowPresentation(window),
    })),
    [
      {
        desktopId: "desktop.main",
        id: "system-window:ai-conversation",
        kind: "ai_conversation",
        presentation: "desktop",
      },
    ],
  );
  assert.equal(state.activeWindowId, "system-window:ai-conversation");
  assert.equal(
    createLayoutSnapshot(state).desktops[0]?.windows[0]?.target_id,
    "system.ai-conversation",
  );
});

test("a saved desktop without conversation remains unchanged", () => {
  const state = windowReducer(withViewport(), {
    type: "layout.loaded",
    snapshot: layoutSnapshot([], null, 1),
    personalWorkspaceId: "workspace-01",
  });

  assert.equal(state.windows.length, 0);
  assert.equal(state.activeWindowId, null);
});

test("each newly created desktop gets conversation without reopening a closed prior projection", () => {
  let state = windowReducer(withViewport(), {
    type: "layout.loaded",
    snapshot: layoutSnapshot([], null, 0),
    personalWorkspaceId: "workspace-01",
  });
  state = windowReducer(state, {
    type: "window.close",
    windowId: "system-window:ai-conversation",
  });
  state = windowReducer(state, { type: "desktop.created" });

  const original = state.windows.find(
    (window) => window.desktopId === "desktop.main",
  );
  const created = state.windows.find(
    (window) => window.desktopId === state.activeDesktopId,
  );
  assert.ok(original);
  assert.ok(created);
  assert.equal(original.kind, "ai_conversation");
  assert.equal(windowPresentation(original), "closed");
  assert.equal(created.kind, "ai_conversation");
  assert.equal(windowPresentation(created), "desktop");
  const createdDesktopSnapshot = createLayoutSnapshot(state).desktops.find(
    (desktop) => desktop.desktop_id === state.activeDesktopId,
  );
  assert.deepEqual(
    createdDesktopSnapshot?.windows.map((window) => [
      window.kind,
      window.target_id,
    ]),
    [["ai_conversation", "system.ai-conversation"]],
  );

  state = windowReducer(state, {
    type: "desktop.switched",
    desktopId: "desktop.main",
  });
  assert.equal(state.activeWindowId, null);
  const restoredOriginal = state.windows.find(
    (window) => window.desktopId === "desktop.main",
  );
  assert.ok(restoredOriginal);
  assert.equal(windowPresentation(restoredOriginal), "closed");
});

test("automatic projection persistence advances a locked layout revision without ending edits", () => {
  let state = openWindow(withViewport(), "one");
  state = windowReducer(state, {
    type: "layout.projection_save_succeeded",
    revision: 1,
  });
  assert.equal(state.layoutMode, "locked");
  assert.equal(state.layoutRevision, 1);

  state = windowReducer(state, {
    type: "layout.projection_save_succeeded",
    revision: 2,
  });
  assert.equal(state.layoutRevision, 2);

  state = windowReducer(state, { type: "layout.edit_started" });
  state = windowReducer(state, {
    type: "layout.projection_save_succeeded",
    revision: 3,
  });
  assert.equal(state.layoutMode, "editing");
  assert.equal(state.layoutRevision, 2);
});

test("browser navigation updates the title and URL saved by the layout", () => {
  let state = windowReducer(withViewport(), {
    type: "window.open",
    window: {
      id: "browser-window:browser-01",
      kind: "browser",
      contextRef: "browser-01",
      browserUrl: "https://example.com/",
      title: "example.com",
      rect: { x: 80, y: 60, width: 620, height: 420 },
      minWidth: 420,
      minHeight: 300,
    },
  });
  state = windowReducer(state, {
    type: "window.browser_updated",
    windowId: "browser-window:browser-01",
    url: "https://openai.com/",
    title: "OpenAI",
  });

  const snapshot = createLayoutSnapshot(state);
  assert.equal(state.windows[0]?.title, "OpenAI");
  assert.equal(
    snapshot.desktops[0]?.windows[0]?.browser_url,
    "https://openai.com/",
  );
});

test("rebinding an existing browser preserves its restored geometry and lock", () => {
  let state = windowReducer(withViewport(1_200, 800), {
    type: "window.open",
    window: {
      id: "browser-window:browser-rebind",
      kind: "browser",
      contextRef: "browser-rebind",
      browserUrl: "https://example.com/",
      title: "Example",
      rect: { x: 170, y: 125, width: 650, height: 430 },
      minWidth: 420,
      minHeight: 260,
      locked: true,
    },
  });
  const restoredRect = state.windows[0]?.rect;

  state = windowReducer(state, {
    type: "window.open",
    window: {
      id: "browser-window:browser-rebind-runtime",
      kind: "browser",
      contextRef: "browser-rebind",
      browserUrl: "https://openai.com/",
      title: "OpenAI",
      rect: { x: 40, y: 40, width: 720, height: 480 },
      minWidth: 420,
      minHeight: 260,
    },
  });

  assert.equal(state.windows.length, 1);
  assert.deepEqual(state.windows[0]?.rect, restoredRect);
  assert.equal(state.windows[0]?.locked, true);
  assert.equal(
    state.windows[0]?.kind === "browser" ? state.windows[0].browserUrl : null,
    "https://openai.com/",
  );
});

test("browser module taskbar toggle hides and restores the same saved geometry", () => {
  let state = windowReducer(withViewport(), {
    type: "window.open",
    window: {
      id: "browser-window:browser-toggle",
      kind: "browser",
      contextRef: "browser-toggle",
      browserUrl: "https://example.com/",
      title: "Example",
      rect: { x: 136, y: 91, width: 610, height: 390 },
      minWidth: 420,
      minHeight: 260,
      locked: true,
    },
  });
  const originalRect = state.windows[0]?.rect;

  state = windowReducer(state, {
    type: "window.visibility_toggled",
    windowId: "browser-window:browser-toggle",
  });
  const hiddenWindow = state.windows[0];
  assert.ok(hiddenWindow);
  assert.equal(hiddenWindow.hidden, true);
  assert.equal(windowPresentation(hiddenWindow), "minimized");
  assert.equal(state.activeWindowId, null);

  state = windowReducer(state, {
    type: "window.visibility_toggled",
    windowId: "browser-window:browser-toggle",
  });
  assert.equal(state.windows[0]?.hidden, false);
  assert.deepEqual(state.windows[0]?.rect, originalRect);
  assert.equal(state.activeWindowId, "browser-window:browser-toggle");
});

test("minimized and closed are distinct persisted projection states", () => {
  let state = openWindow(withViewport(), "projection-state");
  const originalRect = state.windows[0]?.rect;
  state = windowReducer(state, {
    type: "window.presentation_changed",
    windowId: "projection-state",
    presentation: "minimized",
  });
  const minimized = state.windows[0];
  assert.ok(minimized);
  assert.equal(windowPresentation(minimized), "minimized");
  assert.equal(state.windows[0]?.hidden, true);
  assert.equal(state.activeWindowId, null);
  assert.deepEqual(state.windows[0]?.rect, originalRect);

  const saved = createLayoutSnapshot(state);
  assert.equal(saved.desktops[0]?.windows[0]?.presentation, "minimized");
  assert.equal(saved.desktops[0]?.windows[0]?.hidden, true);

  state = windowReducer(state, {
    type: "window.presentation_changed",
    windowId: "projection-state",
    presentation: "desktop",
  });
  const restored = state.windows[0];
  assert.ok(restored);
  assert.equal(windowPresentation(restored), "desktop");
  assert.equal(state.activeWindowId, "projection-state");

  state = windowReducer(state, {
    type: "window.presentation_changed",
    windowId: "projection-state",
    presentation: "closed",
  });
  const closed = state.windows[0];
  assert.ok(closed);
  assert.equal(windowPresentation(closed), "closed");
  assert.deepEqual(state.windows[0]?.rect, originalRect);
});

test("window locks block close but allow minimize and restore", () => {
  let state = openWindow(withViewport(), "locked-presentation");
  state = windowReducer(state, {
    type: "window.lock_toggled",
    windowId: "locked-presentation",
  });
  assert.equal(state.windows[0]?.locked, true);

  state = windowReducer(state, {
    type: "window.presentation_changed",
    windowId: "locked-presentation",
    presentation: "minimized",
  });
  const minimized = state.windows[0];
  assert.ok(minimized);
  assert.equal(windowPresentation(minimized), "minimized");

  state = windowReducer(state, {
    type: "window.presentation_changed",
    windowId: "locked-presentation",
    presentation: "desktop",
  });
  const restored = state.windows[0];
  assert.ok(restored);
  assert.equal(windowPresentation(restored), "desktop");

  const blocked = windowReducer(state, {
    type: "window.presentation_changed",
    windowId: "locked-presentation",
    presentation: "closed",
  });
  assert.equal(blocked, state);
  const stillOpen = blocked.windows[0];
  assert.ok(stillOpen);
  assert.equal(windowPresentation(stillOpen), "desktop");

  state = windowReducer(state, {
    type: "window.lock_toggled",
    windowId: "locked-presentation",
  });
  state = windowReducer(state, {
    type: "window.presentation_changed",
    windowId: "locked-presentation",
    presentation: "closed",
  });
  const closed = state.windows[0];
  assert.ok(closed);
  assert.equal(windowPresentation(closed), "closed");
});

test("legacy hidden layout records migrate to closed instead of minimized", () => {
  const legacy = layoutSnapshot(
    [
      {
        window_id: "legacy-hidden",
        kind: "workspace_summary",
        target_id: "workspace-legacy",
        component_id: null,
        view_id: null,
        style_profile_ref: null,
        browser_url: null,
        browser_label: null,
        rect: { x: 20, y: 20, width: 640, height: 480 },
        z_order: 1,
        maximized: false,
        hidden: true,
        locked: true,
      },
    ],
    null,
    3,
  );
  const state = windowReducer(withViewport(), {
    type: "layout.loaded",
    snapshot: legacy,
    personalWorkspaceId: "workspace-legacy",
  });
  const restored = state.windows[0];
  assert.ok(restored);
  assert.equal(windowPresentation(restored), "closed");
  assert.equal(
    createLayoutSnapshot(state).desktops[0]?.windows[0]?.presentation,
    "closed",
  );
});

test("instance suspension closes every component projection without deleting it", () => {
  const instanceId = "instance-suspend-shared";
  const first = componentBinding("binding-suspend-one", "main", instanceId);
  let state = windowReducer(withViewport(1_000, 700), {
    type: "window.open",
    window: componentWindowFromBinding(first),
  });
  state = windowReducer(state, { type: "desktop.created" });
  const second = componentBinding("binding-suspend-two", "main", instanceId);
  state = windowReducer(state, {
    type: "window.open",
    window: componentWindowFromBinding(second),
  });
  const rects = new Map(
    state.windows
      .filter((window) => window.kind === "component_view")
      .map((window) => [window.desktopId, window.rect]),
  );

  state = windowReducer(state, {
    type: "window.instance_suspended",
    kind: "component_view",
    contextRef: instanceId,
  });
  const suspendedComponents = state.windows.filter(
    (window) => window.kind === "component_view",
  );
  assert.equal(suspendedComponents.length, 2);
  assert.ok(
    suspendedComponents.every(
      (window) =>
        windowPresentation(window) === "closed" &&
        window.rect === rects.get(window.desktopId),
    ),
  );
  assert.equal(
    createLayoutSnapshot(state)
      .desktops.flatMap((desktop) => desktop.windows)
      .filter((window) => window.kind === "component_view").length,
    2,
  );

  state = windowReducer(state, {
    type: "window.open",
    window: componentWindowFromBinding(second),
  });
  assert.equal(
    state.windows.filter((window) => window.kind === "component_view").length,
    2,
  );
  const activeProjection = state.windows.find(
    (window) =>
      window.desktopId === state.activeDesktopId &&
      window.kind === "component_view",
  );
  const inactiveProjection = state.windows.find(
    (window) =>
      window.desktopId !== state.activeDesktopId &&
      window.kind === "component_view",
  );
  assert.ok(activeProjection);
  assert.ok(inactiveProjection);
  assert.equal(windowPresentation(activeProjection), "desktop");
  assert.equal(windowPresentation(inactiveProjection), "closed");
});

test("instance removal bypasses editing locks and removes every desktop projection", () => {
  let state = windowReducer(withViewport(), {
    type: "window.open",
    window: {
      id: "browser-window:browser-remove",
      kind: "browser",
      contextRef: "browser-remove",
      browserUrl: null,
      title: "Browser",
      rect: { x: 80, y: 60, width: 620, height: 420 },
      minWidth: 420,
      minHeight: 260,
      locked: true,
    },
  });
  state = windowReducer(state, { type: "layout.edit_started" });
  state = windowReducer(state, {
    type: "window.instance_removed",
    kind: "browser",
    contextRef: "browser-remove",
  });

  assert.equal(state.layoutMode, "editing");
  assert.equal(state.windows.length, 0);
  state = windowReducer(state, { type: "layout.edit_cancelled" });
  assert.equal(state.windows.length, 0);
});

test("an installed component view style replaces the projection in place", () => {
  let state = windowReducer(withViewport(), {
    type: "window.open",
    window: componentWindowFromBinding(
      componentBinding("binding-style", "fixture.component.view.summary"),
    ),
  });
  const windowId = state.windows[0]?.id;
  assert.ok(windowId);

  state = windowReducer(state, {
    type: "window.style_changed",
    windowId,
    styleProfileRef: "style.reader.compact",
  });

  assert.equal(
    state.windows[0]?.kind === "component_view"
      ? state.windows[0].styleProfileRef
      : null,
    "style.reader.compact",
  );
});

test("renaming an instance updates all desktop projection titles without replacing data identity", () => {
  let state = windowReducer(withViewport(), {
    type: "window.open",
    window: componentWindowFromBinding(
      componentBinding(
        "binding-rename-main",
        "fixture.component.view.summary",
        "instance-rename",
      ),
    ),
  });
  state = windowReducer(state, { type: "desktop.created" });
  const secondaryBinding = componentBinding(
    "binding-rename-secondary",
    "fixture.component.view.summary",
    "instance-rename",
  );
  secondaryBinding.logical_desktop_id = state.activeDesktopId;
  state = windowReducer(state, {
    type: "window.open",
    window: componentWindowFromBinding(secondaryBinding),
  });

  state = windowReducer(state, {
    type: "window.component_instance_renamed",
    contextRef: "instance-rename",
    label: "阅读摘录",
  });

  assert.deepEqual(
    state.windows
      .filter((window) => window.kind === "component_view")
      .map((window) => [window.contextRef, window.title]),
    [
      ["instance-rename", "阅读摘录"],
      ["instance-rename", "阅读摘录"],
    ],
  );
});

test("layout restore binds geometry only to the same stable component instance", () => {
  let state = windowReducer(withViewport(1_000, 700), {
    type: "layout.loaded",
    personalWorkspaceId: "workspace-01",
    snapshot: layoutSnapshot(
      [
        {
          window_id: "saved-component-window",
          kind: "component_view",
          target_id: "instance-01",
          component_id: "fixture.component",
          view_id: "fixture.component.view.summary",
          style_profile_ref: "component.reader.default",
          browser_url: null,
          browser_label: null,
          rect: { x: 210, y: 140, width: 620, height: 440 },
          z_order: 3,
          maximized: false,
          hidden: false,
          locked: true,
        },
      ],
      "saved-component-window",
      2,
    ),
  });
  assert.equal(state.windows.length, 0);
  assert.equal(state.pendingLayoutWindows.length, 1);
  assert.equal(
    createLayoutSnapshot(state).desktops[0]?.windows[0]?.target_id,
    "instance-01",
  );
  state = windowReducer(state, {
    type: "window.open",
    window: componentWindowFromBinding(
      componentBinding(
        "binding-02",
        "fixture.component.view.summary",
        "instance-02",
      ),
    ),
  });
  assert.deepEqual(state.windows[0]?.rect, {
    x: 96,
    y: 72,
    width: 700,
    height: 520,
  });
  assert.equal(state.pendingLayoutWindows.length, 1);
  state = windowReducer(state, {
    type: "window.open",
    window: componentWindowFromBinding(
      componentBinding(
        "binding-01",
        "fixture.component.view.summary",
        "instance-01",
      ),
    ),
  });
  assert.deepEqual(
    state.windows.find(
      (window) =>
        window.kind === "component_view" && window.instanceId === "instance-01",
    )?.rect,
    {
      x: 210,
      y: 140,
      width: 620,
      height: 440,
    },
  );
  assert.equal(state.pendingLayoutWindows.length, 0);
  assert.deepEqual(
    createLayoutSnapshot(state).desktops[0]?.windows.map(
      (window) => window.target_id,
    ),
    ["instance-01", "instance-02"],
  );
});

test("component rebind preserves geometry and the selected view style", () => {
  let state = windowReducer(withViewport(1_100, 760), {
    type: "window.open",
    window: componentWindowFromBinding(
      componentBinding(
        "binding-rebind-a",
        "fixture.component.view.summary",
        "instance-rebind",
      ),
    ),
  });
  state = windowReducer(state, {
    type: "window.move",
    windowId: "binding-rebind-a",
    x: 240,
    y: 160,
  });
  state = windowReducer(state, {
    type: "window.style_changed",
    windowId: "binding-rebind-a",
    styleProfileRef: "style.reader.compact",
  });
  const restoredRect = state.windows[0]?.rect;

  state = windowReducer(state, {
    type: "window.open",
    window: componentWindowFromBinding(
      componentBinding(
        "binding-rebind-b",
        "fixture.component.view.summary",
        "instance-rebind",
      ),
    ),
  });

  assert.equal(state.windows.length, 1);
  assert.deepEqual(state.windows[0]?.rect, restoredRect);
  assert.equal(
    state.windows[0]?.kind === "component_view"
      ? state.windows[0].styleProfileRef
      : null,
    "style.reader.compact",
  );
});

test("component restore is exact when multiple instance activation order is reversed", () => {
  const componentWindows: DesktopLayoutWindow[] = [
    {
      window_id: "saved-component-a",
      kind: "component_view",
      target_id: "saved-instance-a",
      component_id: "fixture.component",
      view_id: "fixture.component.view.summary",
      style_profile_ref: "style.reader.compact",
      browser_url: null,
      browser_label: null,
      rect: { x: 130, y: 90, width: 610, height: 410 },
      z_order: 1,
      maximized: false,
      hidden: false,
      locked: true,
    },
    {
      window_id: "saved-component-b",
      kind: "component_view",
      target_id: "saved-instance-b",
      component_id: "fixture.component",
      view_id: "fixture.component.view.summary",
      style_profile_ref: "style.reader.wide",
      browser_url: null,
      browser_label: null,
      rect: { x: 360, y: 220, width: 600, height: 400 },
      z_order: 2,
      maximized: false,
      hidden: false,
      locked: true,
    },
  ];
  let state = windowReducer(withViewport(1_200, 820), {
    type: "layout.loaded",
    personalWorkspaceId: "workspace-01",
    snapshot: layoutSnapshot(componentWindows, "saved-component-b", 5),
  });

  const bindingB = componentBinding(
    "runtime-binding-b",
    "fixture.component.view.summary",
    "saved-instance-b",
  );
  bindingB.style_profile_ref = "style.reader.wide";
  state = windowReducer(state, {
    type: "window.open",
    window: componentWindowFromBinding(bindingB),
  });
  assert.equal(state.windows.length, 1);
  assert.deepEqual(state.windows[0]?.rect, componentWindows[1]?.rect);
  assert.equal(
    state.windows[0]?.kind === "component_view"
      ? state.windows[0].styleProfileRef
      : null,
    "style.reader.wide",
  );
  assert.equal(state.pendingLayoutWindows.length, 1);
  assert.equal(
    createLayoutSnapshot(state).desktops[0]?.windows.some(
      (window) => window.target_id === "saved-instance-a",
    ),
    true,
  );

  const bindingA = componentBinding(
    "runtime-binding-a",
    "fixture.component.view.summary",
    "saved-instance-a",
  );
  bindingA.style_profile_ref = "style.reader.compact";
  state = windowReducer(state, {
    type: "window.open",
    window: componentWindowFromBinding(bindingA),
  });
  assert.equal(state.windows.length, 2);
  assert.deepEqual(state.windows[1]?.rect, componentWindows[0]?.rect);
  assert.equal(state.pendingLayoutWindows.length, 0);
});

test("one instance restores independent bindings and styles on two logical desktops", () => {
  const primary: DesktopLayoutWindow = {
    window_id: "saved-primary",
    kind: "component_view",
    target_id: "instance-shared",
    component_id: "fixture.component",
    view_id: "fixture.component.view.summary",
    style_profile_ref: "style.reader.compact",
    browser_url: null,
    browser_label: null,
    rect: { x: 40, y: 60, width: 560, height: 400 },
    z_order: 1,
    maximized: false,
    hidden: false,
    locked: true,
  };
  const secondary: DesktopLayoutWindow = {
    ...primary,
    window_id: "saved-secondary",
    style_profile_ref: "style.reader.wide",
    rect: { x: 180, y: 120, width: 760, height: 500 },
  };
  const snapshot = layoutSnapshot([primary], "saved-primary", 6);
  snapshot.desktops.push({
    desktop_id: "desktop.2",
    name: "妗岄潰 2",
    windows: [secondary],
    active_window_id: "saved-secondary",
  });
  let state = windowReducer(withViewport(1_200, 820), {
    type: "layout.loaded",
    personalWorkspaceId: "workspace-01",
    snapshot,
  });
  const primaryBinding = componentBinding(
    "binding-primary",
    "fixture.component.view.summary",
    "instance-shared",
  );
  primaryBinding.style_profile_ref = "style.reader.compact";
  state = windowReducer(state, {
    type: "window.open",
    window: componentWindowFromBinding(primaryBinding),
  });
  assert.equal(state.windows.length, 1);
  assert.equal(state.pendingLayoutWindows.length, 1);

  state = windowReducer(state, {
    type: "desktop.switched",
    desktopId: "desktop.2",
  });
  assert.equal(activeDesktopWindows(state).length, 0);
  const secondaryBinding = componentBinding(
    "binding-secondary",
    "fixture.component.view.summary",
    "instance-shared",
  );
  secondaryBinding.logical_desktop_id = "desktop.2";
  secondaryBinding.style_profile_ref = "style.reader.wide";
  state = windowReducer(state, {
    type: "window.open",
    window: componentWindowFromBinding(secondaryBinding),
  });
  assert.equal(state.pendingLayoutWindows.length, 0);
  assert.equal(state.windows.length, 2);
  assert.deepEqual(
    state.windows.map((window) => [
      window.desktopId,
      window.id,
      window.kind === "component_view" ? window.styleProfileRef : null,
    ]),
    [
      ["desktop.main", "binding-primary", "style.reader.compact"],
      ["desktop.2", "binding-secondary", "style.reader.wide"],
    ],
  );
  assert.equal(activeDesktopWindows(state).length, 1);
});

test("startup selects only visible projections on the active desktop and flags invalid metadata", () => {
  const visible: DesktopLayoutWindow = {
    window_id: "visible-component",
    kind: "component_view",
    target_id: "instance-visible",
    component_id: "fixture.component",
    view_id: "fixture.component.view.summary",
    style_profile_ref: "style.reader.compact",
    browser_url: null,
    browser_label: null,
    rect: { x: 40, y: 60, width: 560, height: 400 },
    z_order: 1,
    maximized: false,
    hidden: false,
    locked: true,
  };
  const hidden = {
    ...visible,
    window_id: "hidden-component",
    target_id: "instance-hidden",
    hidden: true,
  };
  const invalid = {
    ...visible,
    window_id: "invalid-component",
    target_id: "instance-invalid",
    component_id: null,
    hidden: true,
  };
  const snapshot = layoutSnapshot(
    [visible, hidden, invalid],
    "visible-component",
    8,
  );
  snapshot.desktops.push({
    desktop_id: "desktop.2",
    name: "桌面 2",
    windows: [
      {
        ...visible,
        window_id: "inactive-component",
        target_id: "instance-inactive",
      },
    ],
    active_window_id: "inactive-component",
  });
  const state = windowReducer(withViewport(1_200, 820), {
    type: "layout.loaded",
    personalWorkspaceId: "workspace-01",
    snapshot,
  });

  assert.deepEqual(
    pendingComponentProjections(state).map(
      (projection) => projection.instanceId,
    ),
    ["instance-visible"],
  );
  assert.deepEqual(
    pendingComponentProjections(state, "desktop.2").map(
      (projection) => projection.instanceId,
    ),
    ["instance-inactive"],
  );
  assert.deepEqual(invalidPendingComponentProjections(state), [
    {
      desktopId: "desktop.main",
      windowId: "invalid-component",
      instanceId: "instance-invalid",
      componentId: null,
      reason: "component_id_missing",
    },
  ]);
  assert.equal(
    state.windows.length,
    0,
    "no component renderer mounts before activation",
  );
});

test("maximized layouts restore the viewport and retain restore geometry", () => {
  const workspaceId = "workspace-01";
  let state = windowReducer(withViewport(1_000, 700), {
    type: "layout.loaded",
    personalWorkspaceId: workspaceId,
    snapshot: layoutSnapshot(
      [
        {
          window_id: "legacy-maximized",
          kind: "workspace_summary",
          target_id: workspaceId,
          component_id: null,
          view_id: null,
          style_profile_ref: null,
          browser_url: null,
          browser_label: null,
          rect: { x: 120, y: 80, width: 560, height: 340 },
          z_order: 1,
          maximized: true,
          hidden: false,
          locked: true,
        },
      ],
      "legacy-maximized",
      3,
    ),
  });
  assert.equal(state.windows[0]?.maximized, true);
  assert.deepEqual(state.windows[0]?.rect, {
    x: 0,
    y: 0,
    width: 1_280,
    height: 800,
  });
  assert.deepEqual(state.windows[0]?.restoreRect, {
    x: 120,
    y: 80,
    width: 560,
    height: 340,
  });
  state = windowReducer(state, {
    type: "window.viewport_changed",
    viewport: { width: 1_000, height: 700 },
  });
  state = windowReducer(state, {
    type: "layout.host_restore_completed",
    revision: 3,
    layoutEpoch: state.layoutEpoch,
    desktopId: state.activeDesktopId,
    viewport: { width: 1_000, height: 700 },
  });
  assert.deepEqual(state.windows[0]?.rect, {
    x: 0,
    y: 0,
    width: 1_000,
    height: 700,
  });
});

test("move resize and viewport changes keep the full window reachable", () => {
  let state = openWindow(withViewport(), "one");
  state = windowReducer(state, { type: "layout.edit_started" });
  state = windowReducer(state, {
    type: "window.move",
    windowId: "one",
    x: -500,
    y: 900,
  });
  let window = state.windows[0];
  assert.deepEqual(window?.rect, { x: 0, y: 280, width: 500, height: 320 });

  state = windowReducer(state, {
    type: "window.resize",
    windowId: "one",
    rect: { x: 0, y: 0, width: 2_000, height: 2_000 },
  });
  window = state.windows[0];
  assert.deepEqual(window?.rect, { x: 0, y: 0, width: 900, height: 600 });

  state = windowReducer(state, {
    type: "window.viewport_changed",
    viewport: { width: 640, height: 420 },
  });
  assert.deepEqual(state.windows[0]?.rect, {
    x: 0,
    y: 0,
    width: 640,
    height: 420,
  });
});

test("close activates the highest remaining ordinary window", () => {
  let state = openWindow(withViewport(), "one");
  state = openWindow(state, "two");
  state = windowReducer(state, { type: "window.close", windowId: "two" });
  assert.equal(state.activeWindowId, "one");
  assert.deepEqual(
    activeDesktopWindows(state).map((window) => window.id),
    ["one"],
  );
  assert.equal(
    state.windows.find((window) => window.id === "two")?.hidden,
    true,
  );
});

test("a per-window lock blocks close until explicitly unlocked", () => {
  let state = openWindow(withViewport(), "one");
  state = windowReducer(state, {
    type: "window.lock_toggled",
    windowId: "one",
  });
  state = windowReducer(state, { type: "window.close", windowId: "one" });
  assert.equal(state.windows[0]?.hidden, false);
  state = windowReducer(state, {
    type: "window.lock_toggled",
    windowId: "one",
  });
  state = windowReducer(state, { type: "window.close", windowId: "one" });
  assert.equal(state.windows[0]?.hidden, true);
});

test("a committed instance removal clears every desktop projection and advances the saved revision", () => {
  let state = windowReducer(withViewport(), {
    type: "window.open",
    window: {
      id: "browser-window:browser-01",
      kind: "browser",
      contextRef: "browser-01",
      browserUrl: "https://example.com/",
      title: "example.com",
      rect: { x: 40, y: 40, width: 720, height: 480 },
      minWidth: 420,
      minHeight: 260,
    },
  });
  state = windowReducer(state, { type: "desktop.created" });
  state = windowReducer(state, {
    type: "window.open",
    window: {
      id: "browser-window:browser-01",
      kind: "browser",
      contextRef: "browser-01",
      browserUrl: "https://example.com/",
      title: "example.com",
      rect: { x: 60, y: 60, width: 680, height: 440 },
      minWidth: 420,
      minHeight: 260,
    },
  });
  assert.equal(
    state.windows.filter((window) => window.kind === "browser").length,
    2,
  );

  state = windowReducer(state, {
    type: "window.instance_remove_committed",
    kind: "browser",
    contextRef: "browser-01",
    revision: 4,
  });

  assert.equal(
    state.windows.filter((window) => window.kind === "browser").length,
    0,
  );
  assert.equal(state.layoutRevision, 4);
  assert.equal(state.activeWindowId, "system-window:ai-conversation");

  const persisted = createLayoutSnapshot(state);
  assert.equal(
    persisted.desktops
      .flatMap((desktop) => desktop.windows)
      .filter((window) => window.kind === "browser").length,
    0,
  );
  const restarted = windowReducer(withViewport(), {
    type: "layout.loaded",
    snapshot: persisted,
    personalWorkspaceId: "workspace-01",
  });
  assert.equal(
    restarted.windows.filter((window) => window.kind === "browser").length,
    0,
  );
});

test("server forum window has an independent persisted workspace target", () => {
  const workspaceId = "d".repeat(32);
  let state = windowReducer(withViewport(), {
    type: "window.open",
    window: {
      id: `server-forum:${workspaceId}`,
      kind: "server_forum",
      contextRef: workspaceId,
      title: "服务器论坛",
      rect: { x: 96, y: 64, width: 820, height: 580 },
      minWidth: 480,
      minHeight: 360,
    },
  });
  const persisted = createLayoutSnapshot(state);
  const saved = persisted.desktops[0]?.windows[0];
  assert.equal(saved?.kind, "server_forum");
  assert.equal(saved?.target_id, workspaceId);

  state = windowReducer(withViewport(), {
    type: "layout.loaded",
    snapshot: persisted,
    personalWorkspaceId: null,
  });
  assert.equal(state.windows[0]?.kind, "server_forum");
  assert.equal(state.windows[0]?.contextRef, workspaceId);
});

test("fixed module windows persist by module ID and restore their registered minimum size", () => {
  let state = windowReducer(withViewport(), {
    type: "window.open",
    window: {
      id: "fixed-module:system.pixel_room",
      kind: "fixed_module",
      contextRef: "system.pixel_room",
      title: "像素桌面",
      rect: { x: 96, y: 64, width: 640, height: 440 },
      minWidth: 360,
      minHeight: 260,
    },
  });
  const persisted = createLayoutSnapshot(state);
  const saved = persisted.desktops[0]?.windows[0];
  assert.equal(saved?.kind, "fixed_module");
  assert.equal(saved?.target_id, "system.pixel_room");
  assert.equal(saved?.component_id, null);
  assert.equal(saved?.browser_url, null);

  if (saved === undefined) assert.fail("fixed module window was not saved");
  saved.rect = { x: 20, y: 20, width: 240, height: 160 };
  state = windowReducer(withViewport(), {
    type: "layout.loaded",
    snapshot: persisted,
    personalWorkspaceId: null,
  });
  assert.equal(state.windows[0]?.kind, "fixed_module");
  assert.equal(state.windows[0]?.contextRef, "system.pixel_room");
  assert.deepEqual(state.windows[0]?.rect, {
    x: 20,
    y: 20,
    width: 360,
    height: 260,
  });
});

test("ending one multimedia instance removes only its layout projections and cannot return through edit cancel", () => {
  let state = withViewport();
  for (const instanceId of ["media-a", "media-b"]) {
    state = windowReducer(state, { type: "window.open", window: {
      id: instanceId, kind: "fixed_module", contextRef: "system.multimedia", title: instanceId,
      moduleInstance: { instanceId, binding: { kind: "session" }, presentation: "page" },
      rect: { x: 96, y: 64, width: 960, height: 680 }, minWidth: 640, minHeight: 420,
    } });
  }
  state = windowReducer(state, { type: "window.open", window: {
    id: "notebook-a", kind: "fixed_module", contextRef: "system.notebook", title: "Notebook",
    moduleInstance: { instanceId: "media-a", binding: { kind: "library" }, presentation: "full" },
    rect: { x: 96, y: 64, width: 960, height: 680 }, minWidth: 640, minHeight: 420,
  } });
  assert.deepEqual(state.windows.map(window => window.id).sort(), ["media-a", "media-b", "notebook-a"]);
  const snapshot = createLayoutSnapshot(state);
  state = windowReducer(withViewport(), { type: "layout.loaded", snapshot, personalWorkspaceId: null });
  assert.deepEqual(state.windows.map(window => window.id).sort(), ["media-a", "media-b", "notebook-a"]);
  state = windowReducer(state, { type: "layout.edit_started" });
  state = windowReducer(state, { type: "window.module_instance_removed", moduleId: "system.multimedia", instanceId: "media-a" });
  state = windowReducer(state, { type: "layout.edit_cancelled" });
  assert.deepEqual(state.windows.map(window => window.id).sort(), ["media-b", "notebook-a"]);
  const saved = createLayoutSnapshot(state).desktops.flatMap(desktop => desktop.windows);
  assert.equal(saved.some(window => window.target_id === "system.multimedia" && window.module_instance?.instance_id === "media-a"), false);
  assert.equal(saved.some(window => window.target_id === "system.multimedia" && window.module_instance?.instance_id === "media-b"), true);
});

test("local file windows keep distinct session IDs while replaying the same ID only focuses its existing record", () => {
  let state = withViewport();
  const open = (id: string, contextRef = "system.local_file_manager") => {
    state = windowReducer(state, { type: "window.open", window: { id, kind: "fixed_module", contextRef,
      title: "File", rect: { x: 96, y: 64, width: 680, height: 480 }, minWidth: 360, minHeight: 280 } });
  };
  for (let index = 0; index < 5; index += 1) open(`file-${index}`);
  assert.deepEqual(state.windows.map(window => window.id), ["file-0", "file-1", "file-2", "file-3", "file-4"]);
  open("file-1");
  assert.equal(state.windows.length, 5);
  assert.equal(state.activeWindowId, "file-1");
  open("pixel-1", "system.pixel_room");
  open("pixel-2", "system.pixel_room");
  assert.equal(state.windows.filter(window => window.contextRef === "system.pixel_room").length, 1);
  assert.equal(state.windows.find(window => window.contextRef === "system.pixel_room")?.id, "pixel-1");
});

test("distinct local file windows survive layout restore and remain independent on non-current desktops", () => {
  let state = withViewport();
  const open = (id: string) => {
    state = windowReducer(state, { type: "window.open", window: { id, kind: "fixed_module",
      contextRef: "system.local_file_manager", title: "File", rect: { x: 96, y: 64, width: 680, height: 480 },
      minWidth: 360, minHeight: 280 } });
  };
  const firstDesktop = state.activeDesktopId;
  open("first-1");
  open("first-2");
  state = windowReducer(state, { type: "desktop.created" });
  const secondDesktop = state.activeDesktopId;
  open("second-1");
  open("second-2");
  const snapshot = createLayoutSnapshot(state);
  state = windowReducer(withViewport(), { type: "layout.loaded", snapshot, personalWorkspaceId: null });
  const files = state.windows.filter(window => window.contextRef === "system.local_file_manager");
  assert.equal(files.length, 4);
  assert.deepEqual(files.filter(window => window.desktopId === firstDesktop).map(window => window.id), ["first-1", "first-2"]);
  assert.deepEqual(files.filter(window => window.desktopId === secondDesktop).map(window => window.id), ["second-1", "second-2"]);
  state = windowReducer(state, { type: "desktop.switched", desktopId: firstDesktop });
  open("first-1");
  assert.equal(state.windows.filter(window => window.contextRef === "system.local_file_manager").length, 4);
  assert.equal(state.activeWindowId, "first-1");
});

test("local file layout save and restore retains closed sessions with independent IDs and revisions", () => {
  let state = withViewport(1280, 800);
  const open = (id: string) => {
    state = windowReducer(state, { type: "window.open", window: {
      id, kind: "fixed_module", contextRef: "system.local_file_manager", title: "File",
      rect: { x: 96, y: 64, width: 680, height: 480 }, minWidth: 360, minHeight: 280, locked: false,
    } });
  };
  open("file-one");
  open("file-two");
  const first = createLayoutSnapshot(state);
  assert.deepEqual(first.desktops[0]?.windows.map(window => window.window_id), ["file-one", "file-two"]);
  state = windowReducer(state, { type: "layout.projection_save_succeeded", revision: 1 });
  const savedState = state;
  state = windowReducer(state, { type: "layout.projection_save_succeeded", revision: 0 });
  assert.equal(state, savedState);
  state = windowReducer(state, { type: "window.close", windowId: "file-one" });
  open("file-three");
  const closed = createLayoutSnapshot(state);
  assert.equal(closed.revision, 1);
  const records = closed.desktops[0]?.windows ?? [];
  assert.equal(records.length, 3);
  assert.equal(records.find(window => window.window_id === "file-one")?.presentation, "closed");
  assert.equal(records.find(window => window.window_id === "file-one")?.hidden, true);
  assert.ok(records.every(window => window.target_id === "system.local_file_manager"));
  assert.equal(new Set(records.map(window => window.z_order)).size, 3);
  state = windowReducer(state, { type: "layout.projection_save_succeeded", revision: 2 });
  const persisted = { ...createLayoutSnapshot(state), saved_at_unix_ms: 2 };
  state = windowReducer(withViewport(1280, 800), { type: "layout.loaded", snapshot: persisted, personalWorkspaceId: null });
  assert.equal(state.layoutRevision, 2);
  assert.equal(state.windows.length, 3);
  assert.equal(windowPresentation(state.windows.find(window => window.id === "file-one")!), "closed");
  assert.deepEqual(activeDesktopWindows(state).map(window => window.id).sort(), ["file-three", "file-two"]);
  assert.deepEqual(createLayoutSnapshot(state).desktops, persisted.desktops);
  open("file-four");
  assert.equal(state.windows.length, 4);
  assert.equal(windowPresentation(state.windows.find(window => window.id === "file-one")!), "closed");
});

function closedFileLayout(count: number): WindowManagerState {
  let state = withViewport();
  for (let index = 0; index < count; index += 1) {
    const id = `closed-file-${index}`;
    state = windowReducer(state, {
      type: "window.open",
      window: {
        id,
        kind: "fixed_module",
        contextRef: "system.local_file_manager",
        title: "File",
        rect: { x: 96, y: 64, width: 680, height: 480 },
        minWidth: 360,
        minHeight: 280,
      },
    });
    state = windowReducer(state, { type: "window.close", windowId: id });
  }
  return state;
}

test("native local file layout admission keeps closed records at the exact 127/128 boundary", () => {
  assert.equal(MAX_DESKTOP_LAYOUT_WINDOWS, 128);
  const belowLimit = closedFileLayout(127);
  assert.equal(activeDesktopWindows(belowLimit).length, 0);
  assert.equal(hasLocalFilesWindowLayoutCapacity(belowLimit, true), true);

  const atLimit = closedFileLayout(128);
  const snapshot = createLayoutSnapshot(atLimit);
  assert.equal(activeDesktopWindows(atLimit).length, 0);
  assert.equal(hasLocalFilesWindowLayoutCapacity(atLimit, true), false);
  assert.deepEqual(createLayoutSnapshot(atLimit), snapshot);
  assert.deepEqual(
    snapshot.desktops[0]?.windows.map((window) => window.window_id),
    Array.from({ length: 128 }, (_, index) => `closed-file-${index}`),
  );
  assert.ok(
    snapshot.desktops[0]?.windows.every(
      (window) => window.presentation === "closed",
    ),
  );
});

test("native local file layout admission counts other window kinds and closed pending projections", () => {
  const state = openWindow(closedFileLayout(126), "summary");
  assert.equal(hasLocalFilesWindowLayoutCapacity(state, true), true);
  const component = windowReducer(withViewport(), {
    type: "window.open",
    window: componentWindowFromBinding(
      componentBinding(
        "pending-binding",
        "fixture.component.view.summary",
        "pending-instance",
      ),
    ),
  });
  const pending = createLayoutSnapshot(component).desktops[0]?.windows[0];
  assert.ok(pending);
  const full: WindowManagerState = {
    ...state,
    pendingLayoutWindows: [
      {
        desktopId: state.activeDesktopId,
        window: { ...pending, presentation: "closed", hidden: true },
      },
    ],
  };
  assert.equal(createLayoutSnapshot(full).desktops[0]?.windows.length, 128);
  assert.equal(hasLocalFilesWindowLayoutCapacity(full, true), false);
});

test("native local file layout admission uses snapshot pending-component deduplication", () => {
  const state = windowReducer(closedFileLayout(126), {
    type: "window.open",
    window: componentWindowFromBinding(
      componentBinding(
        "materialized-binding",
        "fixture.component.view.summary",
        "materialized-instance",
      ),
    ),
  });
  const component = createLayoutSnapshot(state).desktops[0]?.windows.find(
    (window) => window.kind === "component_view",
  );
  assert.ok(component);
  const duplicated: WindowManagerState = {
    ...state,
    pendingLayoutWindows: [
      { desktopId: state.activeDesktopId, window: component },
    ],
  };
  assert.equal(createLayoutSnapshot(duplicated).desktops[0]?.windows.length, 127);
  assert.equal(hasLocalFilesWindowLayoutCapacity(duplicated, true), true);
  const full: WindowManagerState = {
    ...duplicated,
    pendingLayoutWindows: [
      ...duplicated.pendingLayoutWindows,
      {
        desktopId: state.activeDesktopId,
        window: {
          ...component,
          window_id: "another-pending-window",
          target_id: "another-pending-instance",
        },
      },
    ],
  };
  assert.equal(createLayoutSnapshot(full).desktops[0]?.windows.length, 128);
  assert.equal(hasLocalFilesWindowLayoutCapacity(full, true), false);
});

test("native local file layout admission only counts the current desktop and rejects an unknown native target", () => {
  const full = closedFileLayout(128);
  const other = windowReducer(full, { type: "desktop.created" });
  assert.notEqual(other.activeDesktopId, full.activeDesktopId);
  assert.equal(hasLocalFilesWindowLayoutCapacity(other, true), true);
  const switchedBack = windowReducer(other, {
    type: "desktop.switched",
    desktopId: full.activeDesktopId,
  });
  assert.equal(hasLocalFilesWindowLayoutCapacity(switchedBack, true), false);
  assert.equal(
    hasLocalFilesWindowLayoutCapacity(
      { ...full, activeDesktopId: "desktop.unknown" },
      true,
    ),
    false,
  );
});

test("native local file layout admission leaves remote scope and the shared reducer unrestricted", () => {
  const full = closedFileLayout(128);
  assert.equal(hasLocalFilesWindowLayoutCapacity(full, false), true);
  const remote = openWindow(full, "remote-over-native-limit");
  assert.equal(createLayoutSnapshot(remote).desktops[0]?.windows.length, 129);
  assert.equal(hasLocalFilesWindowLayoutCapacity(remote, false), true);
  assert.equal(hasLocalFilesWindowLayoutCapacity(remote, true), false);
  assert.ok(
    remote.windows
      .slice(0, 128)
      .every((window) => windowPresentation(window) === "closed"),
  );
});

test("revoked forum permission removes every persisted forum projection", () => {
  const workspaceId = "e".repeat(32);
  let state = windowReducer(withViewport(), {
    type: "window.open",
    window: {
      id: `server-forum:${workspaceId}`,
      kind: "server_forum",
      contextRef: workspaceId,
      title: "服务器论坛",
      rect: { x: 96, y: 64, width: 820, height: 580 },
      minWidth: 480,
      minHeight: 360,
    },
  });
  state = windowReducer(state, { type: "desktop.created" });
  state = windowReducer(state, {
    type: "window.open",
    window: {
      id: `server-forum:${workspaceId}`,
      kind: "server_forum",
      contextRef: workspaceId,
      title: "服务器论坛",
      rect: { x: 120, y: 80, width: 760, height: 520 },
      minWidth: 480,
      minHeight: 360,
    },
  });

  state = windowReducer(state, {
    type: "window.instance_remove_committed",
    kind: "server_forum",
    contextRef: workspaceId,
    revision: 9,
  });
  assert.equal(
    state.windows.filter((window) => window.kind === "server_forum").length,
    0,
  );
  assert.equal(state.layoutRevision, 9);

  const persisted = createLayoutSnapshot(state);
  assert.ok(
    persisted.desktops.every((desktop) =>
      desktop.windows.every((window) => window.kind !== "server_forum"),
    ),
  );
  const restored = windowReducer(withViewport(), {
    type: "layout.loaded",
    snapshot: persisted,
    personalWorkspaceId: null,
  });
  assert.equal(
    restored.windows.filter((window) => window.kind === "server_forum").length,
    0,
  );
});

test("a workspace supports five isolated desktops with shared instance references", () => {
  let state = openWindow(withViewport(), "one");
  for (let index = 0; index < 4; index += 1) {
    state = windowReducer(state, { type: "desktop.created" });
  }
  assert.equal(state.desktops.length, 5);
  state = windowReducer(state, { type: "desktop.created" });
  assert.equal(state.desktops.length, 5);
  assert.deepEqual(
    activeDesktopWindows(state).map((window) => window.kind),
    ["ai_conversation"],
  );

  state = openWindow(state, "one");
  assert.equal(state.windows.filter((window) => window.id === "one").length, 2);
  state = windowReducer(state, {
    type: "desktop.switched",
    desktopId: "desktop.main",
  });
  assert.deepEqual(
    activeDesktopWindows(state).map((window) => window.id),
    ["one"],
  );
});

test("host size and UI scale only change while editing and persist in v2", () => {
  let state = withViewport();
  state = windowReducer(state, {
    type: "window.host_resized",
    size: { width: 1_500, height: 900 },
  });
  assert.deepEqual(state.hostWindowSize, { width: 1_280, height: 800 });
  state = windowReducer(state, { type: "layout.edit_started" });
  state = windowReducer(state, {
    type: "window.host_resized",
    size: { width: 1_500, height: 900 },
  });
  state = windowReducer(state, {
    type: "layout.ui_scale_changed",
    scale: 1.5,
  });
  const snapshot = createLayoutSnapshot(state);
  assert.deepEqual(snapshot.host_window, { width: 1_500, height: 900 });
  assert.deepEqual(snapshot.desktops[0]?.host_window, snapshot.host_window);
  assert.equal(snapshot.ui_scale, 1.5);
});

test("logical desktop sizes survive save, reload, switching, and edit cancellation", () => {
  const small = { width: 1_000, height: 720 };
  const large = { width: 1_900, height: 1_180 };
  const settle = (state: WindowManagerState, width = state.hostWindowSize.width - 100) => windowReducer(state, {
    type: "layout.host_restore_completed", revision: state.layoutRevision,
    layoutEpoch: state.layoutEpoch, desktopId: state.activeDesktopId,
    viewport: { width, height: state.hostWindowSize.height - 80 },
  });
  const edit = (state: WindowManagerState, size: WindowManagerState["hostWindowSize"]) => windowReducer(
    windowReducer(state, { type: "layout.edit_started" }), { type: "window.host_resized", size },
  );
  let state = edit(withViewport(), small);
  state = windowReducer(state, { type: "layout.save_succeeded", revision: 1 });
  state = settle(windowReducer(state, { type: "desktop.created", name: "Large" }));
  const largeDesktopId = state.activeDesktopId;
  state = edit(state, large);
  state = windowReducer(state, { type: "layout.save_succeeded", revision: 2 });
  const snapshot = { ...createLayoutSnapshot(state), saved_at_unix_ms: 1 };
  assert.deepEqual(snapshot.host_window, large);
  assert.deepEqual(snapshot.desktops.map((desktop) => desktop.host_window), [small, large]);
  state = settle(windowReducer(withViewport(), { type: "layout.loaded", snapshot, personalWorkspaceId: null }));
  assert.deepEqual(state.hostWindowSize, large);
  const switched = windowReducer(state, { type: "desktop.switched", desktopId: "desktop.main" });
  assert.deepEqual(switched.hostWindowSize, small);
  assert.equal(switched.hostRestorePending, true);
  assert.equal(windowReducer(switched, {
    type: "layout.host_restore_completed", revision: switched.layoutRevision,
    layoutEpoch: switched.layoutEpoch, desktopId: largeDesktopId,
    viewport: { width: 500, height: 300 },
  }), switched);
  state = edit(settle(switched), large);
  state = windowReducer(state, { type: "layout.edit_cancelled" });
  assert.deepEqual(state.hostWindowSize, small);
  assert.deepEqual(createLayoutSnapshot(state).desktops.map((desktop) => desktop.host_window), [small, large]);
});

test("a smaller surface cannot clamp dormant desktop rectangles or late component geometry", () => {
  const rect = { x: 1_100, y: 540, width: 700, height: 520 };
  const binding = { ...componentBinding("wide-binding", "fixture.component.view.summary", "wide-instance"), logical_desktop_id: "desktop.2" };
  const snapshot = layoutSnapshot([], null, 4);
  snapshot.host_window = { width: 1_000, height: 680 };
  snapshot.desktops.push({
    desktop_id: "desktop.2", name: "Wide", host_window: { width: 2_000, height: 1_200 },
    active_window_id: "wide-ai",
    windows: [
      { window_id: "wide-ai", kind: "ai_conversation", target_id: "system.ai-conversation", component_id: null,
        view_id: null, style_profile_ref: null, browser_url: null, browser_label: null, rect,
        z_order: 1, maximized: true, hidden: false, locked: true },
      { window_id: "wide-component", kind: "component_view", target_id: binding.instance_id, component_id: binding.component_id,
        view_id: binding.view_id, style_profile_ref: binding.style_profile_ref, browser_url: null, browser_label: null, rect,
        z_order: 2, maximized: false, hidden: false, locked: true },
    ],
  });
  let state = windowReducer(withViewport(), { type: "layout.loaded", snapshot, personalWorkspaceId: null });
  state = windowReducer(state, { type: "layout.host_restore_completed", revision: state.layoutRevision,
    layoutEpoch: state.layoutEpoch, desktopId: state.activeDesktopId, viewport: { width: 800, height: 500 } });
  state = windowReducer(state, { type: "window.component_projection_materialized", desktopId: "desktop.2", binding });
  state = windowReducer(state, { type: "window.viewport_changed", viewport: { width: 700, height: 420 } });
  assert.equal(state.activeDesktopId, "desktop.main");
  assert.deepEqual(state.viewport, { width: 700, height: 420 });
  assert.deepEqual(createLayoutSnapshot(state).desktops[1]?.windows.map((window) => window.rect), [rect, rect]);

  state = windowReducer(state, { type: "desktop.switched", desktopId: "desktop.2" });
  assert.equal(windowReducer(state, { type: "window.viewport_changed", viewport: { width: 600, height: 400 } }), state);
  state = windowReducer(state, { type: "layout.host_restore_completed", revision: state.layoutRevision,
    layoutEpoch: state.layoutEpoch, desktopId: state.activeDesktopId, viewport: { width: 1_900, height: 1_130 } });
  assert.deepEqual(state.windows.find((window) => window.id === "wide-ai")?.rect, { x: 0, y: 0, width: 1_900, height: 1_130 });
  assert.deepEqual(createLayoutSnapshot(state).desktops[1]?.windows.map((window) => window.rect), [rect, rect]);
});

test("saved window geometry survives the temporary pre-restore viewport", () => {
  const saved = {
    ...layoutSnapshot(
      [
        {
          window_id: "system-window:ai-conversation",
          kind: "ai_conversation",
          target_id: "system.ai-conversation",
          component_id: null,
          view_id: null,
          style_profile_ref: null,
          browser_url: null,
          browser_label: null,
          rect: { x: 1_420, y: 760, width: 680, height: 520 },
          z_order: 1,
          maximized: false,
          hidden: false,
          locked: true,
        },
      ],
      "system-window:ai-conversation",
      8,
    ),
    host_window: { width: 2_400, height: 1_400 },
  };
  let state = windowReducer(withViewport(900, 600), {
    type: "layout.loaded",
    snapshot: saved,
    personalWorkspaceId: "workspace-01",
  });
  assert.deepEqual(state.windows[0]?.rect, {
    x: 1_420,
    y: 760,
    width: 680,
    height: 520,
  });

  state = windowReducer(state, {
    type: "window.viewport_changed",
    viewport: { width: 910, height: 610 },
  });
  assert.equal(state.windows[0]?.rect.x, 1_420);
  state = windowReducer(state, {
    type: "window.viewport_changed",
    viewport: { width: 2_300, height: 1_360 },
  });
  state = windowReducer(state, {
    type: "layout.host_restore_completed",
    revision: 8,
    layoutEpoch: state.layoutEpoch,
    desktopId: state.activeDesktopId,
    viewport: { width: 2_300, height: 1_360 },
  });
  assert.deepEqual(state.windows[0]?.rect, {
    x: 1_420,
    y: 760,
    width: 680,
    height: 520,
  });
});

test("stale host restore completion cannot clamp or unlock a newer layout", () => {
  const saved = {
    ...layoutSnapshot(
      [
        {
          window_id: "system-window:ai-conversation",
          kind: "ai_conversation",
          target_id: "system.ai-conversation",
          component_id: null,
          view_id: null,
          style_profile_ref: null,
          browser_url: null,
          browser_label: null,
          rect: { x: 1_420, y: 760, width: 680, height: 520 },
          z_order: 1,
          maximized: false,
          hidden: false,
          locked: true,
        },
      ],
      "system-window:ai-conversation",
      11,
    ),
    host_window: { width: 2_400, height: 1_400 },
  };
  let state = windowReducer(withViewport(900, 600), {
    type: "layout.loaded",
    snapshot: saved,
    personalWorkspaceId: "workspace-01",
  });

  state = windowReducer(state, {
    type: "layout.host_restore_completed",
    revision: 10,
    layoutEpoch: state.layoutEpoch,
    desktopId: state.activeDesktopId,
    viewport: { width: 900, height: 600 },
  });
  assert.equal(state.hostRestorePending, true);
  assert.equal(state.windows[0]?.rect.x, 1_420);

  const editingAttempt = windowReducer(state, { type: "layout.edit_started" });
  assert.equal(editingAttempt.layoutMode, "locked");
  assert.equal(editingAttempt.hostRestorePending, true);

  state = windowReducer(state, {
    type: "layout.host_restore_completed",
    revision: 11,
    layoutEpoch: state.layoutEpoch,
    desktopId: state.activeDesktopId,
    viewport: { width: 2_300, height: 1_360 },
  });
  assert.equal(state.hostRestorePending, false);
  assert.deepEqual(state.windows[0]?.rect, {
    x: 1_420,
    y: 760,
    width: 680,
    height: 520,
  });
});

test("host restore abort releases editing without rewriting saved geometry", () => {
  const saved = {
    ...layoutSnapshot(
      [
        {
          window_id: "system-window:ai-conversation",
          kind: "ai_conversation",
          target_id: "system.ai-conversation",
          component_id: null,
          view_id: null,
          style_profile_ref: null,
          browser_url: null,
          browser_label: null,
          rect: { x: 1_420, y: 760, width: 680, height: 520 },
          z_order: 1,
          maximized: false,
          hidden: false,
          locked: true,
        },
      ],
      "system-window:ai-conversation",
      12,
    ),
    host_window: { width: 2_400, height: 1_400 },
  };
  let state = windowReducer(withViewport(900, 600), {
    type: "layout.loaded",
    snapshot: saved,
    personalWorkspaceId: "workspace-01",
  });
  const savedRect = state.windows[0]?.rect;

  state = windowReducer(state, {
    type: "layout.host_restore_aborted",
    revision: 12,
    layoutEpoch: state.layoutEpoch,
    desktopId: state.activeDesktopId,
  });
  assert.equal(state.hostRestorePending, false);
  assert.deepEqual(state.windows[0]?.rect, savedRect);

  state = windowReducer(state, { type: "layout.edit_started" });
  assert.equal(state.layoutMode, "editing");
});

function componentBinding(
  bindingId: string,
  viewId: string,
  instanceId = "instance-01",
): ComponentViewBinding {
  return {
    binding_id: bindingId,
    instance_id: instanceId,
    component_id: "fixture.component",
    component_version: "1.0.0",
    title: "Component Fixture",
    view_id: viewId,
    view_kind: "window",
    trust_level: "system",
    render_target: {
      kind: "host_builtin",
      renderer_id: "renderer.fixture",
    },
    geometry: {
      min_width: 320,
      min_height: 240,
      default_width: 700,
      default_height: 520,
      max_width: 800,
      max_height: 600,
      resizable: true,
    },
    desktop_session_id: "desktop-01",
    logical_desktop_id: "desktop.main",
    viewport_style_id: "fixture.component.style.default",
    style_profile_ref: "component.reader.default",
    background_policy: "none",
    effect_ids: [],
    state: "active",
    revision: 1,
  };
}

test("late component materialization stays on its requested desktop", () => {
  let state = windowReducer(withViewport(1_000, 700), {
    type: "desktop.created",
  });
  const currentDesktopId = state.activeDesktopId;
  assert.notEqual(currentDesktopId, "desktop.main");
  const binding = componentBinding(
    "binding-delayed",
    "fixture.component.view.summary",
    "instance-delayed",
  );

  state = windowReducer(state, {
    type: "window.component_projection_materialized",
    desktopId: "desktop.main",
    binding,
  });

  assert.equal(state.activeDesktopId, currentDesktopId);
  assert.equal(state.activeWindowId, "system-window:ai-conversation");
  assert.equal(state.windows.length, 2);
  const materialized = state.windows.find(
    (window) => window.id === "binding-delayed",
  );
  assert.equal(materialized?.desktopId, "desktop.main");
  assert.equal(
    materialized?.kind === "component_view"
      ? materialized.backgroundPolicy
      : null,
    "none",
  );
  assert.equal(
    state.desktops.find((desktop) => desktop.desktopId === "desktop.main")
      ?.activeWindowId,
    "binding-delayed",
  );

  const mismatched = { ...binding, logical_desktop_id: currentDesktopId };
  assert.equal(
    windowReducer(state, {
      type: "window.component_projection_materialized",
      desktopId: "desktop.main",
      binding: mismatched,
    }),
    state,
  );
});

test("deleting a desktop removes its pending projection before activation settles", () => {
  const snapshot = layoutSnapshot([], null, 9);
  snapshot.desktops.push({
    desktop_id: "desktop.2",
    name: "桌面 2",
    windows: [
      {
        window_id: "pending-on-deleted-desktop",
        kind: "component_view",
        target_id: "instance-delayed-delete",
        component_id: "fixture.component",
        view_id: "fixture.component.view.summary",
        style_profile_ref: "component.reader.default",
        browser_url: null,
        browser_label: null,
        rect: { x: 120, y: 90, width: 700, height: 520 },
        z_order: 1,
        maximized: false,
        hidden: false,
        locked: true,
      },
    ],
    active_window_id: "pending-on-deleted-desktop",
  });
  let state = windowReducer(withViewport(1_000, 700), {
    type: "layout.loaded",
    snapshot,
    personalWorkspaceId: "workspace-01",
  });
  assert.equal(pendingComponentProjections(state, "desktop.2").length, 1);

  state = windowReducer(state, {
    type: "desktop.deleted",
    desktopId: "desktop.2",
  });
  assert.equal(pendingComponentProjections(state, "desktop.2", true).length, 0);

  const binding = {
    ...componentBinding(
      "binding-after-delete",
      "fixture.component.view.summary",
      "instance-delayed-delete",
    ),
    logical_desktop_id: "desktop.2",
  };
  assert.equal(
    windowReducer(state, {
      type: "window.component_projection_materialized",
      desktopId: "desktop.2",
      binding,
    }),
    state,
  );
});

function layoutSnapshot(
  windows: DesktopLayoutWindow[],
  activeWindowId: string | null,
  revision: number,
): DesktopLayoutSnapshot {
  return {
    contract_version: 2,
    desktop_id: "desktop.personal",
    revision,
    saved_at_unix_ms: revision === 0 ? null : 10,
    active_desktop_id: "desktop.main",
    desktops: [
      {
        desktop_id: "desktop.main",
        name: "桌面 1",
        windows,
        active_window_id: activeWindowId,
      },
    ],
    host_window: { width: 1_280, height: 800 },
    ui_scale: 1,
  };
}

test("a component binding creates a bounded window without business content", () => {
  let state = withViewport(1_000, 700);
  state = windowReducer(state, {
    type: "window.open",
    window: componentWindowFromBinding(
      componentBinding("binding-01", "fixture.component.view.summary"),
    ),
  });
  const window = state.windows[0];
  assert.equal(window?.kind, "component_view");
  assert.deepEqual(window?.rect, { x: 96, y: 72, width: 700, height: 520 });
  assert.equal(window?.maxWidth, 800);
  assert.equal(JSON.stringify(window).includes("body"), false);
});

test("opening another view replaces the same instance desktop projection", () => {
  let state = withViewport(1_000, 700);
  for (const binding of [
    componentBinding("binding-01", "fixture.component.view.summary"),
    componentBinding("binding-01", "fixture.component.view.main"),
  ]) {
    state = windowReducer(state, {
      type: "window.open",
      window: componentWindowFromBinding(binding),
    });
  }
  assert.equal(state.windows.length, 1);
  const window = state.windows[0];
  assert.equal(
    window?.kind === "component_view" ? window.viewId : null,
    "fixture.component.view.main",
  );
});

test("temporary component full-page projection never replaces the saved window layout", () => {
  const original = componentBinding(
    "binding-full-page",
    "fixture.component.view.document.window",
  );
  let state = windowReducer(withViewport(1_000, 700), {
    type: "window.open",
    window: componentWindowFromBinding(original),
  });
  const originalRect = state.windows[0]?.rect;
  const fullPage = componentBinding(
    "binding-full-page",
    "fixture.component.view.document.full_page",
  );
  fullPage.view_kind = "full_page";
  fullPage.viewport_style_id = "fixture.component.style.writing_desk";
  fullPage.style_profile_ref = "component.reader.writing_desk";
  fullPage.geometry.min_width = 900;
  fullPage.geometry.default_width = 960;
  fullPage.revision = 2;
  state = windowReducer(state, {
    type: "window.component_rebound",
    windowId: "binding-full-page",
    binding: fullPage,
    projection: "temporary_start",
  });

  const projected = state.windows[0];
  assert.equal(
    projected?.kind === "component_view" ? projected.viewId : null,
    "fixture.component.view.document.full_page",
  );
  assert.deepEqual(projected?.rect, originalRect);
  const saved = createLayoutSnapshot(state);
  assert.equal(
    saved.desktops[0]?.windows[0]?.view_id,
    "fixture.component.view.document.window",
  );
  assert.equal(
    saved.desktops[0]?.windows[0]?.style_profile_ref,
    "component.reader.default",
  );

  const restored = componentBinding(
    "binding-full-page",
    "fixture.component.view.document.window",
  );
  restored.revision = 3;
  state = windowReducer(state, {
    type: "window.component_rebound",
    windowId: "binding-full-page",
    binding: restored,
    projection: "temporary_restore",
  });
  const restoredWindow = state.windows[0];
  assert.equal(
    restoredWindow?.kind === "component_view"
      ? restoredWindow.transientComponentProjection
      : "not-component",
    undefined,
  );
  assert.deepEqual(restoredWindow?.rect, originalRect);
});

test("fixed component views remain movable but ignore resize actions", () => {
  const binding = componentBinding("binding-fixed", "fixture.component.view.fixed");
  binding.geometry.resizable = false;
  binding.geometry.max_width = 700;
  binding.geometry.max_height = 520;
  let state = windowReducer(withViewport(1_000, 700), {
    type: "window.open",
    window: componentWindowFromBinding(binding),
  });
  state = windowReducer(state, { type: "layout.edit_started" });
  const beforeMove = state.windows[0];
  state = windowReducer(state, {
    type: "window.move",
    windowId: "binding-fixed",
    x: 180,
    y: 120,
  });
  assert.deepEqual(state.windows[0]?.rect, {
    ...beforeMove?.rect,
    x: 180,
    y: 120,
  });
  const beforeFixedActions = state.windows[0];
  const beforeFixedState = state;
  state = windowReducer(state, {
    type: "window.resize",
    windowId: "binding-fixed",
    rect: { x: 0, y: 0, width: 900, height: 650 },
  });
  assert.deepEqual(state.windows[0], beforeFixedActions);
  assert.equal(state, beforeFixedState);
});
