import assert from "node:assert/strict";
import test from "node:test";

import {
  activityContextForWindow,
  activityScopeForModuleId,
  resolveActivityContext,
} from "../src/app/activity-context.js";
import {
  initialWindowManagerState,
  windowReducer,
} from "../src/windows/window-state.js";

test("full-page subpage is the work surface below the AI float", () => {
  const context = resolveActivityContext({
    activeSubpage: "settings",
    activeSettingsSection: "general",
    activeSystemTool: "workspaces",
    windowManager: initialWindowManagerState,
  });

  assert.deepEqual(context, {
    surfaceKind: "full_page",
    surfaceId: "subpage:settings:general",
    title: "易辰设置",
    component: null,
    scope: "settings",
    moduleId: "system.settings.general",
  });
});

test("highest ordinary window wins when no full-page subpage is open", () => {
  let manager = initialWindowManagerState;
  for (const [id, title] of [
    ["first", "第一个窗口"],
    ["second", "第二个窗口"],
  ] as const) {
    manager = windowReducer(manager, {
      type: "window.open",
      window: {
        id,
        kind: "workspace_summary",
        contextRef: id,
        title,
        rect: { x: 20, y: 20, width: 400, height: 300 },
        minWidth: 360,
        minHeight: 240,
      },
    });
  }

  assert.deepEqual(
    resolveActivityContext({
      activeSubpage: null,
      activeSettingsSection: "general",
      activeSystemTool: "profile",
      windowManager: manager,
    }),
    {
      surfaceKind: "window",
      surfaceId: "window:second",
      title: "第二个窗口",
      component: null,
      scope: "system",
      moduleId: "system.workspaces",
    },
  );
});

test("system surface and empty desktop remain distinct activity targets", () => {
  assert.equal(
    resolveActivityContext({
      activeSubpage: null,
      activeSettingsSection: "general",
      activeSystemTool: "profile",
      windowManager: initialWindowManagerState,
    }).surfaceId,
    "system:profile",
  );
  assert.equal(
    resolveActivityContext({
      activeSubpage: null,
      activeSettingsSection: "general",
      activeSystemTool: "ai",
      windowManager: initialWindowManagerState,
    }).surfaceId,
    "desktop:personal",
  );
  const serverControl = resolveActivityContext({
    activeSubpage: "server_control",
    activeSettingsSection: "general",
    activeSystemTool: "server_control",
    windowManager: initialWindowManagerState,
  });
  assert.equal(serverControl.surfaceId, "subpage:server_control");
  assert.equal(serverControl.moduleId, "system.server_control");
});

test("expanded window context is derived from that record instead of desktop focus", () => {
  const manager = windowReducer(initialWindowManagerState, {
    type: "window.open",
    window: {
      id: "browser-window:expanded",
      kind: "browser",
      contextRef: "browser-expanded",
      browserUrl: "https://example.com/",
      title: "Expanded browser",
      rect: { x: 20, y: 20, width: 640, height: 420 },
      minWidth: 420,
      minHeight: 260,
    },
  });
  const expanded = manager.windows[0];
  assert.ok(expanded !== undefined);
  assert.deepEqual(activityContextForWindow(expanded, "full_page"), {
    surfaceKind: "full_page",
    surfaceId: "window:browser-window:expanded",
    title: "Expanded browser",
    component: null,
    scope: "system",
    moduleId: "system.browser",
  });
});

test("fixed module window activity keeps the registered module identity", () => {
  const manager = windowReducer(initialWindowManagerState, {
    type: "window.open",
    window: {
      id: "fixed-module:system.pixel_room",
      kind: "fixed_module",
      contextRef: "system.pixel_room",
      title: "像素桌面",
      rect: { x: 20, y: 20, width: 640, height: 440 },
      minWidth: 360,
      minHeight: 260,
    },
  });
  const window = manager.windows[0];
  assert.ok(window !== undefined);
  assert.deepEqual(activityContextForWindow(window, "window"), {
    surfaceKind: "window",
    surfaceId: "window:fixed-module:system.pixel_room",
    title: "像素桌面",
    component: null,
    scope: "system",
    moduleId: "system.pixel_room",
  });
});

test("module catalog, mod store, and forum have distinct safe activity scopes", () => {
  const modules = resolveActivityContext({
    activeSubpage: "mods",
    activeSettingsSection: "general",
    activeSystemTool: "profile",
    windowManager: initialWindowManagerState,
  });
  const modStore = resolveActivityContext({
    activeSubpage: "mod_store",
    activeSettingsSection: "general",
    activeSystemTool: "profile",
    windowManager: initialWindowManagerState,
  });

  assert.equal(modules.surfaceId, "subpage:mods");
  assert.equal(modules.scope, "system");
  assert.equal(modules.moduleId, "system.modules");
  assert.equal(modStore.surfaceId, "subpage:mod_store");
  assert.equal(modStore.scope, "mod_store");
  assert.equal(modStore.moduleId, "system.mod_store");
  assert.equal(activityScopeForModuleId("server.forum"), "forum");
  assert.equal(
    activityScopeForModuleId("system.resource_explorer"),
    "resource",
  );
  assert.equal(activityScopeForModuleId("system.resource_manager"), "resource");
});

test("local-files sidebar and same-window full-page projection keep the registered file module and window identity", () => {
  const context = resolveActivityContext({
    activeSubpage: null,
    activeSettingsSection: "general",
    activeSystemTool: "local_files",
    windowManager: initialWindowManagerState,
    activeWorkspace: { workspaceId: "authenticated-server", displayName: "Shared source" },
  });
  assert.deepEqual(context, { surfaceKind: "system_surface", surfaceId: "system:local_files", title: "文件",
    component: null, scope: "system", moduleId: "system.local_file_manager" });
  const manager = windowReducer(initialWindowManagerState, { type: "window.open", window: {
    id: "file-window", kind: "fixed_module", contextRef: "system.local_file_manager", title: "文件",
    rect: { x: 20, y: 20, width: 640, height: 480 }, minWidth: 360, minHeight: 240,
  } });
  const fileWindow = manager.windows.find(window => window.id === "file-window")!;
  for (const surfaceKind of ["window", "full_page"] as const) {
    assert.deepEqual(activityContextForWindow(fileWindow, surfaceKind), { surfaceKind, surfaceId: "window:file-window",
      title: "文件", component: null, scope: "system", moduleId: "system.local_file_manager" });
  }
  assert.equal(activityScopeForModuleId("system.resource_manager"), "resource");
});
