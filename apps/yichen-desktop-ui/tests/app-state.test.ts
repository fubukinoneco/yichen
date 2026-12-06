import assert from "node:assert/strict";
import test from "node:test";

import type {
  DesktopLayoutSnapshot,
  IdentityAuthStatus,
  RuntimeModeStatus,
  WorkspaceListResult,
  WorkspacePageDeclaration,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  appReducer,
  initialAppState,
  selectAppPhase,
  systemToolAvailable,
} from "../src/app/app-state.js";
import { settingsPopupPresentation, settingsPopupSurface } from "../src/app/settings-popup-state.js";
import { idleSystemActivity } from "./system-activity-fixture.js";

test("failed exit preparation clears the consumed plan and permits a fresh request", () => {
  const planned = appReducer(initialAppState, {
    type: "exit.planned",
    plan: {
      confirmation: { plan_id: "a".repeat(32), plan_version: 1,
        target_type: "desktop.application", target_id: "yichen-desktop", expected_revision: null },
      created_at_unix_ms: 1, expires_at_unix_ms: 60_001, activity: idleSystemActivity(),
    },
  });
  const preparing = appReducer(planned, { type: "command.started", command: "exit" });
  const cleared = appReducer(preparing, { type: "exit.cleared" });
  const pending = appReducer(cleared, {
    type: "command.failed", command: "exit", message: "连接正在结束，暂未退出，请稍后重试。",
  });
  assert.equal(pending.exitPlan, null);
  assert.equal(pending.busy.exit, false);
  assert.match(pending.commandErrors.exit!, /暂未退出/);
  const retry = appReducer(pending, { type: "command.started", command: "exit" });
  assert.equal(retry.busy.exit, true);
  assert.equal(retry.commandErrors.exit, undefined);
});

function emptyLayout(desktopId = "desktop.personal"): DesktopLayoutSnapshot {
  return {
    contract_version: 2,
    desktop_id: desktopId,
    revision: 0,
    saved_at_unix_ms: null,
    active_desktop_id: "desktop.main",
    desktops: [
      {
        desktop_id: "desktop.main",
        name: "桌面 1",
        windows: [],
        active_window_id: null,
      },
    ],
    host_window: { width: 1_280, height: 800 },
    ui_scale: 1,
  };
}

const health = {
  status: "ready" as const,
  kernel_name: "yichen-kernel",
  kernel_version: "0.1.0",
  webview2_version: "1.0.0",
};

function lockedAuth(): IdentityAuthStatus {
  return {
    phase: "locked",
    setup_state: "first_registration_required",
    identity_count: 0,
    default_identity: null,
    identities: [],
    session_kind: null,
    person_id: null,
    display_name: null,
    device_id: null,
    personal_workspace_id: null,
  };
}

function authenticatedAuth(): IdentityAuthStatus {
  return {
    phase: "authenticated",
    setup_state: "ready",
    identity_count: 1,
    default_identity: null,
    identities: [],
    session_kind: "formal_device",
    person_id: "a".repeat(64),
    display_name: "Person",
    device_id: "b".repeat(32),
    personal_workspace_id: "c".repeat(32),
  };
}

const mode: RuntimeModeStatus = {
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

const serverMode: RuntimeModeStatus = {
  mode: "server",
  revision: 1,
  capability_policy: {
    desktop_workspace: true,
    personal_workspace: true,
    workspace_client: true,
    personal_device_service: true,
    personal_browser: true,
    personal_beichen: true,
    circle_service: true,
    member_registration: true,
    server_forum: true,
    service_gateway: true,
  },
};

test("personal device hosting keeps unified server control reachable", () => {
  assert.equal(
    systemToolAvailable("server_control", mode.capability_policy),
    true,
  );
});

test("switching to a remote workspace leaves local server control", () => {
  let state = appReducer(initialAppState, {
    type: "private.ready",
    attempt: 0,
    mode,
    autostart: null,
    visualPreferences: { reduceMotion: false },
    layout: emptyLayout(),
    workspaces,
    workspacePage,
  });
  state = appReducer(state, {
    type: "desktop.tool_selected",
    target: "server_control",
  });
  assert.equal(state.activeSystemTool, "server_control");
  state = {
    ...state,
    busy: { ...state.busy, layout: true, component: true },
    windowManager: {
      ...state.windowManager,
      viewport: { width: 1700, height: 950 },
    },
  };

  state = appReducer(state, {
    type: "workspace.changed",
    workspaces,
    workspacePage: {
      ...workspacePage,
      workspace_id: "d".repeat(32),
      display_name: "Remote server",
      kind: "server",
    },
    layout: emptyLayout("desktop.remote"),
  });
  assert.equal(state.activeSystemTool, "planner");
  assert.equal(state.activeSubpage, null);
  assert.equal(state.busy.layout, false);
  assert.equal(state.busy.component, false);
  assert.deepEqual(state.windowManager.viewport, { width: 1700, height: 950 });
});

const workspaces: WorkspaceListResult = {
  schema_version: 1,
  active_workspace_id: "c".repeat(32),
  entries: [
    {
      workspace_id: "c".repeat(32),
      display_name: "本机个人工作区",
      kind: "local_personal",
      connection_state: "local",
      is_current: true,
      server_id: null,
      device_id: null,
    },
  ],
};

const workspacePage: WorkspacePageDeclaration = {
  schema_version: 1,
  workspace_id: "c".repeat(32),
  display_name: "本机个人工作区",
  kind: "local_personal",
  fixed_modules: [],
  components: [],
  missing_components: [],
};

test("startup reaches the locked gate only after commands and events are ready", () => {
  let state = initialAppState;
  assert.equal(selectAppPhase(state), "booting");
  state = appReducer(state, {
    type: "bootstrap.ready",
    attempt: 0,
    health,
    auth: lockedAuth(),
  });
  assert.equal(selectAppPhase(state), "booting");
  state = appReducer(state, { type: "events.ready", attempt: 0 });
  assert.equal(selectAppPhase(state), "locked");
});

test("authenticated state waits for private systems before becoming ready", () => {
  let state = appReducer(initialAppState, {
    type: "bootstrap.ready",
    attempt: 0,
    health,
    auth: authenticatedAuth(),
  });
  state = appReducer(state, { type: "events.ready", attempt: 0 });
  assert.equal(selectAppPhase(state), "loading_private");
  state = appReducer(state, {
    type: "private.ready",
    attempt: 0,
    mode,
    autostart: null,
    visualPreferences: { reduceMotion: false },
    layout: emptyLayout(),
    workspaces,
    workspacePage,
  });
  assert.equal(selectAppPhase(state), "ready");
  const remoteWorkspacePage: WorkspacePageDeclaration = {
    ...workspacePage,
    workspace_id: "server.family",
    display_name: "Family",
    kind: "server",
  };
  const localEntry = workspaces.entries[0];
  assert.ok(localEntry);
  state = appReducer(state, {
    type: "workspace.changed",
    workspaces: {
      schema_version: 1,
      active_workspace_id: "server.family",
      entries: [
        { ...localEntry, is_current: false },
        {
          workspace_id: "server.family",
          display_name: "Family",
          kind: "server",
          connection_state: "connected",
          is_current: true,
          server_id: "server-1",
          device_id: null,
        },
      ],
    },
    workspacePage: remoteWorkspacePage,
    layout: emptyLayout("desktop.workspace_0123456789abcdef"),
  });
  assert.equal(state.privateSystems.status, "ready");
  if (state.privateSystems.status === "ready") {
    assert.equal(
      state.privateSystems.value.workspacePage.workspace_id,
      "server.family",
    );
  }
  assert.equal(state.activeSystemTool, "planner");
  assert.deepEqual(
    state.windowManager.windows.map((window) => window.kind),
    ["ai_conversation"],
  );

  state = appReducer(state, {
    type: "workspace.changed",
    workspaces:
      state.privateSystems.status === "ready"
        ? state.privateSystems.value.workspaces
        : workspaces,
    workspacePage: {
      ...remoteWorkspacePage,
      channels: [
        {
          channel_id: "local_speech",
          display_name: "Local speech",
          availability: "available",
          service_mode: "workspace_service",
        },
      ],
    },
    layout: emptyLayout("desktop.workspace_0123456789abcdef"),
  });
  assert.equal(state.activeSystemTool, "planner");
});

test("a private read failure retains authentication and the required retry gate", () => {
  let state = appReducer(initialAppState, {
    type: "bootstrap.ready",
    attempt: 0,
    health,
    auth: authenticatedAuth(),
  });
  state = appReducer(state, { type: "events.ready", attempt: 0 });
  state = appReducer(state, {
    type: "private.failed",
    attempt: 0,
    message: "身份已验证，但工作区列表读取失败",
  });
  assert.equal(state.auth.status, "ready");
  if (state.auth.status === "ready")
    assert.equal(state.auth.value.phase, "authenticated");
  assert.equal(state.privateSystems.status, "failed");
  assert.notEqual(selectAppPhase(state), "ready");
});

test("confirmed native logout invalidates private projections and rejects the old read attempt", () => {
  let state = appReducer(initialAppState, {
    type: "bootstrap.ready", attempt: 0, health, auth: authenticatedAuth(),
  });
  state = appReducer(state, { type: "events.ready", attempt: 0 });
  const privateReady = {
    type: "private.ready" as const,
    attempt: 0,
    mode,
    autostart: null,
    visualPreferences: { reduceMotion: false },
    layout: emptyLayout(),
    workspaces,
    workspacePage,
  };
  state = appReducer(state, privateReady);
  state = appReducer(state, { type: "desktop.settings", action: {
    type: "open", surface: settingsPopupSurface(workspacePage.workspace_id, state.windowManager.activeDesktopId),
  } });
  state = appReducer(state, {
    type: "auth.invalidated",
    message: "身份已退出，本机身份列表暂时无法读取",
  });
  assert.equal(selectAppPhase(state), "failed");
  assert.equal(state.auth.status, "failed");
  assert.equal(state.privateSystems.status, "loading");
  assert.equal(state.attempts.privateSystems, 1);
  assert.equal(state.activeSubpage, null);
  assert.equal(state.settingsPopup.openSurface, null);
  assert.equal(state.windowManager.windows.length, 0);
  assert.equal(state.aiFloating.open, false);
  assert.equal(appReducer(state, privateReady), state);
  assert.equal(appReducer(state, {
    type: "bootstrap.ready", attempt: 0, health, auth: authenticatedAuth(),
  }), state);
  assert.equal(appReducer(state, {
    type: "bootstrap.failed", attempt: 0, message: "late bootstrap failure",
  }), state);
});

test("unavailable post-logout status stays failed until the existing manual bootstrap retry", () => {
  let state = appReducer(initialAppState, {
    type: "bootstrap.ready", attempt: 0, health, auth: authenticatedAuth(),
  });
  state = appReducer(state, { type: "events.ready", attempt: 0 });
  state = appReducer(state, {
    type: "auth.invalidated",
    message: "身份已退出，本机身份列表暂时无法读取",
  });
  state = appReducer(state, {
    type: "command.failed", command: "logout", message: "重试读取本机身份",
  });
  assert.equal(selectAppPhase(state), "failed");
  assert.equal(state.auth.status, "failed");
  assert.equal(state.attempts.bootstrap, 0);
  state = appReducer(state, { type: "retry" });
  assert.equal(state.auth.status, "loading");
  assert.equal(state.attempts.bootstrap, 1);
  const stale = appReducer(state, {
    type: "bootstrap.ready", attempt: 0, health, auth: authenticatedAuth(),
  });
  assert.equal(stale, state);
  state = appReducer(state, {
    type: "bootstrap.ready", attempt: 1, health, auth: lockedAuth(),
  });
  assert.equal(selectAppPhase(state), "locked");
  assert.equal(state.privateSystems.status, "loading");
});

test("retry increments only failed boundaries and rejects stale completion", () => {
  let state = appReducer(initialAppState, {
    type: "bootstrap.failed",
    attempt: 0,
    message: "failed",
  });
  state = appReducer(state, { type: "retry" });
  assert.equal(state.attempts.bootstrap, 1);
  assert.equal(state.attempts.events, 0);

  state = appReducer(state, {
    type: "bootstrap.ready",
    attempt: 0,
    health,
    auth: lockedAuth(),
  });
  assert.equal(state.bootstrap.status, "loading");

  state = appReducer(state, {
    type: "bootstrap.ready",
    attempt: 1,
    health,
    auth: lockedAuth(),
  });
  assert.equal(state.bootstrap.status, "ready");
});

test("identity changes return the system toolbar to the personal sidebar", () => {
  let state = appReducer(initialAppState, { type: "desktop.tool_selected", target: "profile" });
  const surface = settingsPopupSurface(workspacePage.workspace_id, state.windowManager.activeDesktopId);
  state = appReducer(state, { type: "desktop.settings", action: { type: "open", surface } });
  state = appReducer(state, { type: "desktop.settings", action: { type: "select", surface, section: "appearance" } });
  assert.equal(state.activeSystemTool, "profile");
  assert.equal(state.activeSubpage, null);
  state = appReducer(state, {
    type: "desktop.window",
    action: {
      type: "window.open",
      window: {
        id: "workspace",
        kind: "workspace_summary",
        contextRef: "c".repeat(32),
        title: "Workspace",
        rect: { x: 20, y: 20, width: 500, height: 320 },
        minWidth: 360,
        minHeight: 240,
      },
    },
  });
  assert.equal(state.windowManager.windows.length, 1);
  state = appReducer(state, { type: "auth.changed", auth: lockedAuth() });
  assert.equal(state.activeSystemTool, "mods");
  assert.equal(state.activeSubpage, null);
  assert.equal(state.settingsPopup.openSurface, null);
  assert.equal(state.settingsPopup.presentations.size, 0);
  assert.equal(state.windowManager.windows.length, 0);
  assert.equal(state.aiFloating.open, false);
});

test("legacy conversation route does not toggle the contextual float", () => {
  const state = appReducer(initialAppState, {
    type: "desktop.tool_selected",
    target: "ai",
  });
  assert.equal(state.aiFloating.open, false);
  assert.equal(state.activeSystemTool, "ai");
});

test("unchanged desktop window actions preserve unselected app state", () => {
  for (const state of [
    initialAppState,
    appReducer(initialAppState, {
      type: "desktop.window",
      action: { type: "layout.edit_started" },
    }),
  ]) {
    assert.equal(
      appReducer(state, {
        type: "desktop.window",
        action: {
          type: "window.viewport_changed",
          viewport: { ...state.windowManager.viewport },
        },
      }),
      state,
    );
    assert.equal(
      appReducer(state, {
        type: "desktop.window",
        action: {
          type: "window.host_resized",
          size: { ...state.windowManager.hostWindowSize },
        },
      }),
      state,
    );
  }
});

test("unchanged desktop window actions still clear an existing activity selection", () => {
  const selected = appReducer(initialAppState, {
    type: "activity.selection_changed",
    surfaceId: "window:resources-01",
    selection: {
      object_type: "resource.record",
      object_id: "resource-12",
      committed_revision: null,
    },
  });
  const cleared = appReducer(selected, {
    type: "desktop.window",
    action: {
      type: "window.viewport_changed",
      viewport: { ...selected.windowManager.viewport },
    },
  });
  assert.notEqual(cleared, selected);
  assert.equal(cleared.windowManager, selected.windowManager);
  assert.equal(cleared.activitySelection, null);
  assert.notEqual(selected.activitySelection, null);
});

test("activity selection is surface-bound", () => {
  let state = appReducer(initialAppState, {
    type: "activity.selection_changed",
    surfaceId: "window:resources-01",
    selection: {
      object_type: "resource.record",
      object_id: "resource-12",
      committed_revision: null,
    },
  });
  assert.deepEqual(state.activitySelection, {
    surfaceId: "window:resources-01",
    object: {
      object_type: "resource.record",
      object_id: "resource-12",
      committed_revision: null,
    },
  });
  state = appReducer(state, {
    type: "desktop.tool_selected",
    target: "profile",
  });
  assert.equal(state.activitySelection, null);
});

test("Settings navigation and sizes are per surface and never replace active conversations", () => {
  const workspaceId = workspacePage.workspace_id;
  let state = appReducer(initialAppState, { type: "desktop.subpage_opened", target: "ai" });
  const workbench = settingsPopupSurface(workspaceId, null);
  const first = settingsPopupSurface(workspaceId, state.windowManager.activeDesktopId);
  const otherWorkspace = settingsPopupSurface("other-workspace", state.windowManager.activeDesktopId);
  const original = state;
  state = appReducer(state, { type: "desktop.settings", action: { type: "open", surface: workbench } });
  assert.equal(state.activeSubpage, "ai");
  assert.equal(state.windowManager, original.windowManager);
  assert.equal(state.aiFloating, original.aiFloating);
  assert.equal(state.aiSessions, original.aiSessions);
  assert.deepEqual(settingsPopupPresentation(state.settingsPopup, workbench), { section: "general", size: null });
  const workbenchSize = { width: 880, height: 605 };
  state = appReducer(state, { type: "desktop.settings", action: { type: "select", surface: workbench, section: "llm" } });
  state = appReducer(state, { type: "desktop.settings", action: { type: "resize", surface: workbench, size: workbenchSize } });
  state = appReducer(state, { type: "desktop.settings", action: { type: "close", surface: workbench } });
  assert.equal(state.activeSubpage, "ai");
  state = appReducer(state, { type: "desktop.subpage_closed" });
  state = appReducer(state, { type: "desktop.settings", action: { type: "open", surface: first } });
  assert.deepEqual(settingsPopupPresentation(state.settingsPopup, first), { section: "general", size: null });
  const desktopSize = { width: 520, height: 400 };
  state = appReducer(state, { type: "desktop.settings", action: { type: "select", surface: first, section: "appearance" } });
  state = appReducer(state, { type: "desktop.settings", action: { type: "resize", surface: first, size: desktopSize } });
  state = appReducer(state, { type: "desktop.window", action: { type: "desktop.created" } });
  assert.equal(state.settingsPopup.openSurface, null);
  const second = settingsPopupSurface(workspaceId, state.windowManager.activeDesktopId);
  assert.notEqual(first, second);
  for (const [surface, expected] of [
    [second, { section: "general", size: null }],
    [otherWorkspace, { section: "general", size: null }],
    [first, { section: "appearance", size: desktopSize }],
    [workbench, { section: "llm", size: workbenchSize }],
  ] as const) {
    state = appReducer(state, { type: "desktop.settings", action: { type: "open", surface } });
    assert.deepEqual(settingsPopupPresentation(state.settingsPopup, surface), expected);
  }
  assert.equal(appReducer(state, { type: "desktop.settings", action: { type: "close", surface: first } }), state);
});

test("a newly created desktop does not inherit settings from an older desktop with the same id", () => {
  let state = appReducer(initialAppState, {
    type: "private.ready", attempt: 0, mode, autostart: null, visualPreferences: { reduceMotion: false },
    layout: emptyLayout(), workspaces, workspacePage,
  });
  state = appReducer(state, { type: "desktop.window", action: { type: "desktop.created" } });
  const desktopId = state.windowManager.activeDesktopId;
  const surface = settingsPopupSurface(workspacePage.workspace_id, desktopId);
  state = appReducer(state, { type: "desktop.settings", action: { type: "open", surface } });
  state = appReducer(state, { type: "desktop.settings", action: { type: "select", surface, section: "appearance" } });
  state = appReducer(state, { type: "desktop.window", action: { type: "desktop.commit_succeeded",
    mutation: { type: "desktop.deleted", desktopId }, revision: state.windowManager.layoutRevision + 1,
  } });
  assert.equal(state.settingsPopup.openSurface, null);
  state = appReducer(state, { type: "desktop.window", action: { type: "desktop.created" } });
  assert.equal(state.windowManager.activeDesktopId, desktopId);
  state = appReducer(state, { type: "desktop.settings", action: { type: "open", surface } });
  assert.deepEqual(settingsPopupPresentation(state.settingsPopup, surface), { section: "general", size: null });
});

test("interconnect directory refresh does not replace the active workspace page", () => {
  let state = appReducer(initialAppState, {
    type: "private.ready",
    attempt: 0,
    mode,
    autostart: null,
    visualPreferences: { reduceMotion: false },
    layout: emptyLayout(),
    workspaces,
    workspacePage,
  });
  const remoteEntry = {
    workspace_id: "server.family",
    display_name: "Family",
    kind: "server" as const,
    connection_state: "disconnected" as const,
    is_current: false,
    server_id: "server-1",
    device_id: null,
  };
  state = appReducer(state, {
    type: "workspace.directory_changed",
    workspaces: {
      ...workspaces,
      entries: [...workspaces.entries, remoteEntry],
    },
  });

  assert.equal(state.privateSystems.status, "ready");
  if (state.privateSystems.status === "ready") {
    assert.equal(state.privateSystems.value.workspaces.entries.length, 2);
    assert.equal(state.privateSystems.value.workspacePage, workspacePage);
  }
});

test("late projection refresh cannot replace a newly selected workspace", () => {
  const workspaceB = {
    ...workspacePage,
    workspace_id: "b".repeat(32),
    display_name: "Workspace B",
    kind: "server" as const,
  };
  let state = appReducer(initialAppState, {
    type: "private.ready",
    attempt: 0,
    mode,
    autostart: null,
    visualPreferences: { reduceMotion: false },
    layout: emptyLayout(),
    workspaces: {
      ...workspaces,
      active_workspace_id: workspaceB.workspace_id,
    },
    workspacePage: workspaceB,
  });

  state = appReducer(state, {
    type: "workspace.projection_refreshed",
    workspaces: {
      ...workspaces,
      active_workspace_id: workspaceB.workspace_id,
    },
    workspacePage: {
      ...workspacePage,
      workspace_id: "a".repeat(32),
      display_name: "Late workspace A",
      kind: "server",
    },
  });

  assert.equal(state.privateSystems.status, "ready");
  if (state.privateSystems.status === "ready") {
    assert.equal(
      state.privateSystems.value.workspacePage.workspace_id,
      workspaceB.workspace_id,
    );
  }
});

test("forum permission refresh removes its toolbar and closes its subpage", () => {
  const forumModule = {
    module_id: "server.forum",
    display_name: "论坛",
    kind: "forum" as const,
    availability: "available" as const,
    service_mode: "workspace_service" as const,
  };
  const forumPage: WorkspacePageDeclaration = {
    ...workspacePage,
    workspace_id: "e".repeat(32),
    display_name: "Forum server",
    kind: "server",
    fixed_modules: [forumModule],
  };
  let state = appReducer(initialAppState, {
    type: "private.ready",
    attempt: 0,
    mode,
    autostart: null,
    visualPreferences: { reduceMotion: false },
    layout: emptyLayout("desktop.forum"),
    workspaces,
    workspacePage: forumPage,
  });
  state = appReducer(state, {
    type: "desktop.tool_selected",
    target: "forum",
  });
  state = appReducer(state, {
    type: "desktop.subpage_opened",
    target: "forum",
  });
  assert.equal(state.activeSystemTool, "forum");
  assert.equal(state.activeSubpage, "forum");

  state = appReducer(state, {
    type: "workspace.projection_refreshed",
    workspaces,
    workspacePage: {
      ...forumPage,
      fixed_modules: [{ ...forumModule, availability: "blocked" }],
    },
  });
  assert.equal(state.activeSystemTool, "planner");
  assert.equal(state.activeSubpage, null);
});

test("server mode keeps personal surfaces and open desktop windows", () => {
  let state = appReducer(initialAppState, {
    type: "private.ready",
    attempt: 0,
    mode,
    autostart: null,
    visualPreferences: { reduceMotion: false },
    layout: emptyLayout(),
    workspaces,
    workspacePage,
  });
  state = appReducer(state, {
    type: "desktop.tool_selected",
    target: "components",
  });
  state = appReducer(state, {
    type: "desktop.window",
    action: {
      type: "window.open",
      window: {
        id: "personal-window",
        kind: "workspace_summary",
        contextRef: "c".repeat(32),
        title: "Personal",
        rect: { x: 20, y: 20, width: 500, height: 320 },
        minWidth: 360,
        minHeight: 240,
      },
    },
  });
  state = appReducer(state, {
    type: "desktop.tool_selected",
    target: "ai",
  });
  state = appReducer(state, {
    type: "desktop.ai",
    action: { type: "ai.open" },
  });
  assert.equal(state.aiFloating.open, true);

  const windowManager = state.windowManager;
  state = appReducer(state, { type: "mode.changed", mode: serverMode });
  assert.equal(state.activeSystemTool, "ai");
  assert.equal(state.windowManager, windowManager);
  assert.deepEqual(
    state.windowManager.windows.map((window) => window.kind).sort(),
    ["ai_conversation", "workspace_summary"],
  );
  assert.equal(state.aiFloating.open, true);

  const selected = appReducer(state, {
    type: "desktop.tool_selected",
    target: "components",
  });
  assert.equal(selected.activeSystemTool, "components");
  assert.equal(
    systemToolAvailable("server_control", serverMode.capability_policy),
    true,
  );
  assert.equal(
    systemToolAvailable("settings", serverMode.capability_policy),
    true,
  );
  assert.equal(systemToolAvailable("ai", serverMode.capability_policy), true);
});

test("mode changes never reset windows for a restrictive capability event", () => {
  let state = appReducer(initialAppState, {
    type: "desktop.window",
    action: {
      type: "window.open",
      window: {
        id: "preserved-window",
        kind: "workspace_summary",
        contextRef: "c".repeat(32),
        title: "Preserved",
        rect: { x: 20, y: 20, width: 500, height: 320 },
        minWidth: 360,
        minHeight: 240,
      },
    },
  });
  const windowManager = state.windowManager;

  state = appReducer(state, {
    type: "mode.changed",
    mode: {
      ...serverMode,
      capability_policy: {
        ...serverMode.capability_policy,
        desktop_workspace: false,
      },
    },
  });

  assert.equal(state.windowManager, windowManager);
  assert.equal(state.windowManager.windows.length, 1);
});
