import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import type {
  IdentityAuthStatus,
  RuntimeModeStatus,
  WorkspacePageDeclaration,
} from "../../../.tmp/yichen-contracts/index.js";
import { initialAiFloatingState } from "../src/ai/ai-floating-state.js";
import { trustedPixelRoomEntryPreferenceId } from "../src/modules/pixel-room/pixel-room-workspace-surface.js";
import {
  defaultPixelRoomSettings,
  pixelRoomSettingsKey,
  savePixelRoomSettings,
} from "../src/modules/pixel-room/settings.js";
import { createAuthenticatedServerRuntimeBundle } from "../src/platform/authenticated-server-runtime-bundle.js";
import { WindowContentHost, WindowLayer, windowSupportsFullPage } from "../src/ui/window-layer.js";
import { fixedModuleWindowDefinition } from "../src/modules/fixed-module-window-registry.js";
import { instanceOwnerRefForWindow } from "../src/design/instance-visual-style.js";
import { activityContextForWindow } from "../src/app/activity-context.js";
import {
  type DesktopWindowRecord,
  createLayoutSnapshot,
  initialWindowManagerState,
  windowReducer,
} from "../src/windows/window-state.js";

test("pixel room fixed module uses its registered window renderer", () => {
  const html = renderToStaticMarkup(
    <WindowContentHost
      window={fixedModuleWindow("system.pixel_room")}
      auth={auth}
      modeStatus={modeStatus}
      serverRuntimes={serverRuntimes}
      workspacePage={workspacePage}
      browserOpacityPercent={100}
      onActivitySelectionChange={() => {}}
      aiConversation={aiConversation}
    />,
  );

  assert.match(html, /开启像素房间/);
  assert.doesNotMatch(html, /pixel_room\.local_server_page_loading/);
  assert.doesNotMatch(html, /data-fixed-module-unavailable/);
});

test("unknown fixed module targets fail closed instead of becoming browsers", () => {
  const html = renderToStaticMarkup(
    <WindowContentHost
      window={fixedModuleWindow("system.unknown_module")}
      auth={auth}
      modeStatus={modeStatus}
      serverRuntimes={serverRuntimes}
      workspacePage={workspacePage}
      browserOpacityPercent={100}
      onActivitySelectionChange={() => {}}
      aiConversation={aiConversation}
    />,
  );

  assert.match(html, /data-fixed-module-unavailable="system\.unknown_module"/);
  assert.match(html, /模组不可用/);
  assert.doesNotMatch(html, /data-module-id="system\.pixel_room"/);
});

test("a default-off trusted entry does not mount or request the source room", () => {
  const html = renderToStaticMarkup(
    <WindowContentHost
      window={fixedModuleWindow("system.pixel_room")}
      auth={auth}
      modeStatus={modeStatus}
      serverRuntimes={serverRuntimes}
      workspacePage={{ ...workspacePage, kind: "trusted_device" }}
      browserOpacityPercent={100}
      onActivitySelectionChange={() => {}}
      aiConversation={aiConversation}
    />,
  );
  assert.doesNotMatch(html, /pixel_room\.source_loading/);
  assert.match(html, /开启像素房间/);
});

test("trusted entry preferences are scoped to A workspace, not B owner or business storage", () => {
  const values = new Map<string, string>();
  const storage = {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => {
      values.set(key, value);
    },
  };
  const previous = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: storage,
  });
  try {
    const viewerOwner = auth.person_id;
    assert.ok(viewerOwner);
    savePixelRoomSettings(
      viewerOwner,
      { ...defaultPixelRoomSettings, enabled: true },
      storage,
    );
    assert.match(trustedRoomMarkup(), /开启像素房间/);
    assert.doesNotMatch(trustedRoomMarkup(), /pixel_room\.source_loading/);
    const preferenceId = trustedPixelRoomEntryPreferenceId(
      workspacePage.workspace_id,
    );
    assert.notEqual(preferenceId, viewerOwner);
    savePixelRoomSettings(
      preferenceId,
      { ...defaultPixelRoomSettings, enabled: true },
      storage,
    );
    assert.match(trustedRoomMarkup(), /pixel_room\.source_loading/);
    assert.ok(values.has(pixelRoomSettingsKey(preferenceId)));
    assert.ok(
      [...values.keys()].every((key) =>
        key.startsWith("yichen.pixel_room.settings."),
      ),
    );
  } finally {
    if (previous === undefined)
      Reflect.deleteProperty(globalThis, "localStorage");
    else Object.defineProperty(globalThis, "localStorage", previous);
  }
});

function trustedRoomMarkup(): string {
  return renderToStaticMarkup(
    <WindowContentHost
      window={fixedModuleWindow("system.pixel_room")}
      auth={auth}
      modeStatus={modeStatus}
      serverRuntimes={serverRuntimes}
      workspacePage={{ ...workspacePage, kind: "trusted_device" }}
      browserOpacityPercent={100}
      onActivitySelectionChange={() => {}}
      aiConversation={aiConversation}
    />,
  );
}

test("fixed module windows do not expose a full-page command", () => {
  const manager = windowReducer(initialWindowManagerState, {
    type: "window.open",
    window: fixedModuleWindow("system.pixel_room"),
  });
  const html = renderToStaticMarkup(
    <WindowLayer
      manager={manager}
      auth={auth}
      modeStatus={modeStatus}
      serverRuntimes={serverRuntimes}
      workspacePage={workspacePage}
      dispatch={() => {}}
      onActivitySelectionChange={() => {}}
      onOpenFullPage={() => assert.fail("fixed module cannot expand")}
      onRequestWindowPresentation={() => {}}
      aiConversation={aiConversation}
    />,
  );

  assert.doesNotMatch(html, /aria-label="打开完整页面"/);
  assert.match(html, /data-window-kind="fixed_module"/);
});

test("closed room views are removed instead of retained behind Activity", () => {
  const html = roomLayerMarkup({ presentation: "closed", hidden: true });
  assert.doesNotMatch(html, /data-window-kind="fixed_module"/);
  assert.doesNotMatch(html, /开启像素房间/);
});

test("minimized and inactive room views do not mount a content owner", () => {
  const minimized = roomLayerMarkup({
    presentation: "minimized",
    hidden: true,
  });
  const inactive = roomLayerMarkup({ desktopId: "desktop.other" });
  assert.doesNotMatch(minimized, /开启像素房间/);
  assert.doesNotMatch(inactive, /开启像素房间/);
});

test("a blocking full page suspends the room instead of duplicating conversation views", () => {
  assert.doesNotMatch(roomLayerMarkup({}, false), /开启像素房间/);
});

test("notebook declares three instance styles and a same-instance full-page capability", () => {
  const definition = fixedModuleWindowDefinition("system.notebook");
  assert.deepEqual(definition?.instanceProjection?.styles.map(style => style.id), ["read", "quick", "full"]);
  assert.equal(definition?.instanceProjection?.fullPage, true);
  assert.equal(windowSupportsFullPage(notebookWindow()), true);
  assert.equal(windowSupportsFullPage(fixedModuleWindow("system.pixel_room")), false);
  assert.equal(windowSupportsFullPage(fixedModuleWindow("system.notebook")), false);
});

test("notebook keeps module lifecycle context and the same visual owner in full page", () => {
  const window = notebookWindow();
  assert.equal(activityContextForWindow(window, "window").moduleId, "system.notebook");
  assert.equal(activityContextForWindow(window, "full_page").moduleId, "system.notebook");
  assert.equal(instanceOwnerRefForWindow(window), "module:system.notebook:notebook-01");
  assert.equal(instanceOwnerRefForWindow({ ...window, moduleInstance: { ...window.moduleInstance!, presentation: "quick" } }), instanceOwnerRefForWindow(window));
  assert.equal(instanceOwnerRefForWindow(fixedModuleWindow("system.pixel_room")), null);
});

test("notebook deduplicates by stable instance, not module ID, and persists only binding/presentation", () => {
  let state = windowReducer(initialWindowManagerState, { type: "window.open", window: notebookWindow() });
  state = windowReducer(state, { type: "window.open", window: { ...notebookWindow(), id: "duplicate-projection" } });
  assert.equal(state.windows.filter(window => window.contextRef === "system.notebook").length, 1);
  state = windowReducer(state, { type: "window.module_style_changed", windowId: notebookWindow().id, presentation: "quick" });
  const snapshot = createLayoutSnapshot(state);
  const notebook = snapshot.desktops[0]?.windows.find(window => window.target_id === "system.notebook");
  assert.deepEqual(notebook?.module_instance, { instance_id: "notebook-01", binding: { kind: "document", document_id: "document-01" }, presentation: "quick" });
  assert.equal(notebook?.component_id, null);
  assert.equal(notebook?.view_id, null);
  assert.doesNotMatch(JSON.stringify(notebook), /session_id|reference_id|content|history|ticket/);
  const restored = windowReducer(initialWindowManagerState, { type: "layout.loaded", snapshot, personalWorkspaceId: null });
  const record = restored.windows.find(window => window.contextRef === "system.notebook");
  assert.ok(record?.kind === "fixed_module");
  assert.deepEqual(record.moduleInstance, { instanceId: "notebook-01", binding: { kind: "document", documentId: "document-01" }, presentation: "quick" });
  state = windowReducer(state, { type: "window.open", window: { ...notebookWindow(), id: "notebook-02", moduleInstance: { instanceId: "notebook-02", binding: { kind: "library" }, presentation: "full" } } });
  assert.equal(state.windows.filter(window => window.contextRef === "system.notebook").length, 2);
});

test("instance fields cannot loosen legacy fixed-module identity", () => {
  const state = windowReducer(initialWindowManagerState, { type: "window.open", window: {
    ...notebookWindow(), contextRef: "system.pixel_room",
  } });
  assert.equal(state, initialWindowManagerState);
  const missing = windowReducer(initialWindowManagerState, { type: "window.open", window: fixedModuleWindow("system.notebook") });
  assert.equal(missing, initialWindowManagerState);
});

test("notebook current binding updates without replacing the instance, presentation, or layout", () => {
  const window = notebookWindow();
  const original = { ...initialWindowManagerState, windows: [window], activeWindowId: window.id };
  const updated = windowReducer(original, { type: "window.module_instance_bound", moduleId: "system.notebook", instanceId: "notebook-01", binding: { kind: "source", sourceId: "source-01" } });
  const current = updated.windows[0];
  assert.ok(current?.kind === "fixed_module");
  assert.deepEqual(current.moduleInstance, { instanceId: "notebook-01", binding: { kind: "source", sourceId: "source-01" }, presentation: "read" });
  assert.deepEqual(current.rect, window.rect);
  assert.equal(current.id, window.id);
  assert.equal(updated.activeWindowId, original.activeWindowId);
  assert.equal(windowReducer(updated, { type: "window.module_instance_bound", moduleId: "system.notebook", instanceId: "notebook-01", binding: { kind: "source", sourceId: "source-01" } }), updated);
  const navigated = windowReducer(updated, { type: "window.module_instance_bound", moduleId: "system.notebook", instanceId: "notebook-01", binding: { kind: "document", documentId: "another-document" } });
  assert.deepEqual(createLayoutSnapshot(navigated).desktops[0]?.windows[0]?.module_instance?.binding, { kind: "document", document_id: "another-document" });
});

test("notebook removes the old interaction tree for handoff, minimizing, and inactive desktops", () => {
  const render = (window: DesktopWindowRecord, suspendedWindowId: string | null = null) => renderToStaticMarkup(<WindowLayer
    manager={{ ...initialWindowManagerState, windows: [window] }} auth={auth} modeStatus={modeStatus} serverRuntimes={serverRuntimes}
    workspacePage={{ ...workspacePage, fixed_modules: [...workspacePage.fixed_modules, { module_id: "system.notebook", display_name: "笔记本", kind: "notebook", availability: "available", service_mode: "local_only" }] }}
    dispatch={() => {}} onActivitySelectionChange={() => {}} onOpenFullPage={() => {}} onRequestWindowPresentation={() => {}}
    suspendedWindowId={suspendedWindowId} />);
  assert.match(render(notebookWindow()), /data-notebook-projection-state="loading"/);
  assert.match(render(notebookWindow()), /aria-label="打开完整页面"/);
  assert.doesNotMatch(render(notebookWindow(), notebookWindow().id), /data-notebook-projection-state/);
  assert.doesNotMatch(render({ ...notebookWindow(), presentation: "minimized", hidden: true }), /data-notebook-projection-state/);
  assert.doesNotMatch(render({ ...notebookWindow(), desktopId: "desktop.other" }), /data-notebook-projection-state/);
  assert.doesNotMatch(render({ ...notebookWindow(), presentation: "closed", hidden: true }), /data-window-kind="fixed_module"/);
});

function notebookWindow(): Extract<DesktopWindowRecord, { kind: "fixed_module" }> {
  return { ...fixedModuleWindow("system.notebook"), kind: "fixed_module", title: "笔记本", id: "fixed-module:notebook:notebook-01",
    moduleInstance: { instanceId: "notebook-01", binding: { kind: "document", documentId: "document-01" }, presentation: "read" } };
}

function roomLayerMarkup(
  overrides: Partial<
    Pick<DesktopWindowRecord, "presentation" | "hidden" | "desktopId">
  >,
  active = true,
): string {
  return renderToStaticMarkup(
    <WindowLayer
      manager={{
        ...initialWindowManagerState,
        windows: [{ ...fixedModuleWindow("system.pixel_room"), ...overrides }],
      }}
      auth={auth}
      modeStatus={modeStatus}
      serverRuntimes={serverRuntimes}
      workspacePage={workspacePage}
      dispatch={() => {}}
      onActivitySelectionChange={() => {}}
      onOpenFullPage={() => {}}
      onRequestWindowPresentation={() => {}}
      aiConversation={aiConversation}
      aiSurfaceActive={active}
    />,
  );
}

function fixedModuleWindow(contextRef: string): DesktopWindowRecord {
  return {
    id: `fixed-module:${contextRef}`,
    desktopId: "desktop.main",
    hidden: false,
    zIndex: 1,
    maximized: false,
    restoreRect: null,
    maxWidth: null,
    maxHeight: null,
    resizable: true,
    locked: false,
    title: "像素桌面",
    rect: { x: 0, y: 0, width: 640, height: 440 },
    minWidth: 360,
    minHeight: 260,
    kind: "fixed_module",
    contextRef,
  };
}

const auth: IdentityAuthStatus = {
  phase: "authenticated",
  setup_state: "ready",
  identity_count: 1,
  session_kind: "formal_device",
  person_id: "a".repeat(64),
  display_name: "测试用户",
  device_id: "b".repeat(32),
  personal_workspace_id: "c".repeat(32),
};

const serverRuntimes =
  createAuthenticatedServerRuntimeBundle("fixed-module-test");

const modeStatus: RuntimeModeStatus = {
  mode: "personal",
  revision: 0,
  capability_policy: {
    desktop_workspace: true,
    personal_workspace: true,
    workspace_client: true,
    personal_device_service: true,
    personal_browser: true,
    personal_beichen: true,
    circle_service: false,
    member_registration: false,
    server_forum: false,
    service_gateway: false,
  },
};

const workspacePage: WorkspacePageDeclaration = {
  schema_version: 1,
  workspace_id: auth.personal_workspace_id ?? "c".repeat(32),
  display_name: "本机个人工作区",
  kind: "local_personal",
  fixed_modules: [],
  components: [],
  missing_components: [],
};

const aiConversation = {
  state: initialAiFloatingState,
  dispatch: () => {},
  onSend: async () => {},
  onLoadOlderMessages: async () => {},
  onRefreshAppearance: () => {},
  onCancel: async () => {},
  onPickAttachments: async () => {},
  onDropPaths: async () => {},
  onRemoveAttachment: async () => {},
  onSaveAttachment: async () => {},
  onVoiceCaptured: async () => {},
  onRespondInteraction: async () => {},
};
