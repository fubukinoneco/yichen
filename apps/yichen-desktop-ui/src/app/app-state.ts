import type {
  ActivityObjectRef,
  DesktopAutostartStatus,
  DesktopExitPlan,
  DesktopLayoutSnapshot,
  IdentityAuthStatus,
  RuntimeModeCapabilities,
  RuntimeModeStatus,
  WorkspaceListResult,
  WorkspacePageDeclaration,
} from "../../../../.tmp/yichen-contracts/index.js";
import {
  type AiFloatingAction,
  type AiFloatingState,
  aiFloatingReducer,
  initialAiFloatingState,
} from "../ai/ai-floating-state.js";
import type { VisualPreferences } from "../design/visual-preferences.js";
import type { DesktopBootstrapHealth } from "../platform/desktop-runtime";
import {
  initialWindowManagerState,
  type WindowAction,
  type WindowManagerState,
  windowReducer,
} from "../windows/window-state.js";

export type LoadState<T> =
  | Readonly<{ status: "loading" }>
  | Readonly<{ status: "ready"; value: T }>
  | Readonly<{ status: "failed"; message: string }>;

export type AppPhase =
  | "booting"
  | "locked"
  | "loading_private"
  | "ready"
  | "failed";

export type CommandName =
  | "logout"
  | "workspace"
  | "mode"
  | "autostart"
  | "visual"
  | "layout"
  | "component"
  | "exit";
export type SystemToolTarget =
  | "notebook"
  | "multimedia"
  | "profile"
  | "planner"
  | "pixel_room"
  | "workspaces"
  | "browser"
  | "components"
  | "resource_manager"
  | "jobs"
  | "downloads"
  | "local_files"
  | "forum"
  | "mods"
  | "mod_store"
  | "llm_jobs"
  | "live2d"
  | "notifications"
  | "server_control"
  | "ai"
  | "vision_control"
  | "settings";
export type FullPageTarget =
  | "profile"
  | "planner"
  | "workspaces"
  | "components"
  | "resource_manager"
  | "jobs"
  | "downloads"
  | "forum"
  | "mods"
  | "mod_store"
  | "llm_jobs"
  | "notifications"
  | "server_control"
  | "vision_control"
  | "settings";
export type SettingsSection =
  | "general"
  | "appearance"
  | "conversation_stickers"
  | "registry"
  | "live2d"
  | "pixel_room"
  | "llm"
  | "maintenance"
  | "dependencies"
  | "beichen";
export type ActivitySelection = Readonly<{
  surfaceId: string;
  object: ActivityObjectRef;
}>;

export type AppState = Readonly<{
  bootstrap: LoadState<DesktopBootstrapHealth>;
  auth: LoadState<IdentityAuthStatus>;
  privateSystems: LoadState<
    Readonly<{
      mode: RuntimeModeStatus;
      autostart: DesktopAutostartStatus | null;
      visualPreferences: VisualPreferences;
      layout: DesktopLayoutSnapshot;
      workspaces: WorkspaceListResult;
      workspacePage: WorkspacePageDeclaration;
    }>
  >;
  events: LoadState<null>;
  runtimeEventReceived: boolean;
  attempts: Readonly<{
    bootstrap: number;
    privateSystems: number;
    events: number;
  }>;
  busy: Readonly<Record<CommandName, boolean>>;
  commandErrors: Readonly<Partial<Record<CommandName, string>>>;
  exitPlan: DesktopExitPlan | null;
  activeSystemTool: SystemToolTarget;
  windowManager: WindowManagerState;
  activeSubpage: FullPageTarget | null;
  activeSettingsSection: SettingsSection;
  activitySelection: ActivitySelection | null;
  aiFloating: AiFloatingState;
}>;

export type AppAction =
  | Readonly<{
      type: "bootstrap.ready";
      attempt: number;
      health: DesktopBootstrapHealth;
      auth: IdentityAuthStatus;
    }>
  | Readonly<{ type: "bootstrap.failed"; attempt: number; message: string }>
  | Readonly<{ type: "runtime.ready"; health: DesktopBootstrapHealth }>
  | Readonly<{ type: "events.ready"; attempt: number }>
  | Readonly<{ type: "events.failed"; attempt: number; message: string }>
  | Readonly<{ type: "auth.changed"; auth: IdentityAuthStatus }>
  | Readonly<{ type: "auth.invalidated"; message: string }>
  | Readonly<{ type: "private.loading"; attempt: number }>
  | Readonly<{
      type: "private.ready";
      attempt: number;
      mode: RuntimeModeStatus;
      autostart: DesktopAutostartStatus | null;
      visualPreferences: VisualPreferences;
      layout: DesktopLayoutSnapshot;
      workspaces: WorkspaceListResult;
      workspacePage: WorkspacePageDeclaration;
    }>
  | Readonly<{ type: "private.failed"; attempt: number; message: string }>
  | Readonly<{ type: "command.started"; command: CommandName }>
  | Readonly<{
      type: "command.failed";
      command: CommandName;
      message: string;
    }>
  | Readonly<{ type: "command.finished"; command: CommandName }>
  | Readonly<{ type: "mode.changed"; mode: RuntimeModeStatus }>
  | Readonly<{
      type: "workspace.changed";
      workspaces: WorkspaceListResult;
      workspacePage: WorkspacePageDeclaration;
      layout: DesktopLayoutSnapshot;
    }>
  | Readonly<{
      type: "workspace.directory_changed";
      workspaces: WorkspaceListResult;
    }>
  | Readonly<{
      type: "workspace.projection_refreshed";
      workspaces: WorkspaceListResult;
      workspacePage: WorkspacePageDeclaration;
    }>
  | Readonly<{ type: "autostart.changed"; autostart: DesktopAutostartStatus }>
  | Readonly<{
      type: "visual.changed";
      visualPreferences: VisualPreferences;
    }>
  | Readonly<{ type: "exit.planned"; plan: DesktopExitPlan }>
  | Readonly<{ type: "exit.cleared" }>
  | Readonly<{ type: "desktop.tool_selected"; target: SystemToolTarget }>
  | Readonly<{ type: "desktop.window"; action: WindowAction }>
  | Readonly<{ type: "desktop.subpage_opened"; target: FullPageTarget }>
  | Readonly<{ type: "desktop.subpage_closed" }>
  | Readonly<{
      type: "desktop.settings_section_selected";
      section: SettingsSection;
    }>
  | Readonly<{
      type: "activity.selection_changed";
      surfaceId: string;
      selection: ActivityObjectRef | null;
    }>
  | Readonly<{ type: "desktop.ai"; action: AiFloatingAction }>
  | Readonly<{ type: "retry" }>;

const loading = <T>(): LoadState<T> => ({ status: "loading" });

export const initialAppState: AppState = {
  bootstrap: loading(),
  auth: loading(),
  privateSystems: loading(),
  events: loading(),
  runtimeEventReceived: false,
  attempts: { bootstrap: 0, privateSystems: 0, events: 0 },
  busy: {
    logout: false,
    workspace: false,
    mode: false,
    autostart: false,
    visual: false,
    layout: false,
    component: false,
    exit: false,
  },
  commandErrors: {},
  exitPlan: null,
  activeSystemTool: "mods",
  windowManager: initialWindowManagerState,
  activeSubpage: null,
  activeSettingsSection: "general",
  activitySelection: null,
  aiFloating: initialAiFloatingState,
};

export function appReducer(state: AppState, action: AppAction): AppState {
  switch (action.type) {
    case "bootstrap.ready":
      if (action.attempt !== state.attempts.bootstrap || state.auth.status === "failed")
        return state;
      return {
        ...state,
        bootstrap: { status: "ready", value: action.health },
        auth: { status: "ready", value: action.auth },
      };
    case "bootstrap.failed":
      if (action.attempt !== state.attempts.bootstrap || state.auth.status === "failed")
        return state;
      return {
        ...state,
        bootstrap: { status: "failed", message: action.message },
        auth: { status: "failed", message: action.message },
      };
    case "runtime.ready":
      return {
        ...state,
        bootstrap: { status: "ready", value: action.health },
        runtimeEventReceived: true,
      };
    case "events.ready":
      if (action.attempt !== state.attempts.events) return state;
      return { ...state, events: { status: "ready", value: null } };
    case "events.failed":
      if (action.attempt !== state.attempts.events) return state;
      return {
        ...state,
        events: { status: "failed", message: action.message },
      };
    case "auth.changed":
      return {
        ...state,
        auth: { status: "ready", value: action.auth },
        privateSystems: loading(),
        commandErrors: {},
        activeSystemTool: "mods",
        windowManager: initialWindowManagerState,
        activeSubpage: null,
        activeSettingsSection: "general",
        activitySelection: null,
        aiFloating: initialAiFloatingState,
      };
    case "auth.invalidated":
      return {
        ...state,
        auth: { status: "failed", message: action.message },
        privateSystems: loading(),
        attempts: {
          ...state.attempts,
          privateSystems: state.attempts.privateSystems + 1,
        },
        commandErrors: {},
        activeSystemTool: "mods",
        windowManager: initialWindowManagerState,
        activeSubpage: null,
        activeSettingsSection: "general",
        activitySelection: null,
        aiFloating: initialAiFloatingState,
      };
    case "private.loading":
      if (action.attempt !== state.attempts.privateSystems) return state;
      return { ...state, privateSystems: loading() };
    case "private.ready": {
      if (action.attempt !== state.attempts.privateSystems) return state;
      const policy = action.mode.capability_policy;
      return {
        ...state,
        privateSystems: {
          status: "ready",
          value: {
            mode: action.mode,
            autostart: action.autostart,
            visualPreferences: action.visualPreferences,
            layout: action.layout,
            workspaces: action.workspaces,
            workspacePage: action.workspacePage,
          },
        },
        activeSystemTool: availableSystemTool(state.activeSystemTool, policy),
        windowManager: policy.desktop_workspace
          ? windowReducer(state.windowManager, {
              type: "layout.loaded",
              snapshot: action.layout,
              restoreHostWindow: action.workspacePage.kind !== "local_personal",
              personalWorkspaceId:
                state.auth.status === "ready"
                  ? (state.auth.value.personal_workspace_id ?? null)
                  : null,
            })
          : initialWindowManagerState,
        activeSettingsSection: availableSettingsSection(
          state.activeSettingsSection,
          policy,
        ),
        aiFloating: policy.personal_beichen
          ? state.aiFloating
          : initialAiFloatingState,
      };
    }
    case "private.failed":
      if (action.attempt !== state.attempts.privateSystems) return state;
      return {
        ...state,
        privateSystems: { status: "failed", message: action.message },
      };
    case "command.started":
      return {
        ...state,
        busy: { ...state.busy, [action.command]: true },
        commandErrors: withoutCommandError(state.commandErrors, action.command),
      };
    case "command.failed":
      return {
        ...state,
        busy: { ...state.busy, [action.command]: false },
        commandErrors: {
          ...state.commandErrors,
          [action.command]: action.message,
        },
      };
    case "command.finished":
      return {
        ...state,
        busy: { ...state.busy, [action.command]: false },
      };
    case "mode.changed": {
      const policy = action.mode.capability_policy;
      const updated = updatePrivateSystems(state, { mode: action.mode });
      return {
        ...updated,
        activeSystemTool: availableSystemTool(state.activeSystemTool, policy),
        windowManager: state.windowManager,
        activeSettingsSection: availableSettingsSection(
          state.activeSettingsSection,
          policy,
        ),
        activitySelection: null,
        aiFloating: policy.personal_beichen
          ? state.aiFloating
          : initialAiFloatingState,
      };
    }
    case "workspace.changed": {
      const updated = updatePrivateSystems(state, {
        workspaces: action.workspaces,
        workspacePage: action.workspacePage,
        layout: action.layout,
      });
      return {
        ...updated,
        busy: { ...updated.busy, layout: false, component: false },
        activeSystemTool:
          state.privateSystems.status === "ready"
            ? firstWorkspaceSystemTool(
                action.workspacePage,
                state.privateSystems.value.mode.capability_policy,
              )
            : "workspaces",
        windowManager: windowReducer(
          {
            ...initialWindowManagerState,
            viewport: state.windowManager.viewport,
            layoutEpoch: state.windowManager.layoutEpoch,
          },
          {
            type: "layout.loaded",
            snapshot: action.layout,
            restoreHostWindow: action.workspacePage.kind !== "local_personal",
            personalWorkspaceId:
              state.auth.status === "ready"
                ? (state.auth.value.personal_workspace_id ?? null)
                : null,
          },
        ),
        activeSubpage: null,
        activitySelection: null,
        aiFloating: initialAiFloatingState,
      };
    }
    case "workspace.directory_changed":
      return updatePrivateSystems(state, { workspaces: action.workspaces });
    case "workspace.projection_refreshed": {
      if (
        state.privateSystems.status !== "ready" ||
        state.privateSystems.value.workspacePage.workspace_id !==
          action.workspacePage.workspace_id
      ) {
        return updatePrivateSystems(state, { workspaces: action.workspaces });
      }
      const updated = updatePrivateSystems(state, {
        workspaces: action.workspaces,
        workspacePage: action.workspacePage,
      });
      return {
        ...updated,
        activeSystemTool: workspaceToolAvailable(
          state.activeSystemTool,
          action.workspacePage,
        )
          ? state.activeSystemTool
          : firstWorkspaceSystemTool(
              action.workspacePage,
              state.privateSystems.value.mode.capability_policy,
            ),
        activeSubpage:
          state.activeSubpage === null ||
          workspaceToolAvailable(state.activeSubpage, action.workspacePage)
            ? state.activeSubpage
            : null,
      };
    }
    case "autostart.changed":
      return updatePrivateSystems(state, { autostart: action.autostart });
    case "visual.changed":
      return updatePrivateSystems(state, {
        visualPreferences: action.visualPreferences,
      });
    case "exit.planned":
      return {
        ...state,
        busy: { ...state.busy, exit: false },
        exitPlan: action.plan,
      };
    case "exit.cleared":
      return {
        ...state,
        busy: { ...state.busy, exit: false },
        commandErrors: withoutCommandError(state.commandErrors, "exit"),
        exitPlan: null,
      };
    case "desktop.tool_selected":
      if (
        state.privateSystems.status === "ready" &&
        !systemToolAvailable(
          action.target,
          state.privateSystems.value.mode.capability_policy,
        )
      ) {
        return state;
      }
      if (action.target === "settings") {
        return {
          ...state,
          activeSubpage: "settings",
          activeSettingsSection: "general",
          activitySelection: null,
        };
      }
      return {
        ...state,
        activeSystemTool: action.target,
        activitySelection: null,
      };
    case "desktop.window": {
      const windowManager = windowReducer(state.windowManager, action.action);
      if (
        windowManager === state.windowManager &&
        state.activitySelection === null
      ) {
        return state;
      }
      return {
        ...state,
        windowManager,
        activitySelection: null,
      };
    }
    case "desktop.subpage_opened":
      return {
        ...state,
        activeSubpage: action.target,
        activeSettingsSection: "general",
        activitySelection: null,
      };
    case "desktop.subpage_closed":
      return {
        ...state,
        activeSubpage: null,
        activeSettingsSection: "general",
        activitySelection: null,
      };
    case "desktop.settings_section_selected":
      return {
        ...state,
        activeSettingsSection: action.section,
        activitySelection: null,
      };
    case "activity.selection_changed":
      return {
        ...state,
        activitySelection:
          action.selection === null
            ? null
            : { surfaceId: action.surfaceId, object: action.selection },
      };
    case "desktop.ai":
      return {
        ...state,
        aiFloating: aiFloatingReducer(state.aiFloating, action.action),
      };
    case "retry":
      return retryFailedBoundaries(state);
  }
}

export function selectAppPhase(state: AppState): AppPhase {
  if (
    state.bootstrap.status === "failed" ||
    state.auth.status === "failed" ||
    state.events.status === "failed"
  ) {
    return "failed";
  }
  if (
    state.bootstrap.status !== "ready" ||
    state.auth.status !== "ready" ||
    state.events.status !== "ready"
  ) {
    return "booting";
  }
  if (!isAuthenticated(state.auth.value)) {
    return "locked";
  }
  if (state.privateSystems.status === "failed") {
    return "failed";
  }
  return state.privateSystems.status === "ready" ? "ready" : "loading_private";
}

export function selectFailureMessage(state: AppState): string | null {
  for (const boundary of [
    state.bootstrap,
    state.auth,
    state.events,
    state.privateSystems,
  ]) {
    if (boundary.status === "failed") {
      return boundary.message;
    }
  }
  return null;
}

export function isAuthenticated(status: IdentityAuthStatus): boolean {
  return (
    status.phase === "authenticated" && status.personal_workspace_id !== null
  );
}

export function systemToolAvailable(
  target: SystemToolTarget,
  policy: RuntimeModeCapabilities,
): boolean {
  switch (target) {
    case "browser":
      return policy.personal_browser;
    case "forum":
      return policy.workspace_client;
    case "components":
    case "notebook":
    case "multimedia":
    case "planner":
    case "resource_manager":
    case "jobs":
    case "downloads":
    case "mods":
    case "mod_store":
    case "llm_jobs":
    case "live2d":
      return policy.personal_workspace;
    case "local_files":
      return policy.personal_workspace || policy.workspace_client;
    case "ai":
    case "pixel_room":
    case "vision_control":
      return true;
    case "server_control":
      return policy.personal_device_service || policy.circle_service;
    case "profile":
    case "workspaces":
    case "settings":
    case "notifications":
      return true;
  }
}

function availableSystemTool(
  target: SystemToolTarget,
  policy: RuntimeModeCapabilities,
): SystemToolTarget {
  if (systemToolAvailable(target, policy)) return target;
  if (policy.circle_service && !policy.personal_workspace) {
    return "server_control";
  }
  return systemToolAvailable("profile", policy) ? "profile" : "workspaces";
}

function firstWorkspaceSystemTool(
  page: WorkspacePageDeclaration,
  policy: RuntimeModeCapabilities,
): SystemToolTarget {
  const candidates: ReadonlyArray<SystemToolTarget> = [
    "planner",
    "mods",
    "components",
    "forum",
    "resource_manager",
    "downloads",
    "local_files",
    "jobs",
    "mod_store",
    "llm_jobs",
    "browser",
    "ai",
  ];
  return (
    candidates.find(
      (target) =>
        systemToolAvailable(target, policy) &&
        workspacePageProvidesTool(page, target),
    ) ?? "workspaces"
  );
}

function workspaceToolAvailable(
  target: SystemToolTarget,
  page: WorkspacePageDeclaration,
): boolean {
  if (
    target === "profile" ||
    target === "workspaces" ||
    target === "settings" ||
    target === "notifications"
  ) {
    return true;
  }
  if (target === "server_control" || target === "vision_control")
    return page.kind === "local_personal";
  return workspacePageProvidesTool(page, target);
}

function workspacePageProvidesTool(
  page: WorkspacePageDeclaration,
  target: SystemToolTarget,
): boolean {
  if (target === "components") return page.components.length > 0;
  if (target === "planner") return true;
  if (target === "pixel_room") return true;
  if (target === "ai") return true;
  if (target === "forum") {
    return page.fixed_modules.some(
      (module) =>
        module.module_id === "server.forum" &&
        module.kind === "forum" &&
        module.availability === "available" &&
        module.service_mode === "workspace_service",
    );
  }
  if (target === "local_files") {
    return page.kind === "local_personal" || page.kind === "server" && page.fixed_modules.some(module =>
      module.module_id === "server.local_files" && module.kind === "local_files" &&
      module.availability === "available" && module.service_mode === "workspace_service");
  }
  if (target === "mods") {
    return (
      page.fixed_modules.some(
        (module) =>
          workspaceCatalogModuleVisible(module.module_id) &&
          module.availability === "available",
      ) ||
      (page.channels ?? []).some(
        (channel) => channel.availability === "available",
      )
    );
  }
  const moduleId = workspaceModuleIdForTool(target);
  return (
    moduleId !== null &&
    page.fixed_modules.some(
      (module) =>
        canonicalWorkspaceModuleId(module.module_id) === moduleId &&
        module.availability === "available",
    )
  );
}

function workspaceModuleIdForTool(target: SystemToolTarget): string | null {
  switch (target) {
    case "notebook":
      return "system.notebook";
    case "multimedia":
      return "system.multimedia";
    case "resource_manager":
      return "system.resource_manager";
    case "downloads":
      return "system.download_center";
    case "local_files":
      return "system.local_file_manager";
    case "jobs":
      return "system.job_center";
    case "mod_store":
      return "system.mod_store";
    case "llm_jobs":
      return "system.job_center";
    case "browser":
      return "system.browser";
    case "vision_control":
      return "system.vision_control";
    case "forum":
      return "server.forum";
    case "ai":
      return "system.ai_floating";
    case "planner":
    case "pixel_room":
      return null;
    default:
      return null;
  }
}

function canonicalWorkspaceModuleId(moduleId: string): string {
  return moduleId === "system.resource_explorer" ||
    moduleId === "system.knowledge_tables"
    ? "system.resource_manager"
    : moduleId;
}

function workspaceCatalogModuleVisible(moduleId: string): boolean {
  return ![
    "system.resource_explorer",
    "system.knowledge_tables",
    "system.resource_manager",
    "system.download_center",
    "system.local_file_manager",
    "server.local_files",
    "system.job_center",
    "system.llm_job_status",
    "system.component_catalog",
    "system.mod_store",
    "system.profile",
    "system.workspaces",
    "system.settings",
    "system.notifications",
    "server.forum",
  ].includes(moduleId);
}

function availableSettingsSection(
  section: SettingsSection,
  policy: RuntimeModeCapabilities,
): SettingsSection {
  if (section === "beichen" && !policy.personal_beichen) return "general";
  return section;
}

function retryFailedBoundaries(state: AppState): AppState {
  return {
    ...state,
    bootstrap:
      state.bootstrap.status === "failed" ? loading() : state.bootstrap,
    auth: state.auth.status === "failed" ? loading() : state.auth,
    privateSystems:
      state.privateSystems.status === "failed"
        ? loading()
        : state.privateSystems,
    events: state.events.status === "failed" ? loading() : state.events,
    attempts: {
      bootstrap:
        state.bootstrap.status === "failed" || state.auth.status === "failed"
          ? state.attempts.bootstrap + 1
          : state.attempts.bootstrap,
      privateSystems:
        state.privateSystems.status === "failed"
          ? state.attempts.privateSystems + 1
          : state.attempts.privateSystems,
      events:
        state.events.status === "failed"
          ? state.attempts.events + 1
          : state.attempts.events,
    },
  };
}

function updatePrivateSystems(
  state: AppState,
  patch: Partial<{
    mode: RuntimeModeStatus;
    autostart: DesktopAutostartStatus | null;
    visualPreferences: VisualPreferences;
    layout: DesktopLayoutSnapshot;
    workspaces: WorkspaceListResult;
    workspacePage: WorkspacePageDeclaration;
  }>,
): AppState {
  if (state.privateSystems.status !== "ready") {
    return state;
  }
  return {
    ...state,
    privateSystems: {
      status: "ready",
      value: { ...state.privateSystems.value, ...patch },
    },
  };
}

function withoutCommandError(
  errors: Readonly<Partial<Record<CommandName, string>>>,
  command: CommandName,
): Readonly<Partial<Record<CommandName, string>>> {
  const next = { ...errors };
  delete next[command];
  return next;
}
