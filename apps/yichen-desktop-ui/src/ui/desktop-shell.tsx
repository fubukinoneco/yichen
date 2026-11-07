import { BeichenSettingsPanel } from "../components/settings/beichen/settings-panel.js";
import { fixedModuleInstanceProjectionSupported, fixedModuleWindowDefinition, sameModuleInstanceBinding, type NotebookModuleProjectionInput } from "../modules/fixed-module-window-registry.js";
import { setNotebookProjectionHost } from "../modules/notebook/host-ports.js";
import { getNotebookController, getNotebookRuntimeScopeVersion, prepareNotebookProjectionHandoff, resetNotebookRuntimeScope, restoreNotebookInstance } from "../modules/notebook/notebook-runtime.js";
import { assertDesktopMultimediaCanEnd, configureMultimediaRuntimeOwner, endDesktopMultimediaInstance, getDesktopMultimediaRuntime, getMultimediaRuntimeScopeVersion, openDesktopMultimedia, openMultimediaLocalFile, setMultimediaProjectionHost, type MultimediaProjectionInput } from "../platform/multimedia-runtime.js";
import { VersionMaintenanceSettings } from "../components/settings/version-maintenance.js";
import { DependencySettings } from "../components/settings/dependencies.js";

export { embeddedFrontendFailureMessage } from "../components/settings/beichen/frontend-error.js";
export {
  BeichenRepairModeControl,
  BeichenRepairStatus,
} from "../components/settings/beichen/repair-panel.js";

import {
  Activity,
  Blocks,
  BookOpen,
  Bot,
  BrainCircuit,
  Camera,
  Clock3,
  CloudSun,
  Database,
  Download,
  Folder,
  Globe2,
  House,
  ListChecks,
  LoaderCircle,
  LogOut,
  MessageSquareText,
  Monitor,
  Music2,
  PackageOpen,
  PanelsTopLeft,
  Pencil,
  Plus,
  Power,
  Save,
  ServerCog,
  Settings,
  Settings2,
  Smile,
  Sparkles,
  Trash2,
  XCircle,
} from "lucide-react";
import type { ComponentType, MouseEvent as ReactMouseEvent } from "react";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";

import type {
  ActivityObjectRef,
  BrowserInstanceSnapshot,
  ComponentInstanceControlAction,
  ConfirmationBinding,
  DesktopAutostartStatus,
  DesktopCloseBehavior,
  DesktopClosePreference,
  IdentityAuthStatus,
  RuntimeMode,
  RuntimeModeStatus,
  WorkspaceFixedModuleDeclaration,
  WorkspaceListResult,
  WorkspacePageDeclaration,
} from "../../../../.tmp/yichen-contracts/index.js";
import {
  AI_DESKTOP_WINDOW_ID,
  shouldShowContextualAiFloat,
} from "../ai/ai-surface-policy.js";
import {
  type ActivityContext,
  activityContextForWindow,
  resolveActivityContext,
} from "../app/activity-context.js";
import { buildActivityContextEnvelope } from "../app/activity-projection.js";
import {
  type ActivitySelection,
  type FullPageTarget,
  type SettingsSection,
  type SystemToolTarget,
  systemToolAvailable,
} from "../app/app-state.js";
import { BrowserModuleMenu } from "../components/browser/browser-module-menu.js";
import {
  compensateComponentBindings,
  componentBindingCompensations,
} from "../components/component-binding-compensation.js";
import {
  beginComponentInstanceDestroyConfirmation,
  type ComponentCatalogItem,
  type ComponentCatalogOpenResult,
  type ComponentInstanceDestroyConfirmation,
  cancelComponentInstanceDestroyConfirmation,
  componentInstanceStateLabel,
  componentWindowViewportStyles,
  createComponentInstanceDestroyConfirmation,
  executeComponentInstanceDestroyWithCleanup,
  failComponentInstanceDestroyConfirmation,
  preferredComponentInstance,
} from "../components/component-catalog-model.js";
import {
  activateComponentFullPageProjection,
  ComponentFullPageOperationGate,
  type ComponentFullPageSession,
  resolveComponentFullPageProjection,
  restoreComponentWindowProjection,
} from "../components/component-full-page-projection.js";
import {
  ComponentInstanceDialog,
  type ComponentInstanceDialogDraft,
} from "../components/component-instance-dialog.js";
import { ComponentInstanceMenu } from "../components/component-instance-menu.js";
import {
  type ComponentLayoutRestoreResult,
  commitPendingComponentProjectionRemoval,
  restoreComponentLayoutProjections,
  validateDormantComponentLayoutProjections,
} from "../components/component-layout-restoration.js";
import {
  ComponentProjectionHandoffError,
  type ComponentProjectionTransitionReason,
  runComponentProjectionTransition,
} from "../components/component-projection-handoff.js";
import { RemoteForumSidebar } from "../components/forum/remote-forum-sidebar.js";
import { RemoteForumView } from "../components/forum/remote-forum-view.js";
import { InstanceAppearanceEditor } from "../components/instance-appearance-editor.js";
import { TransferCenterView } from "../components/transfers/transfer-center-view.js";
import { localFilesSourceAvailable } from "../modules/local-files/local-files-view.js";
import { LocalFilesSidebar, type LocalFilesSidebarWindow } from "../modules/local-files/local-files-sidebar.js";
import { isLocalFilesWindow, LocalFilesWindowSessions, LocalFilesWindowSessionScopes } from "../modules/local-files/local-files-window-sessions.js";
import { scopedLocalFilesCutReference } from "../modules/local-files/local-files-cut-reference.js";
import { createNativeLocalFilesRuntime, createRemoteLocalFilesRuntime } from "../platform/local-files-runtime.js";
import { SystemJobStatusView } from "../components/jobs/system-job-status-view.js";
import { systemJobStatusCoordinatorFor } from "../components/jobs/system-job-status-store.js";
import { ModStorePanel } from "../components/mod-store/mod-store-panel.js";
import {
  createDefaultProfile,
  type PersonProfile,
  ProfileAvatar,
  ProfilePage,
  ProfileStore,
  ProfileSummary,
  subscribeProfileChanges,
} from "../components/profile/index.js";
import { ResourceLogicSidebar } from "../components/resources/resource-logic-tree.js";
import { ResourceManagerView } from "../components/resources/resource-manager-view.js";
import { ServerAuthorizationPanel } from "../components/server/server-authorization-panel.js";
import { ServerControlView } from "../components/server/server-control-view.js";
import { WorkspaceMemberList } from "../components/server/workspace-member-list.js";
import { CapabilityRegistryView } from "../components/settings/capability-registry-view.js";
import { LlmWorkbenchSettingsPanel } from "../components/settings/llm-workbench-settings.js";
import { VisualCustomizationSettings } from "../components/settings/visual-customization-settings.js";
import {
  consumeSharedComponentLayoutRestoration,
  createSharedComponentLayoutRestoration,
  retainSharedComponentLayoutRestoration,
  type SharedComponentLayoutRestoration,
} from "../components/shared-component-layout-restoration.js";
import {
  type ComponentCatalogViewState,
  useComponentCatalog,
} from "../components/use-component-catalog.js";
import { WorkspaceConnectionStatus } from "../components/workspaces/workspace-connection-status.js";
import { WorkspaceManagementView } from "../components/workspaces/workspace-management-view.js";
import { runtimeModeLabel } from "../core/runtime-mode-view.js";
import { effectAttributes } from "../design/effects.js";
import {
  destroyInstanceVisualPreferences,
  instanceVisualOwnerRef,
} from "../design/instance-visual-preferences.js";
import {
  AI_VISUAL_OWNER_REF,
  ownerRefForWindow,
  useInstanceOwnerViewportStyle,
  useInstanceWindowStyles,
} from "../design/instance-visual-style.js";
import type { VisualPreferences } from "../design/visual-preferences.js";
import { recordYichenDiagnostic } from "../diagnostics/yichen-diagnostics.js";
import { BeichenExtensionSettings } from "../speech/beichen-extension-settings.js";
import { ConversationStickerManager } from "../modules/conversation/conversation-sticker-picker.js";
import { PixelRoomSettingsPanel } from "../modules/pixel-room/index.js";
import type { RoomShortcut } from "../modules/pixel-room/world-ports.js";
import {
  type PlanningOpenTarget,
  planningOpenTargetForRuntime,
  PlanningPage,
  type PlanningRuntimePort,
  type PlanningScopedOpenTarget,
  PlanningSidebar,
} from "../modules/planning/index.js";
import {
  VisionControlPage,
  VisionControlSidebar,
} from "../modules/vision-control/index.js";
import { publishNotification } from "../notifications/notification-center.js";
import type { AuthenticatedServerRuntimeBundle } from "../platform/authenticated-server-runtime-bundle.js";
import type { LocalFileMediaSeed } from "../components/component-authoring-api.js";
import type { ComponentLocalFileInputs, ConsumeLocalFileMediaSeed } from "../components/component-local-file-input.js";
import type { OpenLocalFileMedia } from "../platform/local-file-media.js";
import {
  browserRuntime,
  hasNativeBrowserRuntime,
} from "../platform/browser-runtime.js";
import { createCompletionDrivenPoller } from "../platform/completion-driven-poller.js";
import { componentRuntime } from "../platform/component-runtime.js";
import {
  desktopLayout,
  desktopLayoutIdForWorkspace,
} from "../platform/desktop-layout.js";
import { desktopWindowRuntime } from "../platform/desktop-window-runtime.js";
import {
  type HourlyWeather,
  loadHourlyWeather,
} from "../platform/hourly-weather.js";
import {
  acceptLocalServerPage,
  beginLocalServerPageRead,
  createLocalServerPageAuthorityState,
  failLocalServerPageRead,
  type LocalServerPageAuthorityState,
} from "../platform/local-server-page-authority.js";
import { createPlanningHostRuntime } from "../platform/planning-host-runtime.js";
import type { WorkspaceCapabilityRuntimePort } from "../platform/remote-capability-runtime.js";
import type { ResourceManagerLogicIndexTargetResult } from "../platform/resource-manager-runtime.js";
import { requireStandardFeedbackTool } from "../tools/standard-tools/operation-feedback.js";
import {
  deriveRuntimeLeaseSnapshot,
  planRuntimeLeaseTransition,
  type RuntimeLeaseTarget,
  type RuntimeLeaseTransition,
} from "../windows/runtime-lease-coordinator.js";
import { runtimeLeaseTargetForWindow } from "../windows/runtime-lifecycle-window-policy.js";
import { browserExecutionSignature } from "../windows/runtime-projection-policy.js";
import { overlappingWindowPairs } from "../windows/window-layout.js";
import { windowLifecycleOperations } from "../windows/window-lifecycle-operation-coordinator.js";
import {
  activeDesktopWindows,
  conversationDesktopWindowInput,
  createLayoutSnapshot,
  type DesktopMutationAction,
  type DesktopWindowRecord,
  hasLocalFilesWindowLayoutCapacity,
  type InvalidPendingComponentProjection,
  invalidPendingComponentProjections,
  isWindowPresentationBlockedByLock,
  MAX_DESKTOP_LAYOUT_WINDOWS,
  MAX_WORKSPACE_DESKTOPS,
  type PendingComponentProjection,
  pendingComponentProjections,
  type WindowAction,
  type WindowManagerState,
  type WindowPresentation,
  type WindowViewport,
  windowPresentation,
  windowReducer,
} from "../windows/window-state.js";
import type { AiConversationBindings } from "./ai-floating-layer.js";
import { ConfirmationLayer, LocalConfirmationLayer } from "./confirmation-layer.js";
import {
  type ContextMenuCommand,
  ContextMenuLayer,
  type ContextMenuState,
} from "./context-menu-layer.js";
import { ConversationFloatingLayer } from "./conversation-floating-layer.js";
import { FullPageLayer } from "./full-page-layer.js";
import { INSTANCE_EDIT_REQUIRES_LAYOUT_MESSAGE } from "./instance-management-menu.js";
import {
  type PixelRoomWindowPresentationPorts,
  WindowContentHost,
  WindowLayer,
  windowSupportsFullPage,
} from "./window-layer.js";

type Icon = ComponentType<Readonly<{ size?: number; strokeWidth?: number }>>;

function minimizedWindowIcon(window: DesktopWindowRecord): Icon {
  switch (window.kind) {
    case "browser":
      return Globe2;
    case "component_view":
      return Blocks;
    case "ai_conversation":
      return Bot;
    case "server_forum":
      return MessageSquareText;
    case "fixed_module":
      return House;
    case "workspace_summary":
      return Monitor;
  }
}

export function minimizedWindowContextCommands(
  window: DesktopWindowRecord,
  requestPresentation: (
    windowId: string,
    presentation: WindowPresentation,
  ) => void,
): ReadonlyArray<ContextMenuCommand> {
  return [
    {
      commandId: `minimized.${window.id}.expand`,
      label: "展开",
      run: () => requestPresentation(window.id, "desktop"),
    },
    {
      commandId: `minimized.${window.id}.close`,
      label: "关闭",
      run: () => requestPresentation(window.id, "closed"),
    },
  ];
}

function componentProjectionFromWindow(
  window: Extract<DesktopWindowRecord, { kind: "component_view" }>,
): PendingComponentProjection {
  return {
    desktopId: window.desktopId,
    windowId: window.id,
    instanceId: window.instanceId,
    componentId: window.componentId,
    viewId: window.viewId,
    styleProfileRef: window.styleProfileRef,
    presentation: windowPresentation(window),
    hidden: windowPresentation(window) !== "desktop",
  };
}

function runtimeLeaseSnapshot(manager: WindowManagerState) {
  return deriveRuntimeLeaseSnapshot(manager, {
    resolveTarget: runtimeLeaseTargetForWindow,
  });
}

function componentWindowMatchesTarget(
  window: DesktopWindowRecord,
  target: RuntimeLeaseTarget,
): window is Extract<DesktopWindowRecord, { kind: "component_view" }> {
  return (
    target.kind === "component" &&
    window.kind === "component_view" &&
    window.componentId === target.definitionId &&
    window.instanceId === target.instanceId
  );
}

function sameRuntimeLeaseTarget(
  left: RuntimeLeaseTarget,
  right: RuntimeLeaseTarget,
): boolean {
  return (
    left.kind === right.kind &&
    left.definitionId === right.definitionId &&
    left.instanceId === right.instanceId
  );
}

type ComponentRefreezeCompensationPort = Readonly<{
  refreeze: (
    transitions: ReadonlyArray<RuntimeLeaseTransition>,
  ) => Promise<void>;
  list?: typeof componentRuntime.list;
  status?: typeof componentRuntime.status;
  recordDiagnostic?: typeof recordYichenDiagnostic;
}>;

export async function compensateAndVerifyComponentRefreeze(
  transitions: ReadonlyArray<RuntimeLeaseTransition>,
  port: ComponentRefreezeCompensationPort,
): Promise<
  Readonly<{
    complete: boolean;
    refreezeFailed: boolean;
    verificationFailed: boolean;
    unresolvedInstanceIds: ReadonlyArray<string>;
  }>
> {
  const targets = [
    ...new Map(
      transitions
        .filter((transition) => transition.target.kind === "component")
        .map((transition) => [
          `${transition.target.definitionId}:${transition.target.instanceId}`,
          transition.target,
        ]),
    ).values(),
  ];
  if (targets.length === 0) {
    return {
      complete: true,
      refreezeFailed: false,
      verificationFailed: false,
      unresolvedInstanceIds: [],
    };
  }

  let refreezeFailed = false;
  try {
    await port.refreeze(transitions);
  } catch {
    refreezeFailed = true;
  }

  const list = port.list ?? (() => componentRuntime.list());
  const status =
    port.status ?? ((instanceId) => componentRuntime.status(instanceId));
  const recordDiagnostic = port.recordDiagnostic ?? recordYichenDiagnostic;
  let unresolved = targets.map((target) => ({
    target,
    causeCode: "component.projection_restore.refreeze_verification_failed",
  }));
  let verificationFailed = false;
  try {
    const listed = await list();
    const verified = await Promise.all(
      targets.map(async (target) => {
        const componentState = listed.instances.find(
          (instance) =>
            instance.instance_id === target.instanceId &&
            instance.component_id === target.definitionId,
        )?.state;
        try {
          const runtimeEntry = await status(target.instanceId);
          const runtimeIsSuspended =
            runtimeEntry.instance.owner_kind === "component" &&
            runtimeEntry.instance.owner_id === target.definitionId &&
            runtimeEntry.instance.instance_id === target.instanceId &&
            runtimeEntry.instance.lifecycle === "suspended";
          return {
            target,
            complete: componentState === "suspended" && runtimeIsSuspended,
            verificationFailed: false,
          };
        } catch {
          return { target, complete: false, verificationFailed: true };
        }
      }),
    );
    verificationFailed = verified.some((result) => result.verificationFailed);
    unresolved = verified
      .filter((result) => !result.complete)
      .map((result) => ({
        target: result.target,
        causeCode: result.verificationFailed
          ? "component.projection_restore.refreeze_verification_failed"
          : "component.projection_restore.refreeze_compensation_incomplete",
      }));
  } catch {
    verificationFailed = true;
  }

  if (unresolved.length > 0) {
    await Promise.all(
      unresolved.map(({ target, causeCode }) =>
        recordDiagnostic({
          code: "component.projection_restore_deferred",
          componentId: target.definitionId,
          instanceId: target.instanceId,
          causeCode,
        }).catch(() => undefined),
      ),
    );
  }

  return {
    complete: unresolved.length === 0,
    refreezeFailed,
    verificationFailed,
    unresolvedInstanceIds: unresolved.map(({ target }) => target.instanceId),
  };
}

type DesktopManagementPrompt = Readonly<{
  mode: "rename" | "delete";
  desktopId: string;
}>;

type BrowserMenuState = Readonly<{ x: number; y: number }>;

type ComponentMenuState = Readonly<{
  x: number;
  y: number;
  componentId: string;
}>;

type ComponentInstancePrompt = Readonly<{
  mode: "create" | "edit";
  componentId: string;
  instanceId: string | null;
  initialStyleId: string;
  busy: boolean;
  error: string | null;
}>;

const LAYOUT_RESTORE_MIN_SETTLE_MS = 160;
const LAYOUT_RESTORE_FALLBACK_SETTLE_MS = 800;
const LAYOUT_RESTORE_TIMEOUT_MS = 5_000;
const LAYOUT_RESTORE_STABLE_SAMPLES = 4;
const componentFeedbackTool = requireStandardFeedbackTool();

export async function waitForStableLayoutViewport(
  expectedHostSize: WindowViewport,
  isActive: () => boolean = () => true,
): Promise<WindowViewport | null> {
  const startedAt = performance.now();
  let previousSignature = "";
  let stableSamples = 0;
  let lastStableViewport: WindowViewport | null = null;
  while (performance.now() - startedAt < LAYOUT_RESTORE_TIMEOUT_MS) {
    await new Promise<void>((resolve) => {
      window.requestAnimationFrame(() => resolve());
    });
    if (!isActive()) return null;
    const layer = document.querySelector<HTMLElement>(".window-layer");
    const hostSize = await desktopWindowRuntime.logicalSize();
    if (!isActive()) return null;
    if (
      layer === null ||
      hostSize === null ||
      layer.clientWidth < 240 ||
      layer.clientHeight < 160
    ) {
      previousSignature = "";
      stableSamples = 0;
      continue;
    }
    const viewport = {
      width: layer.clientWidth,
      height: layer.clientHeight,
    };
    const signature = `${Math.round(hostSize.width)}:${Math.round(
      hostSize.height,
    )}:${viewport.width}:${viewport.height}`;
    if (signature === previousSignature) stableSamples += 1;
    else {
      previousSignature = signature;
      stableSamples = 1;
    }
    const elapsed = performance.now() - startedAt;
    const hostMatchesExpected =
      Math.abs(hostSize.width - expectedHostSize.width) <= 2 &&
      Math.abs(hostSize.height - expectedHostSize.height) <= 2;
    if (stableSamples >= LAYOUT_RESTORE_STABLE_SAMPLES) {
      lastStableViewport = viewport;
    }
    if (
      stableSamples >= LAYOUT_RESTORE_STABLE_SAMPLES &&
      elapsed >= LAYOUT_RESTORE_MIN_SETTLE_MS &&
      (hostMatchesExpected || elapsed >= LAYOUT_RESTORE_FALLBACK_SETTLE_MS)
    ) {
      return viewport;
    }
  }
  if (lastStableViewport !== null) return lastStableViewport;
  throw new Error("desktop.layout_restore_viewport_unstable");
}

const identityTimeFormatter = new Intl.DateTimeFormat("zh-CN", {
  hour: "2-digit",
  minute: "2-digit",
  hour12: false,
});
const identityDateFormatter = new Intl.DateTimeFormat("zh-CN", {
  month: "short",
  day: "numeric",
  weekday: "short",
});

const primaryTools: ReadonlyArray<{
  target: SystemToolTarget;
  label: string;
  icon: Icon;
}> = [
  { target: "planner", label: "计划", icon: ListChecks },
  { target: "vision_control", label: "视觉模块", icon: Camera },
  { target: "mods", label: "模组", icon: PackageOpen },
  { target: "components", label: "组件", icon: Blocks },
  { target: "forum", label: "论坛", icon: MessageSquareText },
  { target: "resource_manager", label: "资源管理器", icon: Database },
  { target: "downloads", label: "上传与下载", icon: Download },
  { target: "local_files", label: "文件", icon: Folder },
  { target: "mod_store", label: "仓库", icon: PackageOpen },
  { target: "server_control", label: "服务器控制", icon: ServerCog },
];

const systemTools: ReadonlyArray<{
  target: SystemToolTarget;
  label: string;
  icon: Icon;
}> = [
  { target: "jobs", label: "系统工作状态", icon: Activity },
  { target: "settings", label: "设置", icon: Settings },
];

const localPixelRoomModule: WorkspaceFixedModuleDeclaration = {
  module_id: "system.pixel_room",
  display_name: "像素房间",
  kind: "pixel_room",
  availability: "available",
  service_mode: "local_only",
};

function resolveContextualAiActivity(
  expandedWindow: DesktopWindowRecord | undefined,
  activeSubpage: FullPageTarget | null,
  activeSettingsSection: SettingsSection,
  activeTool: SystemToolTarget,
  windowManager: WindowManagerState,
  workspacePage: WorkspacePageDeclaration,
): ActivityContext | null {
  if (expandedWindow !== undefined) {
    return expandedWindow.id === AI_DESKTOP_WINDOW_ID
      ? null
      : activityContextForWindow(expandedWindow, "full_page");
  }
  if (activeSubpage === null) return null;
  return resolveActivityContext({
    activeSubpage,
    activeSettingsSection,
    activeSystemTool: activeTool,
    windowManager,
    activeWorkspace: {
      workspaceId: workspacePage.workspace_id,
      displayName: workspacePage.display_name,
    },
  });
}

function contextIncludesWorkspace(context: ActivityContext): boolean {
  return !(
    context.moduleId === "system.profile" ||
    context.moduleId === "system.workspaces" ||
    context.moduleId === "system.server_control" ||
    context.moduleId === "system.ai_avatar" ||
    context.moduleId.startsWith("system.settings.")
  );
}

function IdentityAvatar({
  personId,
  displayName,
}: Readonly<{
  personId: string | null;
  displayName: string;
}>) {
  const store = useMemo(
    () => (personId === null ? null : new ProfileStore(personId)),
    [personId],
  );
  const [profile, setProfile] = useState<PersonProfile>(() =>
    createDefaultProfile(displayName),
  );

  useEffect(() => {
    if (store === null) {
      setProfile(createDefaultProfile(displayName));
      return;
    }
    const refresh = () => {
      try {
        setProfile(store.load().profile);
      } catch {
        setProfile(createDefaultProfile(displayName));
      }
    };
    refresh();
    return subscribeProfileChanges(store.personId, refresh);
  }, [displayName, store]);

  return <ProfileAvatar profile={profile} size="compact" />;
}

export function DesktopShell({
  auth,
  modeStatus,
  autostart,
  closePreference,
  visualPreferences,
  workspaces,
  workspacePage,
  serverRuntimes,
  personalPlanningRuntime,
  activeTool,
  modeBusy,
  workspaceBusy,
  autostartBusy,
  closePreferenceBusy,
  closePreferenceError,
  logoutBusy,
  layoutBusy,
  externalBlockingLayerOpen,
  errors,
  onSelectTool,
  onSelectWorkspace,
  onWorkspaceDirectoryChanged,
  onRefreshWorkspaceProjection,
  onChangeMode,
  onChangeAutostart,
  onChangeClosePreference,
  onChangeVisualPreferences,
  onLoadBeichenFrontend,
  onLogout,
  onExit,
  onPrepareMaintenanceExit,
  onSaveLayout,
  onOpenCatalogComponent,
  componentLocalFileInputs = {},
  onConsumeLocalFileMediaSeed,
  onControlCatalogComponent,
  windowManager,
  dispatchWindow,
  activeSubpage,
  activeSettingsSection,
  activitySelection,
  aiConversation,
  onSelectSettingsSection,
  onActivitySelectionChange,
  onOpenSubpage,
  onCloseSubpage,
}: Readonly<{
  auth: IdentityAuthStatus;
  modeStatus: RuntimeModeStatus;
  autostart: DesktopAutostartStatus | null;
  closePreference: DesktopClosePreference | null;
  visualPreferences: VisualPreferences;
  workspaces: WorkspaceListResult;
  workspacePage: WorkspacePageDeclaration;
  serverRuntimes: AuthenticatedServerRuntimeBundle;
  personalPlanningRuntime?: PlanningRuntimePort | null;
  activeTool: SystemToolTarget;
  modeBusy: boolean;
  workspaceBusy: boolean;
  autostartBusy: boolean;
  closePreferenceBusy: boolean;
  closePreferenceError: string | null;
  logoutBusy: boolean;
  layoutBusy: boolean;
  externalBlockingLayerOpen: boolean;
  errors: Readonly<{
    logout?: string;
    mode?: string;
    autostart?: string;
    layout?: string;
    component?: string;
    workspace?: string;
  }>;
  onSelectTool: (target: SystemToolTarget) => void;
  onSelectWorkspace: (
    workspaceId: string,
    forceReload?: boolean,
  ) => Promise<void>;
  onWorkspaceDirectoryChanged: (workspaces: WorkspaceListResult) => void;
  onRefreshWorkspaceProjection: (workspaceId: string) => Promise<void>;
  onChangeMode: (mode: RuntimeMode) => Promise<boolean>;
  onChangeAutostart: (enabled: boolean) => Promise<boolean>;
  onChangeClosePreference: (behavior: DesktopCloseBehavior) => Promise<boolean>;
  onChangeVisualPreferences: (preferences: VisualPreferences) => void;
  onLoadBeichenFrontend: () => Promise<string>;
  onLogout: () => Promise<void>;
  onExit: () => void;
  onPrepareMaintenanceExit: () => Promise<void>;
  onSaveLayout: (
    managerOverride?: WindowManagerState,
    failureMessage?: string,
    options?: Readonly<{ deferEditingCommit?: boolean }>,
  ) => Promise<number | null>;
  onOpenCatalogComponent: (
    componentId: string,
    instanceId?: string | null,
    createNew?: boolean,
    viewportStyleId?: string | null,
    resourceUseId?: string | null,
    localFileMediaSeed?: LocalFileMediaSeed | null,
  ) => Promise<ComponentCatalogOpenResult>;
  componentLocalFileInputs?: ComponentLocalFileInputs;
  onConsumeLocalFileMediaSeed?: ConsumeLocalFileMediaSeed | undefined;
  onControlCatalogComponent: (
    instanceId: string,
    expectedRevision: number,
    action: ComponentInstanceControlAction,
  ) => Promise<boolean>;
  windowManager: WindowManagerState;
  dispatchWindow: (action: WindowAction) => void;
  activeSubpage: FullPageTarget | null;
  activeSettingsSection: SettingsSection;
  activitySelection: ActivitySelection | null;
  aiConversation: AiConversationBindings;
  onSelectSettingsSection: (section: SettingsSection) => void;
  onActivitySelectionChange: (
    surfaceId: string,
    selection: ActivityObjectRef | null,
  ) => void;
  onOpenSubpage: (target: FullPageTarget) => void;
  onCloseSubpage: () => void;
}>) {
  const openLocalFileMedia: OpenLocalFileMedia = openMultimediaLocalFile;
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);
  const [browserMenu, setBrowserMenu] = useState<BrowserMenuState | null>(null);
  const [componentMenu, setComponentMenu] = useState<ComponentMenuState | null>(
    null,
  );
  const [componentMenuBusyId, setComponentMenuBusyId] = useState<string | null>(
    null,
  );
  const [componentInstancePrompt, setComponentInstancePrompt] =
    useState<ComponentInstancePrompt | null>(null);
  const [expandedWindowId, setExpandedWindowIdState] = useState<string | null>(null);
  const expandedWindowIdRef = useRef<string | null>(null);
  const setExpandedWindowId = useCallback((windowId: string | null) => {
    expandedWindowIdRef.current = windowId;
    setExpandedWindowIdState(windowId);
  }, []);
  const fileWindowSourceAvailable = auth.person_id != null && localFilesSourceAvailable(workspacePage);
  const fileWindowSessionScopes = useMemo(() => new LocalFilesWindowSessionScopes(),
    [auth.person_id, serverRuntimes.runtimeScope, serverRuntimes.identityScope]);
  const fileWindowSessions = fileWindowSourceAvailable && auth.person_id != null ? fileWindowSessionScopes.scope(
    JSON.stringify([workspacePage.kind, workspacePage.workspace_id]), () => {
    const source = workspacePage.kind === "local_personal" ? "native_owner" : "remote";
    const cutReference = source === "native_owner" ? scopedLocalFilesCutReference(JSON.stringify([source, auth.person_id, workspacePage.workspace_id])) : undefined;
    return new LocalFilesWindowSessions(() => source === "native_owner" ? createNativeLocalFilesRuntime() :
      createRemoteLocalFilesRuntime(workspacePage.workspace_id), cutReference);
  }) : null;
  const fileWindows = windowManager.windows.filter(window => isLocalFilesWindow(window) && windowPresentation(window) !== "closed");
  const fileWindowIds = fileWindows.map(window => window.id).join("\u0000");
  const fileSidebarWindows: ReadonlyArray<LocalFilesSidebarWindow> = fileWindows.map(window => ({ id: window.id, title: window.title,
    desktopLabel: windowManager.desktops.find(desktop => desktop.desktopId === window.desktopId)?.name ?? "桌面",
    active: window.id === expandedWindowId || window.id === windowManager.activeWindowId && window.desktopId === windowManager.activeDesktopId }));
  const latestFileWindowSessions = useRef(fileWindowSessions);
  latestFileWindowSessions.current = fileWindowSessions;
  useEffect(() => fileWindowSessionScopes.connect(), [fileWindowSessionScopes]);
  useEffect(() => { fileWindowSessions?.reconcile(fileWindowIds.length === 0 ? [] : fileWindowIds.split("\u0000")); }, [fileWindowSessions, fileWindowIds]);
  const [previewedMinimizedWindowId, setPreviewedMinimizedWindowId] = useState<
    string | null
  >(null);
  const [aiAppearanceOpen, setAiAppearanceOpen] = useState(false);
  const pixelRoomCloseGuards = useRef(
    new Map<string, () => boolean | Promise<boolean>>(),
  );
  const [forumInitialSelection, setForumInitialSelection] = useState<Readonly<{
    boardId: string;
    threadId: string;
  }> | null>(null);
  const [planningTarget, setPlanningTarget] = useState<
    PlanningScopedOpenTarget | undefined
  >();
  const fallbackPlanningRuntime = useMemo(
    () =>
      personalPlanningRuntime === undefined &&
      workspacePage.kind === "local_personal" &&
      auth.person_id != null
        ? createPlanningHostRuntime(
            `${serverRuntimes.runtimeScope}:${workspacePage.workspace_id}`,
            workspacePage.workspace_id,
          )
        : null,
    [
      auth.person_id,
      personalPlanningRuntime,
      serverRuntimes.runtimeScope,
      workspacePage.kind,
      workspacePage.workspace_id,
    ],
  );
  useEffect(
    () => () => fallbackPlanningRuntime?.dispose(),
    [fallbackPlanningRuntime],
  );
  const planningRuntime =
    workspacePage.kind === "local_personal"
      ? (personalPlanningRuntime ?? fallbackPlanningRuntime)
      : null;
  useEffect(() => {
    setPlanningTarget((current) => current?.runtime === planningRuntime ? current : undefined);
  }, [planningRuntime]);
  const [resourceManagerLaunch, setResourceManagerLaunch] = useState<
    Readonly<{
      requestId: number;
      page: "overview" | "table" | "logic";
      indexTarget: ResourceManagerLogicIndexTargetResult | null;
    }>
  >({ requestId: 0, page: "overview", indexTarget: null });
  const [localServerWorkspacePage, setLocalServerWorkspacePage] =
    useState<LocalServerPageAuthorityState>(() =>
      createLocalServerPageAuthorityState(),
    );
  const componentFullPageGate = useRef(new ComponentFullPageOperationGate());
  const componentFullPageSession = useRef<ComponentFullPageSession | null>(
    null,
  );
  const [desktopPrompt, setDesktopPrompt] =
    useState<DesktopManagementPrompt | null>(null);
  const [componentDestroyConfirmation, setComponentDestroyConfirmation] =
    useState<ComponentInstanceDestroyConfirmation | null>(null);
  const [multimediaEnd, setMultimediaEnd] = useState<{
    instanceId: string; title: string; scope: number; busy: boolean; error: string | null;
  } | null>(null);
  const multimediaEndInFlight = useRef(false);
  const [desktopNameDraft, setDesktopNameDraft] = useState("");
  const [uiScaleDraft, setUiScaleDraft] = useState(windowManager.uiScale);
  const componentCatalog = useComponentCatalog(
    workspacePage,
    workspacePage.kind === "local_personal" &&
      (activeTool === "components" || activeSubpage === "components"),
  );
  const roomShortcutContext = useRef({
    workspacePage,
    onOpenCatalogComponent,
    onSelectTool,
    onOpenSubpage,
    openAiConversationWindow,
    openForumWindow,
    openNotebookLibrary,
  });
  roomShortcutContext.current = {
    workspacePage,
    onOpenCatalogComponent,
    onSelectTool,
    onOpenSubpage,
    openAiConversationWindow,
    openForumWindow,
    openNotebookLibrary,
  };
  const availableRoomShortcuts = useMemo(
    () => [
      ...workspacePage.components
        .filter(
          (item) =>
            item.availability === "available" &&
            (workspacePage.kind === "local_personal" ||
              item.service_mode === "workspace_service"),
        )
        .map((item) => ({
          kind: "component" as const,
          id: item.component_id,
          label: item.display_name,
        })),
      ...workspacePage.fixed_modules
        .filter(
          (item) =>
            item.availability === "available" &&
            (item.module_id === "system.ai_floating" ||
              item.module_id === "server.conversation" ||
              item.module_id === "server.forum" ||
              (workspacePage.kind === "local_personal" &&
                toolForModuleId(item.module_id) !== null)),
        )
        .map((item) => ({
          kind: "module" as const,
          id: item.module_id,
          label: item.display_name,
        })),
    ],
    [workspacePage],
  );
  const openRoomShortcut = useCallback(
    async (target: RoomShortcut, signal: AbortSignal) => {
      signal.throwIfAborted();
      const context = roomShortcutContext.current;
      if (target.kind === "component") {
        const result = await context.onOpenCatalogComponent(target.id);
        if (result.status !== "opened")
          throw new Error("当前工作区暂时无法打开这个组件。");
        return;
      }
      if (
        target.id === "system.ai_floating" ||
        target.id === "server.conversation"
      ) {
        context.openAiConversationWindow();
        return;
      }
      if (target.id === "server.forum") {
        context.openForumWindow();
        return;
      }
      if (target.id === "system.notebook" && context.workspacePage.kind === "local_personal") {
        await context.openNotebookLibrary();
        return;
      }
      if (target.id === "system.multimedia" && context.workspacePage.kind === "local_personal") {
        await openDesktopMultimedia();
        return;
      }
      const tool = toolForModuleId(target.id);
      if (context.workspacePage.kind !== "local_personal" || tool === null) {
        throw new Error("当前工作区尚未提供这个模块的打开入口。");
      }
      if (isFullPageTarget(tool)) context.onOpenSubpage(tool);
      else context.onSelectTool(tool);
    },
    [],
  );
  const registerPixelRoomCloseGuard = useCallback(
    (key: string, guard: () => boolean | Promise<boolean>) => {
      pixelRoomCloseGuards.current.set(key, guard);
      return () => {
        if (pixelRoomCloseGuards.current.get(key) === guard)
          pixelRoomCloseGuards.current.delete(key);
      };
    },
    [],
  );
  const pixelRoomPresentation = useMemo<PixelRoomWindowPresentationPorts>(
    () => ({
      openShortcut: openRoomShortcut,
      availableShortcuts: availableRoomShortcuts,
      registerCloseGuard: registerPixelRoomCloseGuard,
      activityStore: aiConversation?.activityStore,
    }),
    [
      openRoomShortcut,
      availableRoomShortcuts,
      registerPixelRoomCloseGuard,
      aiConversation?.activityStore,
    ],
  );
  const componentMenuItem =
    componentMenu === null
      ? null
      : (componentCatalog.state.items.find(
          (item) => item.componentId === componentMenu.componentId,
        ) ?? null);
  const componentPromptItem =
    componentInstancePrompt === null
      ? null
      : (componentCatalog.state.items.find(
          (item) => item.componentId === componentInstancePrompt.componentId,
        ) ?? null);
  const componentPromptInstance =
    componentInstancePrompt?.instanceId === null ||
    componentInstancePrompt?.instanceId === undefined ||
    componentPromptItem === null
      ? null
      : (componentPromptItem.instances.find(
          (instance) =>
            instance.instance_id === componentInstancePrompt.instanceId,
        ) ?? null);
  const latestWindowManager = useRef(windowManager);
  const layoutRestorationOperations = useRef(
    new Map<string, SharedComponentLayoutRestoration>(),
  );
  const invalidProjectionCleanupOperations = useRef(
    new Map<
      string,
      Promise<
        ReadonlyArray<
          Readonly<{
            projection: InvalidPendingComponentProjection;
            revision: number;
          }>
        >
      >
    >(),
  );
  const dormantProjectionCleanupOperations = useRef(
    new Map<
      string,
      Promise<
        ReadonlyArray<
          Readonly<{
            projection: PendingComponentProjection;
            revision: number;
          }>
        >
      >
    >(),
  );
  const desktopSwitchInFlight = useRef(false);
  const forumProjectionCleanupOperation = useRef<{ key: string } | null>(null);
  latestWindowManager.current = windowManager;
  const visibleDesktopWindows = activeDesktopWindows(windowManager);
  const minimizedDesktopWindows = activeDesktopWindows(
    windowManager,
    true,
  ).filter((window) => windowPresentation(window) === "minimized");
  const localServerForumRequested =
    workspacePage.kind === "local_personal" &&
    (activeTool === "forum" ||
      activeSubpage === "forum" ||
      windowManager.windows.some((window) => window.kind === "server_forum"));
  const forumWorkspacePage =
    workspacePage.kind === "server"
      ? workspacePage
      : localServerWorkspacePage.page;
  const forumCapabilityRuntime: WorkspaceCapabilityRuntimePort =
    workspacePage.kind === "server"
      ? serverRuntimes.remoteCapability
      : serverRuntimes.localServerCapability;
  const forumAvailable = workspaceForumAvailable(forumWorkspacePage);
  const forumOwnerControlsEnabled = localServerForumOwnerControlsAvailable(
    workspacePage,
    forumWorkspacePage,
  );
  const onRefreshForumProjection = useCallback(
    (workspaceId: string) =>
      workspacePage.kind === "server"
        ? onRefreshWorkspaceProjection(workspaceId)
        : Promise.resolve(),
    [onRefreshWorkspaceProjection, workspacePage.kind],
  );
  const unavailableForumWindowSignature =
    workspacePage.kind !== "server" || forumAvailable
      ? ""
      : windowManager.windows
          .filter(
            (window) =>
              window.kind === "server_forum" &&
              window.contextRef === workspacePage.workspace_id,
          )
          .map((window) => `${window.desktopId}:${window.id}`)
          .sort()
          .join("\u0000");
  const activeBrowserExecutionSignature =
    browserExecutionSignature(windowManager);
  const expandedWindow = windowManager.windows.find(
    (window) => window.id === expandedWindowId,
  );
  const expandedWindowProjection = useMemo(
    () => (expandedWindow === undefined ? [] : [expandedWindow]),
    [expandedWindow],
  );
  const expandedWindowVisualStyles = useInstanceWindowStyles(
    auth.person_id ?? null,
    expandedWindowProjection,
  );
  const expandedVisualOwnerRef =
    expandedWindow === undefined ? null : ownerRefForWindow(expandedWindow);
  const modalBlockingLayerOpen =
    externalBlockingLayerOpen ||
    aiAppearanceOpen ||
    desktopPrompt !== null ||
    componentInstancePrompt !== null ||
    componentDestroyConfirmation !== null || multimediaEnd !== null;
  const nativeSurfaceBlocked =
    modalBlockingLayerOpen ||
    layoutBusy ||
    contextMenu !== null ||
    browserMenu !== null ||
    componentMenu !== null;
  const blockingLayerOpen =
    modalBlockingLayerOpen ||
    activeSubpage !== null ||
    expandedWindow !== undefined;
  const aiEnabled = modeStatus.capability_policy.personal_beichen;
  const aiVisualStyle = useInstanceOwnerViewportStyle(
    auth.person_id ?? null,
    AI_VISUAL_OWNER_REF,
  );
  const contextualActivityContext = resolveContextualAiActivity(
    expandedWindow,
    activeSubpage,
    activeSettingsSection,
    activeTool,
    windowManager,
    workspacePage,
  );
  const currentPageActivity = contextualActivityContext ?? resolveActivityContext({
    activeSubpage,
    activeSettingsSection,
    activeSystemTool: activeTool,
    windowManager: {
      ...windowManager,
      windows: windowManager.windows.filter((window) => window.kind !== "ai_conversation"),
    },
    activeWorkspace: { workspaceId: workspacePage.workspace_id, displayName: workspacePage.display_name },
  });
  const desktopAiActivityContext = buildActivityContextEnvelope(
    currentPageActivity,
    auth,
    modeStatus,
    [],
    activitySelection?.surfaceId === currentPageActivity.surfaceId ? activitySelection.object : null,
    contextIncludesWorkspace(currentPageActivity) ? workspacePage : null,
    currentPageActivity.surfaceKind === "full_page"
      ? null
      : visibleDesktopWindows.map((window) => window.title),
  );
  const contextualTargetId = expandedWindow?.id ?? activeSubpage ?? null;
  const contextualAiVisible =
    aiEnabled &&
    workspacePage.kind === "local_personal" &&
    contextualActivityContext !== null &&
    shouldShowContextualAiFloat(
      contextualTargetId,
      auth.phase === "authenticated",
    );
  const contextualAiActivityContext =
    contextualAiVisible && contextualActivityContext !== null
      ? buildActivityContextEnvelope(
          contextualActivityContext,
          auth,
          modeStatus,
          [],
          activitySelection?.surfaceId === contextualActivityContext.surfaceId
            ? activitySelection.object
            : null,
          contextIncludesWorkspace(contextualActivityContext)
            ? workspacePage
            : null,
        )
      : null;
  const contextualAiKey = contextualAiVisible
    ? (contextualActivityContext?.surfaceId ?? null)
    : null;
  const previousContextualAiKey = useRef<string | null>(null);

  // biome-ignore lint/correctness/useExhaustiveDependencies: a workspace change invalidates a workspace-scoped forum selection
  useEffect(() => {
    setForumInitialSelection(null);
  }, [workspacePage.workspace_id]);

  useEffect(() => {
    if (activeSubpage !== "planner") {
      setPlanningTarget(undefined);
    }
  }, [activeSubpage]);

  useEffect(() => {
    if (workspacePage.kind !== "local_personal") {
      setLocalServerWorkspacePage(createLocalServerPageAuthorityState());
      return;
    }
    if (!localServerForumRequested) return;
    let active = true;
    const refresh = async () => {
      setLocalServerWorkspacePage(beginLocalServerPageRead);
      await serverRuntimes.localServerCapability
        .page()
        .then((page) => {
          if (active) {
            setLocalServerWorkspacePage((current) =>
              acceptLocalServerPage(current, page),
            );
          }
        })
        .catch(() => {
          if (!active) return;
          setLocalServerWorkspacePage(failLocalServerPageRead);
        });
    };
    const poller = createCompletionDrivenPoller(refresh, 15_000);
    poller.start();
    return () => {
      active = false;
      poller.stop();
    };
  }, [
    localServerForumRequested,
    serverRuntimes.localServerCapability,
    workspacePage.kind,
  ]);

  useEffect(() => {
    if (forumAvailable || unavailableForumWindowSignature.length === 0) return;
    const workspaceId = workspacePage.workspace_id;
    const operationKey = `${workspaceId}\u0000${windowManager.layoutEpoch}\u0000${unavailableForumWindowSignature}`;
    if (forumProjectionCleanupOperation.current?.key === operationKey) return;
    const operation = { key: operationKey };
    forumProjectionCleanupOperation.current = operation;
    let active = true;
    const layoutId = desktopLayoutIdForWorkspace(
      workspaceId,
      workspacePage.kind === "local_personal",
    );
    void (async () => {
      let savedRevision: number | null = null;
      for (let attempt = 0; attempt < 3; attempt += 1) {
        try {
          const saved = await desktopLayout.removeInstanceProjection(
            layoutId,
            "server_forum",
            workspaceId,
          );
          if (!active) return;
          savedRevision = saved.revision;
          break;
        } catch {
          if (!active) return;
          if (attempt < 2) {
            await new Promise<void>((resolve) => {
              globalThis.setTimeout(resolve, 150 * 2 ** attempt);
            });
          }
        }
      }
      if (savedRevision === null) {
        publishNotification({
          source: "服务器论坛",
          message: "论坛权限已撤销，但视窗布局清理失败；下次权限刷新将重试。",
          level: "error",
        });
        return;
      }
      dispatchWindow({
        type: "window.instance_remove_committed",
        kind: "server_forum",
        contextRef: workspaceId,
        revision: savedRevision,
      });
    })().finally(() => {
      if (forumProjectionCleanupOperation.current === operation) {
        forumProjectionCleanupOperation.current = null;
      }
    });
    return () => {
      active = false;
      if (forumProjectionCleanupOperation.current === operation) {
        forumProjectionCleanupOperation.current = null;
      }
    };
  }, [
    dispatchWindow,
    forumAvailable,
    unavailableForumWindowSignature,
    windowManager.layoutEpoch,
    workspacePage,
  ]);

  useEffect(() => {
    if (expandedWindowId !== null && expandedWindow === undefined) {
      componentFullPageGate.current.invalidate();
      componentFullPageSession.current = null;
      setExpandedWindowId(null);
    }
  }, [expandedWindow, expandedWindowId]);

  useEffect(() => {
    if (!hasNativeBrowserRuntime()) return;
    let active = true;
    let retryTimer: ReturnType<typeof globalThis.setTimeout> | null = null;
    let attempt = 0;
    const runningInstanceIds =
      activeBrowserExecutionSignature.length === 0
        ? []
        : activeBrowserExecutionSignature.split("\u0000");
    const reconcile = () => {
      attempt += 1;
      void browserRuntime.reconcileExecution(runningInstanceIds).catch(() => {
        if (!active) return;
        if (attempt < 4) {
          retryTimer = globalThis.setTimeout(
            reconcile,
            Math.min(2_000, 250 * 2 ** (attempt - 1)),
          );
          return;
        }
        publishNotification({
          source: "浏览器",
          message: "网页运行状态未能同步，页面实例已保留，可切换桌面后重试。",
          level: "warning",
        });
      });
    };
    reconcile();
    return () => {
      active = false;
      if (retryTimer !== null) globalThis.clearTimeout(retryTimer);
    };
  }, [activeBrowserExecutionSignature]);

  async function openExpandedWindow(windowId: string): Promise<void> {
    if (expandedWindowIdRef.current !== null) return;
    const requested = activeDesktopWindows(latestWindowManager.current).find(
      (window) => window.id === windowId,
    );
    if (requested === undefined || !windowSupportsFullPage(requested)) return;
    if (requested.kind !== "component_view") {
      if (componentFullPageGate.current.isIdle()) {
        if (requested.kind === "fixed_module" && requested.contextRef === "system.notebook" && requested.moduleInstance !== undefined) {
          try { await prepareNotebookProjectionHandoff(requested.moduleInstance.instanceId); }
          catch { return; }
          if (latestWindowManager.current.activeDesktopId !== requested.desktopId) return;
        }
        setExpandedWindowId(windowId);
      }
      return;
    }

    const token = componentFullPageGate.current.beginOpen(windowId);
    if (token === null) return;
    try {
      const catalog = await componentRuntime.catalog();
      if (!componentFullPageGate.current.isCurrent(token, "opening")) return;
      const current = latestWindowManager.current.windows.find(
        (window) => window.id === windowId,
      );
      if (
        current?.kind !== "component_view" ||
        current.bindingId !== requested.bindingId ||
        current.bindingRevision !== requested.bindingRevision
      ) {
        throw new Error("component.full_page_window_changed");
      }
      const registration = catalog.components.find(
        (component) => component.component_id === current.componentId,
      );
      if (registration === undefined) {
        throw new Error("component.full_page_catalog_unavailable");
      }
      const resolution = resolveComponentFullPageProjection(
        current,
        registration,
      );
      if (resolution.status === "unsupported") {
        componentFullPageGate.current.abortOpen(token);
        publishNotification({
          source: "组件系统",
          message:
            resolution.reason === "full_page_unavailable"
              ? "该组件视窗没有声明对应的完整子页面。"
              : "组件的完整子页面声明无效，已拒绝打开。",
          level:
            resolution.reason === "full_page_unavailable" ? "info" : "error",
        });
        return;
      }
      const transition = await runComponentProjectionTransition(
        current.componentId,
        current.instanceId,
        async () => {
          if (!componentFullPageGate.current.isCurrent(token, "opening")) {
            return null;
          }
          const listed = await componentRuntime.list();
          if (!componentFullPageGate.current.isCurrent(token, "opening")) {
            return null;
          }
          const currentAfterHandoff = latestWindowManager.current.windows.find(
            (window) => window.id === windowId,
          );
          if (
            currentAfterHandoff?.kind !== "component_view" ||
            currentAfterHandoff.bindingId !== current.bindingId ||
            currentAfterHandoff.bindingRevision !== current.bindingRevision ||
            currentAfterHandoff.viewId !== current.viewId ||
            currentAfterHandoff.viewportStyleId !== current.viewportStyleId
          ) {
            throw new Error("component.full_page_window_changed");
          }
          const instance = listed.instances.find(
            (candidate) => candidate.instance_id === current.instanceId,
          );
          if (instance?.state !== "active") {
            throw new Error("component.full_page_instance_unavailable");
          }
          return {
            instanceRevision: instance.revision,
            projected: await activateComponentFullPageProjection(
              current,
              resolution,
              instance.revision,
              (...args) => componentRuntime.activate(...args),
            ),
          };
        },
        { preserveInstanceResources: true, reason: "full_page_open" },
      );
      if (transition === null) return;
      const { instanceRevision, projected } = transition;
      if (!componentFullPageGate.current.isCurrent(token, "opening")) {
        await restoreComponentWindowProjection(
          projected.session,
          instanceRevision,
          (...args) => componentRuntime.activate(...args),
        );
        return;
      }
      dispatchWindow({
        type: "window.component_rebound",
        windowId,
        binding: projected.binding,
        projection: "temporary_start",
      });
      componentFullPageSession.current = projected.session;
      if (!componentFullPageGate.current.commitOpen(token)) {
        componentFullPageSession.current = null;
        await restoreComponentWindowProjection(
          projected.session,
          instanceRevision,
          (...args) => componentRuntime.activate(...args),
        );
        return;
      }
      setExpandedWindowId(windowId);
    } catch {
      componentFullPageGate.current.abortOpen(token);
    }
  }

  async function closeExpandedWindow(): Promise<void> {
    const session = componentFullPageSession.current;
    if (session === null) {
      const projected = latestWindowManager.current.windows.find(window => window.id === expandedWindowIdRef.current);
      if (projected?.kind === "fixed_module" && projected.contextRef === "system.notebook" && projected.moduleInstance !== undefined) {
        try { await prepareNotebookProjectionHandoff(projected.moduleInstance.instanceId); }
        catch { return; }
      }
      setExpandedWindowId(null);
      return;
    }
    const token = componentFullPageGate.current.beginClose(session.windowId);
    if (token === null) return;
    try {
      const restored = await runComponentProjectionTransition(
        session.componentId,
        session.instanceId,
        async () => {
          if (!componentFullPageGate.current.isCurrent(token, "closing")) {
            return null;
          }
          const listed = await componentRuntime.list();
          if (!componentFullPageGate.current.isCurrent(token, "closing")) {
            return null;
          }
          const projectedWindow = latestWindowManager.current.windows.find(
            (window) => window.id === session.windowId,
          );
          if (
            projectedWindow?.kind !== "component_view" ||
            projectedWindow.bindingId !== session.bindingId ||
            projectedWindow.instanceId !== session.instanceId ||
            projectedWindow.transientComponentProjection === undefined
          ) {
            throw new Error("component.full_page_window_changed");
          }
          const instance = listed.instances.find(
            (candidate) => candidate.instance_id === session.instanceId,
          );
          if (instance?.state !== "active") {
            throw new Error("component.full_page_instance_unavailable");
          }
          return restoreComponentWindowProjection(
            session,
            instance.revision,
            (...args) => componentRuntime.activate(...args),
          );
        },
        { preserveInstanceResources: true, reason: "full_page_close" },
      );
      if (restored === null) return;
      if (!componentFullPageGate.current.isCurrent(token, "closing")) return;
      const current = latestWindowManager.current.windows.find(
        (window) => window.id === session.windowId,
      );
      if (
        current?.kind !== "component_view" ||
        current.bindingId !== session.bindingId ||
        current.transientComponentProjection === undefined
      ) {
        throw new Error("component.full_page_window_changed");
      }
      dispatchWindow({
        type: "window.component_rebound",
        windowId: session.windowId,
        binding: restored,
        projection: "temporary_restore",
      });
      if (!componentFullPageGate.current.commitClose(token)) return;
      componentFullPageSession.current = null;
      setExpandedWindowId(null);
    } catch {
      componentFullPageGate.current.abortClose(token);
    }
  }

  const restoreProjectionSet = useCallback(
    async (
      projections: ReadonlyArray<PendingComponentProjection>,
      resumeSuspended: boolean,
      reason: ComponentProjectionTransitionReason,
    ): Promise<ComponentLayoutRestoreResult> => {
      await componentBindingCompensations.retry((bindingId, expectedRevision) =>
        componentRuntime.release(bindingId, expectedRevision),
      );
      return restoreComponentLayoutProjections(
        projections,
        {
          catalog: () => componentRuntime.catalog(),
          listInstances: async () => (await componentRuntime.list()).instances,
          controlInstance: (instanceId, expectedRevision) =>
            componentRuntime.control(instanceId, expectedRevision, "resume"),
          activate: (...args) => componentRuntime.activate(...args),
          release: (bindingId, expectedRevision) =>
            componentRuntime.release(bindingId, expectedRevision),
          transition: (componentId, instanceId, operation) =>
            runComponentProjectionTransition(
              componentId,
              instanceId,
              operation,
              {
                executionDisposition: "continue",
                resourceDisposition: "transfer",
                reason,
              },
            ),
        },
        { resumeSuspended },
      );
    },
    [],
  );

  const applyRestorationResult = useCallback(
    async (result: ComponentLayoutRestoreResult): Promise<void> => {
      for (const restored of result.restored) {
        const stillPending = pendingComponentProjections(
          latestWindowManager.current,
          restored.projection.desktopId,
          true,
        ).some(
          (projection) =>
            projection.windowId === restored.projection.windowId &&
            projection.instanceId === restored.projection.instanceId,
        );
        if (!stillPending) {
          const compensated = await componentBindingCompensations.release(
            {
              bindingId: restored.binding.binding_id,
              expectedRevision: restored.binding.revision,
            },
            (bindingId, expectedRevision) =>
              componentRuntime.release(bindingId, expectedRevision),
          );
          if (!compensated) {
            void recordYichenDiagnostic({
              code: "component.projection_restore_deferred",
              componentId: restored.projection.componentId,
              instanceId: restored.projection.instanceId,
              causeCode:
                "component.projection_restore.binding_compensation_failed",
            });
          }
          continue;
        }
        dispatchWindow({
          type: "window.component_projection_materialized",
          desktopId: restored.projection.desktopId,
          binding: restored.binding,
        });
      }

      let cleanupManager = latestWindowManager.current;
      for (const failure of result.permanent) {
        const cleanup = await commitPendingComponentProjectionRemoval(
          cleanupManager,
          failure.projection,
          onSaveLayout,
        );
        if (cleanup.disposition === "deferred") {
          void recordYichenDiagnostic({
            code: "component.projection_restore_deferred",
            componentId: failure.projection.componentId,
            instanceId: failure.projection.instanceId,
            causeCode: "component.layout_save_failed",
          });
          continue;
        }
        if (cleanup.disposition !== "committed") continue;
        cleanupManager = cleanup.manager;
        dispatchWindow({
          type: "window.pending_component_projection_remove_committed",
          desktopId: failure.projection.desktopId,
          windowId: failure.projection.windowId,
          revision: cleanup.revision,
        });
        void recordYichenDiagnostic({
          code: "component.projection_restore_failed",
          componentId: failure.projection.componentId,
          instanceId: failure.projection.instanceId,
          causeCode: `component.projection_restore.${failure.reason}`,
        });
      }
      for (const failure of result.deferred) {
        if (failure.orphanedBinding !== undefined) {
          await componentBindingCompensations.release(
            failure.orphanedBinding,
            (bindingId, expectedRevision) =>
              componentRuntime.release(bindingId, expectedRevision),
          );
        }
        if (
          failure.reason === "instance_suspended" ||
          failure.reason === "handoff_failed"
        ) {
          continue;
        }
        void recordYichenDiagnostic({
          code: "component.projection_restore_deferred",
          componentId: failure.projection.componentId,
          instanceId: failure.projection.instanceId,
          causeCode: `component.projection_restore.${failure.reason}`,
        });
      }
    },
    [dispatchWindow, onSaveLayout],
  );

  const cleanupInvalidPendingProjections = useCallback(async (): Promise<
    ReadonlyArray<
      Readonly<{
        projection: InvalidPendingComponentProjection;
        revision: number;
      }>
    >
  > => {
    let cleanupManager = latestWindowManager.current;
    const committed: Array<{
      projection: InvalidPendingComponentProjection;
      revision: number;
    }> = [];
    for (const projection of invalidPendingComponentProjections(
      cleanupManager,
    )) {
      const cleanup = await commitPendingComponentProjectionRemoval(
        cleanupManager,
        projection,
        onSaveLayout,
      );
      const diagnosticIdentity = {
        ...(projection.componentId === null
          ? {}
          : { componentId: projection.componentId }),
        instanceId: projection.instanceId,
      };
      if (cleanup.disposition === "deferred") {
        void recordYichenDiagnostic({
          code: "component.projection_restore_deferred",
          ...diagnosticIdentity,
          causeCode: "component.layout_save_failed",
        });
        continue;
      }
      if (cleanup.disposition !== "committed") continue;
      cleanupManager = cleanup.manager;
      committed.push({ projection, revision: cleanup.revision });
      void recordYichenDiagnostic({
        code: "component.projection_restore_failed",
        ...diagnosticIdentity,
        causeCode: `component.projection_restore.${projection.reason}`,
      });
    }
    return committed;
  }, [onSaveLayout]);

  const activePendingProjectionSignature = pendingComponentProjections(
    windowManager,
  )
    .map(
      (projection) =>
        `${projection.desktopId}\u0000${projection.windowId}\u0000${projection.instanceId}\u0000${projection.viewId}\u0000${projection.styleProfileRef}`,
    )
    .join("\u0001");

  useEffect(() => {
    if (activePendingProjectionSignature.length === 0) return;
    let active = true;
    const key = `${workspacePage.workspace_id}\u0000${activePendingProjectionSignature}`;
    let operation = layoutRestorationOperations.current.get(key);
    if (operation === undefined) {
      operation = createSharedComponentLayoutRestoration(
        restoreProjectionSet(
          pendingComponentProjections(latestWindowManager.current),
          false,
          "layout_restore",
        ),
      );
      layoutRestorationOperations.current.set(key, operation);
      const trackedOperation = operation;
      void operation.promise
        .finally(() => {
          if (
            layoutRestorationOperations.current.get(key) === trackedOperation
          ) {
            layoutRestorationOperations.current.delete(key);
          }
        })
        .catch(() => undefined);
    }
    const releaseConsumer = retainSharedComponentLayoutRestoration(operation);
    void consumeSharedComponentLayoutRestoration(
      operation,
      () => active,
      applyRestorationResult,
      async (result) => {
        const failed = await compensateComponentBindings(
          [
            ...result.restored.map(({ binding }) => ({
              bindingId: binding.binding_id,
              expectedRevision: binding.revision,
            })),
            ...result.deferred.flatMap(({ orphanedBinding }) =>
              orphanedBinding === undefined ? [] : [orphanedBinding],
            ),
          ],
          (bindingId, expectedRevision) =>
            componentRuntime.release(bindingId, expectedRevision),
        );
        if (failed.length > 0) {
          void recordYichenDiagnostic({
            code: "component.projection_restore_deferred",
            causeCode:
              "component.projection_restore.binding_compensation_failed",
          });
        }
      },
    ).catch(() => {
      if (active) {
        void recordYichenDiagnostic({
          code: "component.projection_restore_deferred",
          causeCode: "component.projection_restore.operation_failed",
        });
      }
    });
    return () => {
      active = false;
      releaseConsumer();
    };
  }, [
    activePendingProjectionSignature,
    applyRestorationResult,
    restoreProjectionSet,
    workspacePage.workspace_id,
  ]);

  const invalidPendingProjectionSignature = invalidPendingComponentProjections(
    windowManager,
  )
    .map(
      (projection) =>
        `${projection.desktopId}\u0000${projection.windowId}\u0000${projection.instanceId}\u0000${projection.reason}`,
    )
    .join("\u0001");

  useEffect(() => {
    if (invalidPendingProjectionSignature.length === 0) return;
    let active = true;
    const key = `${workspacePage.workspace_id}\u0000invalid\u0000${invalidPendingProjectionSignature}`;
    let operation = invalidProjectionCleanupOperations.current.get(key);
    if (operation === undefined) {
      operation = cleanupInvalidPendingProjections();
      invalidProjectionCleanupOperations.current.set(key, operation);
      void operation
        .finally(() => {
          if (
            invalidProjectionCleanupOperations.current.get(key) === operation
          ) {
            invalidProjectionCleanupOperations.current.delete(key);
          }
        })
        .catch(() => undefined);
    }
    void operation
      .then((committed) => {
        if (!active) return;
        for (const item of committed) {
          dispatchWindow({
            type: "window.pending_component_projection_remove_committed",
            desktopId: item.projection.desktopId,
            windowId: item.projection.windowId,
            revision: item.revision,
          });
        }
      })
      .catch(() => undefined);
    return () => {
      active = false;
    };
  }, [
    cleanupInvalidPendingProjections,
    dispatchWindow,
    invalidPendingProjectionSignature,
    workspacePage.workspace_id,
  ]);

  const dormantPendingProjectionSignature = windowManager.desktops
    .flatMap((desktop) =>
      pendingComponentProjections(windowManager, desktop.desktopId, true),
    )
    .filter(
      (projection) =>
        projection.presentation === "closed" ||
        projection.desktopId !== windowManager.activeDesktopId,
    )
    .map(
      (projection) =>
        `${projection.desktopId}\u0000${projection.windowId}\u0000${projection.instanceId}\u0000${projection.componentId}\u0000${projection.viewId}\u0000${projection.styleProfileRef}`,
    )
    .sort()
    .join("\u0001");

  useEffect(() => {
    if (dormantPendingProjectionSignature.length === 0) return;
    let active = true;
    const key = `${workspacePage.workspace_id}\u0000dormant\u0000${dormantPendingProjectionSignature}`;
    let operation = dormantProjectionCleanupOperations.current.get(key);
    if (operation === undefined) {
      operation = (async () => {
        const manager = latestWindowManager.current;
        const projections = manager.desktops
          .flatMap((desktop) =>
            pendingComponentProjections(manager, desktop.desktopId, true),
          )
          .filter(
            (projection) =>
              projection.presentation === "closed" ||
              projection.desktopId !== manager.activeDesktopId,
          );
        const [catalog, listed] = await Promise.all([
          componentRuntime.catalog(),
          componentRuntime.list(),
        ]);
        const failures = validateDormantComponentLayoutProjections(
          projections,
          catalog,
          listed.instances,
        );
        let cleanupManager = latestWindowManager.current;
        const committed: Array<{
          projection: PendingComponentProjection;
          revision: number;
        }> = [];
        for (const failure of failures) {
          const cleanup = await commitPendingComponentProjectionRemoval(
            cleanupManager,
            failure.projection,
            onSaveLayout,
          );
          if (cleanup.disposition !== "committed") {
            if (cleanup.disposition === "deferred") {
              void recordYichenDiagnostic({
                code: "component.projection_restore_deferred",
                componentId: failure.projection.componentId,
                instanceId: failure.projection.instanceId,
                causeCode: "component.layout_save_failed",
              });
            }
            continue;
          }
          cleanupManager = cleanup.manager;
          committed.push({
            projection: failure.projection,
            revision: cleanup.revision,
          });
          void recordYichenDiagnostic({
            code: "component.projection_restore_failed",
            componentId: failure.projection.componentId,
            instanceId: failure.projection.instanceId,
            causeCode: `component.projection_restore.${failure.reason}`,
          });
        }
        return committed;
      })();
      dormantProjectionCleanupOperations.current.set(key, operation);
      const trackedOperation = operation;
      void operation
        .finally(() => {
          if (
            dormantProjectionCleanupOperations.current.get(key) ===
            trackedOperation
          ) {
            dormantProjectionCleanupOperations.current.delete(key);
          }
        })
        .catch(() => undefined);
    }
    void operation
      .then((committed) => {
        if (!active) return;
        for (const item of committed) {
          dispatchWindow({
            type: "window.pending_component_projection_remove_committed",
            desktopId: item.projection.desktopId,
            windowId: item.projection.windowId,
            revision: item.revision,
          });
        }
      })
      .catch(() => undefined);
    return () => {
      active = false;
    };
  }, [
    dispatchWindow,
    dormantPendingProjectionSignature,
    onSaveLayout,
    workspacePage.workspace_id,
  ]);

  function enqueueLifecycleOperation(
    operation: () => Promise<void>,
  ): Promise<void> {
    return windowLifecycleOperations.run(operation);
  }

  async function persistLifecycleProjection(
    manager: WindowManagerState,
  ): Promise<number> {
    if (manager.layoutMode === "editing") {
      throw new Error("window lifecycle cannot commit while layout is editing");
    }
    const revision = await onSaveLayout(
      manager,
      "视窗状态已更新，但布局尚未保存。请稍后重试。",
    );
    if (revision === null) {
      throw new Error("window lifecycle layout commit failed");
    }
    return revision;
  }

  async function rollbackLifecycleProjection(
    manager: WindowManagerState,
    expectedRevision: number,
  ): Promise<number | null> {
    const rollbackManager = { ...manager, layoutRevision: expectedRevision };
    for (let attempt = 0; attempt < 3; attempt += 1) {
      const revision = await onSaveLayout(
        rollbackManager,
        "视窗运行态切换失败，布局回滚也未完成。请稍后重试。",
      );
      if (revision !== null) return revision;
      if (attempt < 2) {
        await new Promise<void>((resolve) => {
          globalThis.setTimeout(resolve, 100 * 2 ** attempt);
        });
      }
    }
    return null;
  }

  async function compensateRestoredComponentBindings(
    result: ComponentLayoutRestoreResult,
  ): Promise<void> {
    const failed = await compensateComponentBindings(
      result.restored.map(({ binding }) => ({
        bindingId: binding.binding_id,
        expectedRevision: binding.revision,
      })),
      (bindingId, expectedRevision) =>
        componentRuntime.release(bindingId, expectedRevision),
    );
    if (failed.length > 0) {
      void recordYichenDiagnostic({
        code: "component.projection_restore_deferred",
        causeCode: "component.projection_restore.binding_compensation_failed",
      });
    }
  }

  async function restoreMaterializedComponentWindows(
    windows: ReadonlyArray<
      Extract<DesktopWindowRecord, { kind: "component_view" }>
    >,
    reason: ComponentProjectionTransitionReason,
  ): Promise<ComponentLayoutRestoreResult | null> {
    if (windows.length === 0) return null;
    const result = await restoreProjectionSet(
      windows.map(componentProjectionFromWindow),
      true,
      reason,
    );
    if (result.permanent.length > 0 || result.deferred.length > 0) {
      await compensateRestoredComponentBindings(result);
      throw new Error("component materialized projection restore failed");
    }
    for (const restored of result.restored) {
      const source = windows.find(
        (window) =>
          window.desktopId === restored.projection.desktopId &&
          window.id === restored.projection.windowId,
      );
      if (source === undefined) {
        await componentBindingCompensations.release(
          {
            bindingId: restored.binding.binding_id,
            expectedRevision: restored.binding.revision,
          },
          (bindingId, expectedRevision) =>
            componentRuntime.release(bindingId, expectedRevision),
        );
        throw new Error("component materialized projection changed");
      }
    }
    return result;
  }

  function commitMaterializedComponentWindows(
    windows: ReadonlyArray<
      Extract<DesktopWindowRecord, { kind: "component_view" }>
    >,
    result: ComponentLayoutRestoreResult | null,
  ): void {
    if (result === null) return;
    for (const restored of result.restored) {
      const source = windows.find(
        (window) =>
          window.desktopId === restored.projection.desktopId &&
          window.id === restored.projection.windowId,
      );
      if (source === undefined) continue;
      const action: WindowAction = {
        type: "window.component_projection_materialized",
        desktopId: source.desktopId,
        binding: restored.binding,
        businessObjectRef: source.businessObjectRef,
      };
      latestWindowManager.current = windowReducer(
        latestWindowManager.current,
        action,
      );
      dispatchWindow(action);
    }
  }

  function commitRestoredPendingComponentProjections(
    result: ComponentLayoutRestoreResult,
  ): void {
    for (const restored of result.restored) {
      const action: WindowAction = {
        type: "window.component_projection_materialized",
        desktopId: restored.projection.desktopId,
        binding: restored.binding,
      };
      latestWindowManager.current = windowReducer(
        latestWindowManager.current,
        action,
      );
      dispatchWindow(action);
    }
  }

  function commitProjectionSaveRevision(revision: number): void {
    const action: WindowAction = {
      type: "layout.projection_save_succeeded",
      revision,
    };
    latestWindowManager.current = windowReducer(
      latestWindowManager.current,
      action,
    );
    dispatchWindow(action);
  }

  async function freezeComponentLeaseTargets(
    transitions: ReadonlyArray<RuntimeLeaseTransition>,
    reason: "desktop_switch" | "projection_close",
  ): Promise<void> {
    const componentTransitions = transitions.filter(
      (transition) => transition.target.kind === "component",
    );
    if (componentTransitions.length === 0) return;
    const listed = await componentRuntime.list();
    await Promise.all(
      componentTransitions.map(async ({ target }) => {
        const instance = listed.instances.find(
          (candidate) => candidate.instance_id === target.instanceId,
        );
        if (instance === undefined || instance.state !== "active") return;
        try {
          await runComponentProjectionTransition(
            target.definitionId,
            target.instanceId,
            () =>
              componentRuntime.control(
                target.instanceId,
                instance.revision,
                "suspend",
              ),
            {
              executionDisposition: "suspend",
              resourceDisposition: "retain_instance",
              reason,
            },
          );
        } catch (error) {
          await runComponentProjectionTransition(
            target.definitionId,
            target.instanceId,
            async () => undefined,
            {
              executionDisposition: "continue",
              resourceDisposition: "transfer",
              reason: "instance_thaw",
            },
          ).catch(() => undefined);
          throw error;
        }
      }),
    );
  }

  function saveEditedLayout(): Promise<void> {
    return enqueueLifecycleOperation(async () => {
      const draft = latestWindowManager.current;
      if (draft.layoutMode !== "editing" || draft.editBaseline === null) return;
      const baseline: WindowManagerState = {
        ...draft,
        ...draft.editBaseline,
        layoutMode: "locked",
        editBaseline: null,
      };
      const plan = planRuntimeLeaseTransition(
        runtimeLeaseSnapshot(baseline),
        runtimeLeaseSnapshot(draft),
      );
      const releasedComponentWindows = baseline.windows.filter(
        (
          window,
        ): window is Extract<DesktopWindowRecord, { kind: "component_view" }> =>
          window.desktopId === baseline.activeDesktopId &&
          windowPresentation(window) !== "closed" &&
          plan.released.some(({ target }) =>
            componentWindowMatchesTarget(window, target),
          ),
      );
      const revision = await onSaveLayout(
        draft,
        "布局保存失败，请重新载入后再试",
        { deferEditingCommit: true },
      );
      if (revision === null) return;
      let componentReleaseStarted = false;
      try {
        componentReleaseStarted = plan.released.some(
          ({ target }) => target.kind === "component",
        );
        await freezeComponentLeaseTargets(plan.released, "projection_close");
        for (const { target } of plan.released) {
          if (target.kind === "browser") {
            await browserRuntime.unloadSurface(target.instanceId);
          }
        }
        const action: WindowAction = {
          type: "layout.save_succeeded",
          revision,
        };
        latestWindowManager.current = windowReducer(draft, action);
        dispatchWindow(action);
      } catch (error) {
        const rollbackRevision = await rollbackLifecycleProjection(
          baseline,
          revision,
        );
        if (rollbackRevision !== null) {
          const cancelAction: WindowAction = { type: "layout.edit_cancelled" };
          latestWindowManager.current = windowReducer(
            latestWindowManager.current,
            cancelAction,
          );
          dispatchWindow(cancelAction);
          commitProjectionSaveRevision(rollbackRevision);
          if (componentReleaseStarted) {
            const restored = await restoreMaterializedComponentWindows(
              releasedComponentWindows,
              "instance_thaw",
            ).catch(() => null);
            commitMaterializedComponentWindows(
              releasedComponentWindows,
              restored,
            );
          }
        } else {
          void recordYichenDiagnostic({
            code: "component.projection_restore_deferred",
            causeCode: "component.projection_restore.layout_rollback_failed",
          });
        }
        if (!(error instanceof ComponentProjectionHandoffError)) {
          void recordYichenDiagnostic({
            code: "component.projection_restore_deferred",
            causeCode: "component.projection_restore.lifecycle_failed",
          });
        }
        publishNotification({
          source: "桌面视窗",
          message: "视窗未能安全关闭，布局保存已撤销",
          level: "error",
        });
      }
    });
  }

  function requestWindowPresentation(
    windowId: string,
    presentation: WindowPresentation,
  ): Promise<void> {
    return enqueueLifecycleOperation(async () => {
      const manager = latestWindowManager.current;
      const target = manager.windows.find(
        (window) =>
          window.desktopId === manager.activeDesktopId &&
          window.id === windowId,
      );
      if (target === undefined) return;
      if (isLocalFilesWindow(target) && latestFileWindowSessions.current !== fileWindowSessions) return;
      if (presentation !== "desktop" && target.kind === "fixed_module" && target.contextRef === "system.notebook" && target.moduleInstance !== undefined) {
        try { await prepareNotebookProjectionHandoff(target.moduleInstance.instanceId); }
        catch {
          publishNotification({ source: "笔记本", message: "当前输入尚未完成，视窗已保留。", level: "warning" });
          return;
        }
      }
      if (
        presentation === "closed" &&
        target.kind === "fixed_module" &&
        (target.contextRef === "system.pixel_room" ||
          target.contextRef === "server.pixel_room")
      ) {
        const guard = pixelRoomCloseGuards.current.get(
          `${target.desktopId}:${target.id}`,
        );
        try {
          if (guard !== undefined && !(await guard())) return;
        } catch {
          publishNotification({
            source: "像素房间",
            message: "房间修改尚未确认，暂未关闭视窗。",
            level: "warning",
          });
          return;
        }
      }
      if (manager.layoutMode === "editing") {
        if (presentation === "closed") {
          if (isLocalFilesWindow(target) && fileWindowSessions !== null) {
            try {
              const acknowledgement = await fileWindowSessions.closeWindow(windowId);
              if (latestFileWindowSessions.current !== fileWindowSessions) return;
              if (acknowledgement !== undefined && acknowledgement.pending && !acknowledgement.closed) {
                publishNotification({ source: "文件", message: "窗口已在本机关闭，服务器资源将在连接恢复后释放。", level: "info" });
              }
            }
            catch {
              publishNotification({ source: "文件", message: "关闭文件窗口未完成，窗口已保留，可重试关闭。", level: "error" });
              return;
            }
          }
          const action: WindowAction = {
            type: "window.presentation_changed",
            windowId,
            presentation,
          };
          const next = windowReducer(manager, action);
          if (next !== manager) {
            latestWindowManager.current = next;
            dispatchWindow(action);
            setPreviewedMinimizedWindowId((current) =>
              current === windowId ? null : current,
            );
          }
          return;
        }
        publishNotification({
          source: "桌面视窗",
          message: "请先保存或取消桌面布局编辑",
          level: "warning",
        });
        return;
      }
      if (isWindowPresentationBlockedByLock(target, presentation)) {
        publishNotification({
          source: "桌面视窗",
          message: "请先解锁",
          level: "warning",
        });
        return;
      }
      const action: WindowAction = {
        type: "window.presentation_changed",
        windowId,
        presentation,
      };
      const next = windowReducer(manager, action);
      if (next === manager) return;
      const targetLease = runtimeLeaseTargetForWindow(target);
      if (target.kind === "component_view" && targetLease === null) {
        publishNotification({
          source: "桌面视窗",
          message: "组件尚未进入统一生命周期注册表，无法安全切换视窗状态",
          level: "error",
        });
        return;
      }
      const plan = planRuntimeLeaseTransition(
        runtimeLeaseSnapshot(manager),
        runtimeLeaseSnapshot(next),
      );
      const acquiredComponentWindows = next.windows.filter(
        (
          window,
        ): window is Extract<DesktopWindowRecord, { kind: "component_view" }> =>
          window.desktopId === next.activeDesktopId &&
          windowPresentation(window) !== "closed" &&
          plan.acquired.some(({ target: acquired }) =>
            componentWindowMatchesTarget(window, acquired),
          ),
      );
      const releasedComponentWindows = manager.windows.filter(
        (
          window,
        ): window is Extract<DesktopWindowRecord, { kind: "component_view" }> =>
          window.desktopId === manager.activeDesktopId &&
          windowPresentation(window) !== "closed" &&
          plan.released.some(({ target: released }) =>
            componentWindowMatchesTarget(window, released),
          ),
      );
      let layoutCommittedRevision: number | null = null;
      let restoredComponents: ComponentLayoutRestoreResult | null = null;
      let acquireTransitionStarted = false;
      let releaseTransitionStarted = false;
      try {
        const revision = await persistLifecycleProjection(next);
        layoutCommittedRevision = revision;
        acquireTransitionStarted = plan.acquired.some(
          ({ target: acquired }) => acquired.kind === "component",
        );
        restoredComponents = await restoreMaterializedComponentWindows(
          acquiredComponentWindows,
          "instance_thaw",
        );
        releaseTransitionStarted = plan.released.some(
          ({ target: released }) => released.kind === "component",
        );
        await freezeComponentLeaseTargets(plan.released, "projection_close");
        if (
          presentation === "closed" &&
          target.kind === "browser" &&
          targetLease !== null &&
          plan.released.some(({ target: released }) =>
            sameRuntimeLeaseTarget(released, targetLease),
          )
        ) {
          await browserRuntime.unloadSurface(target.contextRef);
        }
        if (presentation === "closed" && isLocalFilesWindow(target) && fileWindowSessions !== null) {
          const acknowledgement = await fileWindowSessions.closeWindow(windowId);
          if (latestFileWindowSessions.current !== fileWindowSessions) return;
          if (acknowledgement !== undefined && acknowledgement.pending && !acknowledgement.closed) {
            publishNotification({ source: "文件", message: "窗口已在本机关闭，服务器资源将在连接恢复后释放。", level: "info" });
          }
        }
        commitMaterializedComponentWindows(
          acquiredComponentWindows,
          restoredComponents,
        );
        latestWindowManager.current = windowReducer(
          latestWindowManager.current,
          action,
        );
        dispatchWindow(action);
        commitProjectionSaveRevision(revision);
        setPreviewedMinimizedWindowId((current) =>
          current === windowId ? null : current,
        );
      } catch (error) {
        if (restoredComponents !== null) {
          await compensateRestoredComponentBindings(restoredComponents).catch(
            () => undefined,
          );
        }
        if (acquireTransitionStarted) {
          await compensateAndVerifyComponentRefreeze(plan.acquired, {
            refreeze: (transitions) =>
              freezeComponentLeaseTargets(transitions, "projection_close"),
          });
        }
        if (releaseTransitionStarted) {
          const restoredPrevious = await restoreMaterializedComponentWindows(
            releasedComponentWindows,
            "instance_thaw",
          ).catch(() => null);
          commitMaterializedComponentWindows(
            releasedComponentWindows,
            restoredPrevious,
          );
        }
        if (layoutCommittedRevision !== null) {
          const rollbackRevision = await rollbackLifecycleProjection(
            manager,
            layoutCommittedRevision,
          );
          if (rollbackRevision !== null) {
            commitProjectionSaveRevision(rollbackRevision);
          } else {
            void recordYichenDiagnostic({
              code: "component.projection_restore_deferred",
              causeCode: "component.projection_restore.layout_rollback_failed",
            });
          }
        }
        if (!(error instanceof ComponentProjectionHandoffError)) {
          void recordYichenDiagnostic({
            code: "component.projection_restore_deferred",
            causeCode: "component.projection_restore.lifecycle_failed",
          });
        }
        publishNotification({
          source: "桌面视窗",
          message:
            presentation === "closed"
              ? "视窗未能安全关闭，请稍后重试"
              : "视窗状态切换失败，请稍后重试",
          level: "error",
        });
      }
    });
  }

  async function switchLogicalDesktop(desktopId: string): Promise<void> {
    const requested = latestWindowManager.current;
    if (
      desktopSwitchInFlight.current ||
      requested.layoutMode === "editing" ||
      desktopId === requested.activeDesktopId ||
      !requested.desktops.some((desktop) => desktop.desktopId === desktopId)
    ) {
      return;
    }
    desktopSwitchInFlight.current = true;
    await enqueueLifecycleOperation(async () => {
      const manager = latestWindowManager.current;
      let layoutCommittedRevision: number | null = null;
      let restoredComponents: ComponentLayoutRestoreResult | null = null;
      let restoredPending: ComponentLayoutRestoreResult | null = null;
      let targetWindows: ReadonlyArray<
        Extract<DesktopWindowRecord, { kind: "component_view" }>
      > = [];
      let releasedWindows: ReadonlyArray<
        Extract<DesktopWindowRecord, { kind: "component_view" }>
      > = [];
      let compensationAcquiredTransitions: ReadonlyArray<RuntimeLeaseTransition> =
        [];
      let acquireTransitionStarted = false;
      let releaseTransitionStarted = false;
      try {
        if (
          manager.layoutMode === "editing" ||
          desktopId === manager.activeDesktopId ||
          !manager.desktops.some((desktop) => desktop.desktopId === desktopId)
        ) {
          return;
        }
        const action: WindowAction = { type: "desktop.switched", desktopId };
        const notebookInstances = new Set(manager.windows.flatMap(window =>
          window.desktopId === manager.activeDesktopId && window.kind === "fixed_module" && window.contextRef === "system.notebook" &&
          windowPresentation(window) === "desktop" && window.moduleInstance !== undefined ? [window.moduleInstance.instanceId] : []));
        for (const instanceId of notebookInstances) await prepareNotebookProjectionHandoff(instanceId);
        const next = windowReducer(manager, action);
        const plan = planRuntimeLeaseTransition(
          runtimeLeaseSnapshot(manager),
          runtimeLeaseSnapshot(next),
        );
        compensationAcquiredTransitions = plan.acquired;
        targetWindows = next.windows.filter(
          (
            window,
          ): window is Extract<
            DesktopWindowRecord,
            { kind: "component_view" }
          > =>
            window.desktopId === desktopId &&
            window.kind === "component_view" &&
            windowPresentation(window) !== "closed",
        );
        releasedWindows = manager.windows.filter(
          (
            window,
          ): window is Extract<
            DesktopWindowRecord,
            { kind: "component_view" }
          > =>
            window.desktopId === manager.activeDesktopId &&
            windowPresentation(window) !== "closed" &&
            plan.released.some(({ target: released }) =>
              componentWindowMatchesTarget(window, released),
            ),
        );
        const revision = await persistLifecycleProjection(next);
        layoutCommittedRevision = revision;
        acquireTransitionStarted = plan.acquired.some(
          ({ target: acquired }) => acquired.kind === "component",
        );
        restoredComponents = await restoreMaterializedComponentWindows(
          targetWindows,
          "instance_thaw",
        );
        const targetPending = pendingComponentProjections(manager, desktopId);
        const pendingAcquiredTransitions = targetPending
          .filter((projection) => {
            const target: RuntimeLeaseTarget = {
              kind: "component",
              definitionId: projection.componentId,
              instanceId: projection.instanceId,
            };
            return ![...plan.acquired, ...plan.retained].some((transition) =>
              sameRuntimeLeaseTarget(transition.target, target),
            );
          })
          .filter(
            (projection, index, projections) =>
              projections.findIndex(
                (candidate) =>
                  candidate.componentId === projection.componentId &&
                  candidate.instanceId === projection.instanceId,
              ) === index,
          )
          .map(
            (projection): RuntimeLeaseTransition => ({
              target: {
                kind: "component",
                definitionId: projection.componentId,
                instanceId: projection.instanceId,
              },
              previousSourceIds: [],
              nextSourceIds: [
                `projection:${projection.desktopId}:${projection.windowId}`,
              ],
            }),
          );
        compensationAcquiredTransitions = [
          ...plan.acquired,
          ...pendingAcquiredTransitions,
        ];
        acquireTransitionStarted = compensationAcquiredTransitions.some(
          ({ target: acquired }) => acquired.kind === "component",
        );
        restoredPending = await restoreProjectionSet(
          targetPending,
          true,
          "instance_thaw",
        );
        if (
          restoredPending.permanent.length > 0 ||
          restoredPending.deferred.length > 0
        ) {
          await compensateRestoredComponentBindings(restoredPending);
          restoredPending = null;
          throw new Error("target desktop projection restore failed");
        }
        releaseTransitionStarted = plan.released.some(
          ({ target: released }) => released.kind === "component",
        );
        await freezeComponentLeaseTargets(plan.released, "desktop_switch");
        commitMaterializedComponentWindows(targetWindows, restoredComponents);
        commitRestoredPendingComponentProjections(restoredPending);
        latestWindowManager.current = windowReducer(
          latestWindowManager.current,
          action,
        );
        dispatchWindow(action);
        commitProjectionSaveRevision(revision);
        setPreviewedMinimizedWindowId(null);
      } catch (error) {
        if (restoredComponents !== null) {
          await compensateRestoredComponentBindings(restoredComponents).catch(
            () => undefined,
          );
        }
        if (restoredPending !== null) {
          await compensateRestoredComponentBindings(restoredPending).catch(
            () => undefined,
          );
        }
        if (acquireTransitionStarted) {
          await compensateAndVerifyComponentRefreeze(
            compensationAcquiredTransitions,
            {
              refreeze: (transitions) =>
                freezeComponentLeaseTargets(transitions, "desktop_switch"),
            },
          );
        }
        if (releaseTransitionStarted) {
          const restoredPrevious = await restoreMaterializedComponentWindows(
            releasedWindows,
            "instance_thaw",
          ).catch(() => null);
          commitMaterializedComponentWindows(releasedWindows, restoredPrevious);
        }
        if (layoutCommittedRevision !== null) {
          const rollbackRevision = await rollbackLifecycleProjection(
            manager,
            layoutCommittedRevision,
          );
          if (rollbackRevision !== null) {
            commitProjectionSaveRevision(rollbackRevision);
          } else {
            void recordYichenDiagnostic({
              code: "component.projection_restore_deferred",
              causeCode: "component.projection_restore.layout_rollback_failed",
            });
          }
        }
        if (!(error instanceof ComponentProjectionHandoffError)) {
          void recordYichenDiagnostic({
            code: "component.projection_restore_deferred",
            causeCode: "component.projection_restore.desktop_switch_failed",
          });
        }
        publishNotification({
          source: "桌面切换",
          message: "目标桌面未能安全恢复，仍保留在当前桌面",
          level: "error",
        });
      } finally {
        desktopSwitchInFlight.current = false;
      }
    });
  }

  useEffect(() => {
    const previous = previousContextualAiKey.current;
    if (contextualAiKey !== null && contextualAiKey !== previous) {
      aiConversation.dispatch({ type: "ai.open" });
    } else if (contextualAiKey === null && previous !== null) {
      aiConversation.dispatch({ type: "ai.close" });
    }
    previousContextualAiKey.current = contextualAiKey;
  }, [aiConversation.dispatch, contextualAiKey]);

  useEffect(() => {
    setUiScaleDraft(windowManager.uiScale);
  }, [windowManager.uiScale]);

  function commitUiScaleDraft() {
    if (uiScaleDraft === windowManager.uiScale) return;
    dispatchWindow({
      type: "layout.ui_scale_changed",
      scale: uiScaleDraft,
    });
  }

  useEffect(() => {
    let active = true;
    void (async () => {
      try {
        const applied = await desktopWindowRuntime.applyLayout(
          {
            editing: windowManager.layoutMode === "editing",
            uiScale: windowManager.uiScale,
            hostWindowSize: windowManager.hostWindowSize,
          },
          () => active,
        );
        if (!active || !applied) return;
        if (!windowManager.hostRestorePending) {
          if (windowManager.layoutMode === "editing") {
            const size = await desktopWindowRuntime.logicalSize();
            if (active && size !== null) {
              dispatchWindow({ type: "window.host_resized", size });
            }
          }
          return;
        }
        const viewport = await waitForStableLayoutViewport(
          windowManager.hostWindowSize,
          () => active,
        );
        if (!active || viewport === null) return;
        dispatchWindow({
          type: "layout.host_restore_completed",
          revision: windowManager.layoutRevision,
          layoutEpoch: windowManager.layoutEpoch,
          viewport,
        });
      } catch {
        if (!active) return;
        if (windowManager.hostRestorePending) {
          dispatchWindow({
            type: "layout.host_restore_aborted",
            revision: windowManager.layoutRevision,
            layoutEpoch: windowManager.layoutEpoch,
          });
        }
        publishNotification({
          source: "桌面布局",
          message: "宿主窗口布局参数未能应用",
          level: "warning",
        });
      }
    })();
    return () => {
      active = false;
    };
  }, [
    dispatchWindow,
    windowManager.hostRestorePending,
    windowManager.hostWindowSize,
    windowManager.layoutEpoch,
    windowManager.layoutMode,
    windowManager.layoutRevision,
    windowManager.uiScale,
  ]);

  useEffect(() => {
    let active = true;
    let stop: (() => void) | null = null;
    void desktopWindowRuntime
      .listenLogicalResize((size) => {
        if (active) dispatchWindow({ type: "window.host_resized", size });
      })
      .then((unlisten) => {
        if (active) stop = unlisten;
        else unlisten();
      })
      .catch(() => undefined);
    return () => {
      active = false;
      stop?.();
    };
  }, [dispatchWindow]);

  function showContextMenu(
    event: ReactMouseEvent<HTMLElement>,
    label: string,
    commands: ReadonlyArray<ContextMenuCommand>,
  ) {
    event.preventDefault();
    event.stopPropagation();
    const viewport = event.currentTarget.ownerDocument.documentElement;
    const estimatedHeight = commands.length * 34 + 12;
    setBrowserMenu(null);
    setComponentMenu(null);
    setContextMenu({
      x: Math.max(8, Math.min(event.clientX, viewport.clientWidth - 232)),
      y: Math.max(
        8,
        Math.min(event.clientY, viewport.clientHeight - estimatedHeight),
      ),
      label,
      commands,
    });
  }

  function showFixedModuleContextMenu(
    event: ReactMouseEvent<HTMLElement>,
    moduleId: string,
    label: string,
  ) {
    if (moduleId === "system.local_file_manager" || moduleId === "server.local_files") {
      showContextMenu(event, `${label}菜单`, [
        { commandId: "module.local_files.select", label: "打开文件栏", run: () => onSelectTool("local_files") },
        { commandId: "module.local_files.window", label: "新窗口", run: () => openLocalFilesWindow() },
      ]);
      return;
    }
    if (moduleId === "system.pixel_room" || moduleId === "server.pixel_room") {
      if (event.type === "click") {
        event.preventDefault();
        event.stopPropagation();
        openPixelRoomWindow();
        return;
      }
      showContextMenu(event, `${label}菜单`, [
        {
          commandId: "module.system.pixel_room.open",
          label: "打开像素房间视窗",
          run: openPixelRoomWindow,
        },
      ]);
      return;
    }
    if (moduleId === "server.conversation") {
      showContextMenu(event, `${label}菜单`, [
        {
          commandId: "module.server.conversation.open",
          label: "打开对话视窗",
          run: openAiConversationWindow,
        },
      ]);
      return;
    }
    if (workspacePage.kind !== "local_personal") {
      if (moduleId === "server.forum") {
        showContextMenu(event, `${label}菜单`, [
          {
            commandId: "module.server.forum.sidebar",
            label: "切换到论坛栏",
            run: () => onSelectTool("forum"),
          },
          {
            commandId: "module.server.forum.window",
            label: "打开论坛视窗",
            run: openForumWindow,
          },
          {
            commandId: "module.server.forum.full_page",
            label: "打开论坛完整页面",
            run: () => {
              setForumInitialSelection(null);
              onOpenSubpage("forum");
            },
          },
        ]);
        return;
      }
      showContextMenu(event, `${label}菜单`, [
        {
          commandId: `module.${moduleId}.remote-unavailable`,
          label: "远端模组运行适配器尚未连接",
          disabled: true,
          run: () => {},
        },
      ]);
      return;
    }
    if (moduleId === "system.browser") {
      showBrowserModuleMenu(event);
      return;
    }
    if (moduleId === "system.notebook") {
      if (event.type === "click") {
        event.preventDefault();
        event.stopPropagation();
        void openNotebookLibrary();
      } else {
        showContextMenu(event, `${label}菜单`, [{ commandId: "module.system.notebook.library", label: "打开笔记本", run: () => void openNotebookLibrary() }]);
      }
      return;
    }
    if (moduleId === "system.multimedia") {
      const open = (createNew = false, instanceId?: string) => {
        void openDesktopMultimedia(createNew, instanceId).catch(() => publishNotification({
          source: "多媒体", message: "多媒体未能打开，请检查实例数量及本机歌单存储。", level: "error",
        }));
      };
      if (event.type === "click") {
        event.preventDefault();
        event.stopPropagation();
        open();
      } else {
        const instances = getDesktopMultimediaRuntime().module.snapshot().instances;
        showContextMenu(event, `${label}菜单`, [
          { commandId: "module.multimedia.open", label: "打开多媒体", run: () => open() },
          { commandId: "module.multimedia.create", label: "新建实例", disabled: instances.length >= 5, run: () => open(true) },
          ...instances.map(instance => ({ commandId: `module.multimedia.open.${instance.id}`,
            label: instance.current?.title || instance.name, run: () => open(false, instance.id) })),
          ...instances.map(instance => ({ commandId: `module.multimedia.end.${instance.id}`,
            label: `结束 ${instance.name}`, run: () => setMultimediaEnd({ instanceId: instance.id,
              title: instance.current?.title || instance.name, scope: getMultimediaRuntimeScopeVersion(), busy: false, error: null }) })),
        ]);
      }
      return;
    }
    if (moduleId === "system.ai_floating") {
      showContextMenu(event, `${label}菜单`, [
        {
          commandId: "module.ai.open",
          label: "打开对话视窗",
          run: openAiConversationWindow,
        },
        {
          commandId: "module.ai.appearance",
          label: "设置北辰对话外观",
          disabled: auth.person_id === null || auth.person_id === undefined,
          run: () => setAiAppearanceOpen(true),
        },
      ]);
      return;
    }
    const target = toolForModuleId(moduleId);
    const commands: ContextMenuCommand[] = [];
    if (target !== null) {
      commands.push({
        commandId: `module.${moduleId}.select`,
        label: `切换到${surfaceLabel(target)}栏`,
        run: () => onSelectTool(target),
      });
      if (isFullPageTarget(target)) {
        commands.push({
          commandId: `module.${moduleId}.full_page`,
          label: `打开${surfaceLabel(target)}完整页面`,
          run: () => {
            if (target === "resource_manager") {
              setResourceManagerLaunch((current) => ({
                requestId: current.requestId + 1,
                page: "overview",
                indexTarget: null,
              }));
            }
            onOpenSubpage(target);
          },
        });
      }
    }
    if (commands.length === 0) {
      commands.push({
        commandId: `module.${moduleId}.unavailable`,
        label: "当前模组没有可用视图",
        disabled: true,
        run: () => {},
      });
    }
    showContextMenu(event, `${label}菜单`, commands);
  }

  function showBrowserModuleMenu(event: ReactMouseEvent<HTMLElement>) {
    event.preventDefault();
    event.stopPropagation();
    const viewport = event.currentTarget.ownerDocument.documentElement;
    setContextMenu(null);
    setComponentMenu(null);
    setBrowserMenu({
      x: Math.max(8, Math.min(event.clientX, viewport.clientWidth - 348)),
      y: Math.max(8, Math.min(event.clientY, viewport.clientHeight - 420)),
    });
  }

  function showToolContextMenu(
    event: ReactMouseEvent<HTMLButtonElement>,
    target: SystemToolTarget,
  ) {
    const targetAvailable = target !== "forum" || forumAvailable;
    const commands: ContextMenuCommand[] = [
      {
        commandId: `tool.${target}.select`,
        label:
          target === "ai"
            ? "打开 AI 标准桌面视窗"
            : `打开${surfaceLabel(target)}栏`,
        run: () =>
          target === "ai" ? openAiConversationWindow() : onSelectTool(target),
      },
    ];
    if (isFullPageTarget(target) && targetAvailable) {
      commands.push({
        commandId: `tool.${target}.full_page`,
        label: `打开${surfaceLabel(target)}完整页面`,
        run: () => {
          if (target === "resource_manager") {
            setResourceManagerLaunch((current) => ({
              requestId: current.requestId + 1,
              page: "overview",
              indexTarget: null,
            }));
          }
          onOpenSubpage(target);
        },
      });
    }
    if (target === "forum" && targetAvailable) {
      commands.push({
        commandId: "tool.forum.window",
        label: "打开论坛视窗",
        run: openForumWindow,
      });
    }
    if (target === "local_files" && localFilesSourceAvailable(workspacePage)) {
      commands.push({ commandId: "tool.local_files.window", label: "新窗口", run: () => openLocalFilesWindow() });
    }
    showContextMenu(event, `${surfaceLabel(target)}菜单`, commands);
  }

  async function runCatalogCommand(
    command: () => Promise<unknown>,
  ): Promise<void> {
    await command();
    await componentCatalog.refresh();
  }

  function openCatalogItem(
    item: ComponentCatalogItem,
    instanceId: string | null = null,
    createNew = false,
  ) {
    if (createNew) {
      openComponentCreatePrompt(item);
      return;
    }
    void runCatalogCommand(() =>
      onOpenCatalogComponent(item.componentId, instanceId, createNew),
    );
  }

  function openComponentCreatePrompt(item: ComponentCatalogItem) {
    const styles = componentWindowViewportStyles(item);
    const initialStyleId =
      styles.find(
        (style) => style.viewport_style_id === item.defaultViewportStyleId,
      )?.viewport_style_id ?? styles[0]?.viewport_style_id;
    if (initialStyleId === undefined) {
      publishNotification({
        source: "组件系统",
        message: "该组件没有可用于标准视窗的样式。",
        level: "error",
      });
      return;
    }
    setContextMenu(null);
    setBrowserMenu(null);
    setComponentMenu(null);
    setComponentInstancePrompt({
      mode: "create",
      componentId: item.componentId,
      instanceId: null,
      initialStyleId,
      busy: false,
      error: null,
    });
  }

  function openComponentEditPrompt(
    item: ComponentCatalogItem,
    instanceId: string,
  ) {
    if (latestWindowManager.current.layoutMode !== "editing") {
      notifyInstanceEditUnavailable();
      return;
    }
    const instance = item.instances.find(
      (candidate) => candidate.instance_id === instanceId,
    );
    if (instance === undefined) return;
    const currentProjection = latestWindowManager.current.windows.find(
      (window) =>
        window.kind === "component_view" &&
        window.desktopId === latestWindowManager.current.activeDesktopId &&
        window.instanceId === instanceId,
    );
    const styles = componentWindowViewportStyles(item);
    const initialStyleId =
      (currentProjection?.kind === "component_view"
        ? currentProjection.viewportStyleId
        : null) ??
      styles.find(
        (style) => style.viewport_style_id === item.defaultViewportStyleId,
      )?.viewport_style_id ??
      styles[0]?.viewport_style_id;
    if (initialStyleId === undefined) return;
    setComponentMenu(null);
    setComponentInstancePrompt({
      mode: "edit",
      componentId: item.componentId,
      instanceId,
      initialStyleId,
      busy: false,
      error: null,
    });
  }

  async function submitComponentInstancePrompt(
    draft: ComponentInstanceDialogDraft,
  ): Promise<void> {
    const prompt = componentInstancePrompt;
    if (prompt === null || prompt.busy) return;
    if (
      prompt.mode === "edit" &&
      latestWindowManager.current.layoutMode !== "editing"
    ) {
      setComponentInstancePrompt(null);
      notifyInstanceEditUnavailable();
      return;
    }
    const item = componentCatalog.state.items.find(
      (candidate) => candidate.componentId === prompt.componentId,
    );
    if (item === undefined) {
      setComponentInstancePrompt(null);
      return;
    }
    setComponentInstancePrompt({ ...prompt, busy: true, error: null });
    if (prompt.mode === "create") {
      const result = await onOpenCatalogComponent(
        item.componentId,
        null,
        true,
        draft.viewportStyleId,
      );
      if (result.status === "retained_unprojected") {
        await componentCatalog.refresh();
        setComponentInstancePrompt({
          ...prompt,
          mode: "edit",
          instanceId: result.instanceId,
          busy: false,
          error: "实例已创建，但视窗未能打开。已保留同一实例，请重试应用样式。",
        });
        return;
      }
      if (result.status === "failed") {
        setComponentInstancePrompt({
          ...prompt,
          busy: false,
          error: result.message ?? "实例未能创建，请检查系统通知后重试。",
        });
        return;
      }
      setComponentInstancePrompt(null);
      await componentCatalog.refresh();
      return;
    }

    const instance = item.instances.find(
      (candidate) => candidate.instance_id === prompt.instanceId,
    );
    if (instance === undefined || item.registration === null) {
      setComponentInstancePrompt({
        ...prompt,
        busy: false,
        error: "实例状态已经变化，请关闭后重新打开菜单。",
      });
      return;
    }
    try {
      let liveInstance = instance;
      const previousLabel = instance.instance_label?.trim() || null;
      if (draft.instanceLabel !== previousLabel) {
        const updated = await componentRuntime.updateMetadata(
          instance.instance_id,
          instance.revision,
          draft.instanceLabel,
        );
        liveInstance = updated.instance;
      }

      let manager = latestWindowManager.current;
      const title = draft.instanceLabel ?? item.displayName;
      const renameAction: WindowAction = {
        type: "window.component_instance_renamed",
        contextRef: instance.instance_id,
        label: title,
      };
      manager = windowReducer(manager, renameAction);
      dispatchWindow(renameAction);

      const currentProjection = manager.windows.find(
        (window) =>
          window.kind === "component_view" &&
          window.desktopId === manager.activeDesktopId &&
          window.instanceId === instance.instance_id,
      );
      const activateProjection = () =>
        componentRuntime.activate(
          liveInstance.instance_id,
          liveInstance.revision,
          item.defaultViewId,
          manager.activeDesktopId,
          draft.viewportStyleId,
        );
      const styleChanged =
        currentProjection?.kind !== "component_view" ||
        currentProjection.viewportStyleId !== draft.viewportStyleId;
      const binding = styleChanged
        ? await runComponentProjectionTransition(
            item.componentId,
            instance.instance_id,
            activateProjection,
            { preserveInstanceResources: true, reason: "style_change" },
          )
        : await activateProjection();
      const projectionAction: WindowAction =
        currentProjection?.kind === "component_view"
          ? {
              type: "window.component_rebound",
              windowId: currentProjection.id,
              binding,
            }
          : {
              type: "window.component_projection_materialized",
              desktopId: manager.activeDesktopId,
              binding,
            };
      manager = windowReducer(manager, projectionAction);
      dispatchWindow(projectionAction);
      setComponentInstancePrompt(null);
      await componentCatalog.refresh();
    } catch {
      setComponentInstancePrompt({
        ...prompt,
        busy: false,
        error: "实例修改未全部完成，请检查系统通知后重试。",
      });
      await componentCatalog.refresh();
    }
  }

  function notifyInstanceEditUnavailable() {
    setBrowserMenu(null);
    setComponentMenu(null);
    publishNotification({
      source: "桌面布局",
      message: INSTANCE_EDIT_REQUIRES_LAYOUT_MESSAGE,
      level: "warning",
      durationMs: 3_500,
    });
  }

  function showComponentContextMenu(
    event: ReactMouseEvent<HTMLButtonElement>,
    item: ComponentCatalogItem,
  ) {
    event.preventDefault();
    event.stopPropagation();
    const viewport = event.currentTarget.ownerDocument.documentElement;
    setContextMenu(null);
    setBrowserMenu(null);
    setComponentMenu({
      x: Math.max(8, Math.min(event.clientX, viewport.clientWidth - 420)),
      y: Math.max(8, Math.min(event.clientY, viewport.clientHeight - 460)),
      componentId: item.componentId,
    });
  }

  async function controlComponentFromMenu(
    instanceId: string,
    expectedRevision: number,
    action: ComponentInstanceControlAction,
  ) {
    if (componentMenuBusyId !== null) return;
    setComponentMenuBusyId(instanceId);
    try {
      await runCatalogCommand(() =>
        onControlCatalogComponent(instanceId, expectedRevision, action),
      );
    } finally {
      setComponentMenuBusyId(null);
    }
  }

  function cancelComponentDestroy() {
    setComponentDestroyConfirmation((current) =>
      current === null
        ? null
        : cancelComponentInstanceDestroyConfirmation(current),
    );
  }

  async function confirmComponentDestroy(
    binding: ConfirmationBinding,
  ): Promise<void> {
    const current = componentDestroyConfirmation;
    if (current === null || current.busy) return;
    let started: ComponentInstanceDestroyConfirmation;
    try {
      started = beginComponentInstanceDestroyConfirmation(current, binding);
    } catch {
      setComponentDestroyConfirmation(
        failComponentInstanceDestroyConfirmation(
          current,
          "确认信息已失效，请取消后重新打开实例菜单。",
        ),
      );
      return;
    }
    setComponentDestroyConfirmation(started);
    try {
      const personId = auth.person_id ?? null;
      const result = await executeComponentInstanceDestroyWithCleanup(
        started,
        binding,
        onControlCatalogComponent,
        async (instanceId) => {
          if (personId === null) return;
          await destroyInstanceVisualPreferences(
            personId,
            instanceVisualOwnerRef("component", instanceId),
          );
        },
      );
      if (!result.destroyed) {
        setComponentDestroyConfirmation(
          failComponentInstanceDestroyConfirmation(
            started,
            "实例销毁未完成。你可以重试，或取消后刷新实例状态。",
          ),
        );
        return;
      }
      setComponentDestroyConfirmation(null);
      if (result.appearanceCleanupFailed) {
        publishNotification({
          source: "组件系统",
          message: "实例已销毁，但实例外观缓存清理未完成",
          level: "warning",
        });
      }
      await componentCatalog.refresh().catch(() =>
        publishNotification({
          source: "组件系统",
          message: "实例已销毁，但实例列表刷新失败",
          level: "warning",
        }),
      );
    } catch {
      setComponentDestroyConfirmation(
        failComponentInstanceDestroyConfirmation(
          started,
          "实例销毁未完成。你可以重试，或取消后刷新实例状态。",
        ),
      );
    }
  }

  function showDesktopContextMenu(event: ReactMouseEvent<HTMLDivElement>) {
    const target = event.target as HTMLElement;
    if (target.closest(".desktop-window") !== null) return;
    const commands: ContextMenuCommand[] =
      windowManager.layoutMode === "locked"
        ? [
            {
              commandId: "desktop.layout.edit",
              label: "进入桌面布局编辑",
              disabled: !modeStatus.capability_policy.desktop_workspace,
              run: () => dispatchWindow({ type: "layout.edit_started" }),
            },
          ]
        : [
            {
              commandId: "desktop.layout.save",
              label: "保存桌面布局",
              disabled: layoutBusy,
              run: () => void saveEditedLayout(),
            },
            {
              commandId: "desktop.layout.cancel",
              label: "取消布局编辑",
              disabled: layoutBusy,
              run: () => dispatchWindow({ type: "layout.edit_cancelled" }),
            },
          ];
    showContextMenu(event, "桌面菜单", commands);
  }

  function showDesktopTabContextMenu(
    event: ReactMouseEvent<HTMLButtonElement>,
    desktop: WindowManagerState["desktops"][number],
  ) {
    showContextMenu(event, `${desktop.name}菜单`, [
      {
        commandId: `desktop.${desktop.desktopId}.rename`,
        label: "重命名桌面",
        disabled: windowManager.layoutMode === "editing" || layoutBusy,
        run: () => {
          setDesktopNameDraft(desktop.name);
          setDesktopPrompt({ mode: "rename", desktopId: desktop.desktopId });
        },
      },
      {
        commandId: `desktop.${desktop.desktopId}.delete`,
        label: "删除桌面",
        disabled:
          windowManager.layoutMode === "editing" ||
          layoutBusy ||
          windowManager.desktops.length <= 1,
        run: () =>
          setDesktopPrompt({ mode: "delete", desktopId: desktop.desktopId }),
      },
    ]);
  }

  async function commitDesktopMutation(
    mutation: DesktopMutationAction,
  ): Promise<boolean> {
    return windowLifecycleOperations.run(async () => {
      const current = latestWindowManager.current;
      if (mutation.type === "desktop.deleted" && current.windows.some(window =>
        window.desktopId === mutation.desktopId && isLocalFilesWindow(window) && windowPresentation(window) !== "closed")) {
        publishNotification({ source: "文件", message: "请先关闭该桌面的文件窗口，再删除桌面。", level: "warning" });
        return false;
      }
      const nextManager = windowReducer(current, mutation);
      if (nextManager === current) return false;
      if (nextManager.activeDesktopId !== current.activeDesktopId) {
        const plan = planRuntimeLeaseTransition(
          runtimeLeaseSnapshot(current),
          runtimeLeaseSnapshot(nextManager),
        );
        const targetHasComponents = nextManager.windows.some(
          (window) =>
            window.desktopId === nextManager.activeDesktopId &&
            window.kind === "component_view" &&
            windowPresentation(window) !== "closed",
        );
        if (targetHasComponents) {
          publishNotification({
            source: "桌面布局",
            message: "请先切换到目标桌面，再执行桌面变更",
            level: "error",
          });
          return false;
        }
        const releasedWindows = current.windows.filter(
          (
            window,
          ): window is Extract<
            DesktopWindowRecord,
            { kind: "component_view" }
          > =>
            window.desktopId === current.activeDesktopId &&
            windowPresentation(window) !== "closed" &&
            plan.released.some(({ target }) =>
              componentWindowMatchesTarget(window, target),
            ),
        );
        let layoutCommittedRevision: number | null = null;
        let releaseTransitionStarted = false;
        try {
          layoutCommittedRevision =
            await persistLifecycleProjection(nextManager);
          releaseTransitionStarted = plan.released.some(
            ({ target }) => target.kind === "component",
          );
          await freezeComponentLeaseTargets(plan.released, "desktop_switch");
          const action: WindowAction = {
            type: "desktop.commit_succeeded",
            mutation,
            revision: layoutCommittedRevision,
          };
          latestWindowManager.current = windowReducer(current, action);
          dispatchWindow(action);
          setPreviewedMinimizedWindowId(null);
          return true;
        } catch (error) {
          if (releaseTransitionStarted) {
            const restoredPrevious = await restoreMaterializedComponentWindows(
              releasedWindows,
              "instance_thaw",
            ).catch(() => null);
            commitMaterializedComponentWindows(
              releasedWindows,
              restoredPrevious,
            );
          }
          if (layoutCommittedRevision !== null) {
            const rollbackRevision = await rollbackLifecycleProjection(
              current,
              layoutCommittedRevision,
            );
            if (rollbackRevision !== null) {
              commitProjectionSaveRevision(rollbackRevision);
            } else {
              void recordYichenDiagnostic({
                code: "component.projection_restore_deferred",
                causeCode:
                  "component.projection_restore.layout_rollback_failed",
              });
            }
          }
          if (!(error instanceof ComponentProjectionHandoffError)) {
            void recordYichenDiagnostic({
              code: "component.projection_restore_deferred",
              causeCode: "component.projection_restore.desktop_create_failed",
            });
          }
          publishNotification({
            source: "桌面布局",
            message: "新桌面未能安全启用，当前布局保持不变",
            level: "error",
          });
          return false;
        }
      }
      const revision = await onSaveLayout(nextManager);
      if (revision === null) {
        publishNotification({
          source: "桌面布局",
          message: "桌面变更未保存，当前布局保持不变",
          level: "error",
        });
        return false;
      }
      const action: WindowAction = {
        type: "desktop.commit_succeeded",
        mutation,
        revision,
      };
      latestWindowManager.current = windowReducer(current, action);
      dispatchWindow(action);
      return true;
    });
  }

  async function confirmDesktopManagement() {
    if (desktopPrompt === null) return;
    let mutation: DesktopMutationAction;
    if (desktopPrompt.mode === "rename") {
      mutation = {
        type: "desktop.renamed",
        desktopId: desktopPrompt.desktopId,
        name: desktopNameDraft,
      };
    } else {
      const current = latestWindowManager.current;
      if (current.activeDesktopId === desktopPrompt.desktopId) {
        const index = current.desktops.findIndex(
          (desktop) => desktop.desktopId === desktopPrompt.desktopId,
        );
        const remaining = current.desktops.filter(
          (desktop) => desktop.desktopId !== desktopPrompt.desktopId,
        );
        const target = remaining[Math.min(index, remaining.length - 1)];
        if (target === undefined) return;
        await switchLogicalDesktop(target.desktopId);
        if (
          latestWindowManager.current.activeDesktopId ===
          desktopPrompt.desktopId
        ) {
          return;
        }
      }
      mutation = {
        type: "desktop.deleted",
        desktopId: desktopPrompt.desktopId,
      };
    }
    if (await commitDesktopMutation(mutation)) setDesktopPrompt(null);
  }

  function requestWindowOpen(
    window: Extract<WindowAction, { type: "window.open" }>["window"],
  ): void {
    void windowLifecycleOperations.run(async () => {
      const manager = latestWindowManager.current;
      const action: WindowAction = { type: "window.open", window };
      const next = windowReducer(manager, action);
      if (next === manager) return;
      latestWindowManager.current = next;
      dispatchWindow(action);
    });
  }

  async function openNotebookProjection(input: NotebookModuleProjectionInput): Promise<void> {
    if (input.moduleId !== "system.notebook" || workspacePage.kind !== "local_personal" ||
      auth.person_id == null || !systemToolAvailable("notebook", modeStatus.capability_policy) ||
      !workspacePage.fixed_modules.some(module => module.module_id === "system.notebook" && module.kind === "notebook" && module.availability === "available")) {
      throw new Error("notebook.projection_unavailable");
    }
    if (!fixedModuleInstanceProjectionSupported(input.moduleId, { instanceId: input.instanceId, binding: input.binding, presentation: input.presentation ?? "full" })) throw new Error("notebook.projection_binding_invalid");
    const scopeVersion = getNotebookRuntimeScopeVersion();
    const controller = getNotebookController(input.instanceId);
    const assertCurrentBinding = () => {
      const snapshot = controller.getSnapshot();
      if (scopeVersion !== getNotebookRuntimeScopeVersion() || snapshot.retired || !sameModuleInstanceBinding(snapshot.currentBinding, input.binding)) throw new Error("notebook.projection_binding_changed");
    };
    assertCurrentBinding();
    const expanded = latestWindowManager.current.windows.find(window => window.id === expandedWindowIdRef.current);
    const alreadyExpanded = expanded?.kind === "fixed_module" && expanded.contextRef === "system.notebook" && expanded.moduleInstance?.instanceId === input.instanceId;
    if (expandedWindowIdRef.current !== null && !alreadyExpanded) {
      await closeExpandedWindow();
      if (expandedWindowIdRef.current !== null) throw new Error("notebook.projection_handoff_deferred");
    }
    const existing = latestWindowManager.current.windows.find(window => window.kind === "fixed_module" &&
      window.contextRef === "system.notebook" && window.moduleInstance?.instanceId === input.instanceId);
    if (existing !== undefined && existing.desktopId !== latestWindowManager.current.activeDesktopId) {
      await switchLogicalDesktop(existing.desktopId);
      if (existing.desktopId !== latestWindowManager.current.activeDesktopId) throw new Error("notebook.projection_desktop_unavailable");
    }
    await windowLifecycleOperations.run(async () => {
      assertCurrentBinding();
      const manager = latestWindowManager.current;
      if ((createLayoutSnapshot(manager).desktops.find(desktop => desktop.desktop_id === manager.activeDesktopId)?.windows.length ?? 0) >= MAX_DESKTOP_LAYOUT_WINDOWS && existing === undefined) {
        throw new Error("notebook.projection_layout_capacity");
      }
      const presentation = input.presentation ?? "full";
      const style = fixedModuleWindowDefinition("system.notebook")?.instanceProjection?.styles.find(style => style.id === presentation);
      if (style === undefined) throw new Error("notebook.projection_style_unavailable");
      const action: WindowAction = { type: "window.open", window: {
        id: existing?.id ?? `fixed-module:notebook:${input.instanceId}`,
        kind: "fixed_module", contextRef: "system.notebook",
        moduleInstance: { instanceId: input.instanceId, binding: input.binding, presentation },
        title: input.title?.trim() || "笔记本", rect: { x: 100, y: 68, width: 880, height: 620 },
        minWidth: style.minWidth, minHeight: style.minHeight,
      } };
      latestWindowManager.current = windowReducer(manager, action);
      dispatchWindow(action);
    });
  }

  const notebookHostScope = `${auth.person_id ?? "unauthenticated"}:${auth.personal_workspace_id ?? "unavailable"}`;
  const notebookProjectionHostRef = useRef(openNotebookProjection);
  notebookProjectionHostRef.current = openNotebookProjection;
  useLayoutEffect(() => {
    resetNotebookRuntimeScope(notebookHostScope);
    return setNotebookProjectionHost(input => notebookProjectionHostRef.current(input));
  }, [notebookHostScope]);

  async function openMultimediaProjection(input: MultimediaProjectionInput): Promise<void> {
    if (workspacePage.kind !== "local_personal" || auth.person_id == null ||
      !systemToolAvailable("multimedia", modeStatus.capability_policy) ||
      !workspacePage.fixed_modules.some(module => module.module_id === "system.multimedia" && module.kind === "multimedia" && module.availability === "available")) {
      throw new Error("multimedia.projection_unavailable");
    }
    const scope = getMultimediaRuntimeScopeVersion();
    const assertOwner = () => {
      if (scope !== getMultimediaRuntimeScopeVersion() || !getDesktopMultimediaRuntime().module.snapshot().instances.some(instance => instance.id === input.instanceId)) {
        throw new Error("multimedia.owner_changed");
      }
    };
    assertOwner();
    const expanded = latestWindowManager.current.windows.find(window => window.id === expandedWindowIdRef.current);
    const alreadyExpanded = expanded?.kind === "fixed_module" && expanded.contextRef === "system.multimedia" && expanded.moduleInstance?.instanceId === input.instanceId;
    if (expandedWindowIdRef.current !== null && !alreadyExpanded) {
      await closeExpandedWindow();
      if (expandedWindowIdRef.current !== null) throw new Error("multimedia.projection_handoff_deferred");
    }
    const existing = latestWindowManager.current.windows.find(window => window.kind === "fixed_module" &&
      window.contextRef === "system.multimedia" && window.moduleInstance?.instanceId === input.instanceId);
    if (existing !== undefined && existing.desktopId !== latestWindowManager.current.activeDesktopId) {
      await switchLogicalDesktop(existing.desktopId);
      if (existing.desktopId !== latestWindowManager.current.activeDesktopId) throw new Error("multimedia.projection_desktop_unavailable");
    }
    await windowLifecycleOperations.run(async () => {
      assertOwner();
      const manager = latestWindowManager.current;
      if (existing === undefined && (createLayoutSnapshot(manager).desktops.find(desktop => desktop.desktop_id === manager.activeDesktopId)?.windows.length ?? 0) >= MAX_DESKTOP_LAYOUT_WINDOWS) {
        throw new Error("multimedia.projection_layout_capacity");
      }
      const presentation = input.presentation ?? "page";
      const style = fixedModuleWindowDefinition("system.multimedia")?.instanceProjection?.styles.find(style => style.id === presentation);
      if (!style) throw new Error("multimedia.projection_style_unavailable");
      const action: WindowAction = { type: "window.open", window: {
        id: existing?.id ?? `fixed-module:multimedia:${input.instanceId}`, kind: "fixed_module", contextRef: "system.multimedia",
        moduleInstance: { instanceId: input.instanceId, binding: { kind: "session" }, presentation },
        title: input.title?.trim() || "多媒体", rect: { x: 112, y: 72, width: 960, height: 680 },
        minWidth: style.minWidth, minHeight: style.minHeight,
      } };
      latestWindowManager.current = windowReducer(manager, action);
      dispatchWindow(action);
    });
  }
  const multimediaProjectionHostRef = useRef(openMultimediaProjection);
  multimediaProjectionHostRef.current = openMultimediaProjection;
  const multimediaLayoutIds = windowManager.windows.flatMap(window => window.kind === "fixed_module" &&
    window.contextRef === "system.multimedia" && window.moduleInstance ? [window.moduleInstance.instanceId] : []).join("|");
  useLayoutEffect(() => {
    configureMultimediaRuntimeOwner(auth.person_id ?? null, auth.personal_workspace_id ?? null,
      multimediaLayoutIds ? multimediaLayoutIds.split("|") : []);
    return setMultimediaProjectionHost(input => multimediaProjectionHostRef.current(input));
  }, [notebookHostScope, multimediaLayoutIds]);

  async function openNotebookLibrary(): Promise<void> {
    if (auth.person_id == null) return;
    const instanceId = `notebook.library:${auth.person_id}`;
    try {
      const controller = await restoreNotebookInstance({ instanceId, binding: { kind: "library" } });
      await prepareNotebookProjectionHandoff(instanceId);
      controller.showLibrary();
      await openNotebookProjection({ moduleId: "system.notebook", instanceId, binding: { kind: "library" } });
      const window = latestWindowManager.current.windows.find(window => window.kind === "fixed_module" && window.contextRef === "system.notebook" && window.moduleInstance?.instanceId === instanceId);
      if (window !== undefined) {
        const action: WindowAction = { type: "window.module_style_changed", windowId: window.id, presentation: "full" };
        latestWindowManager.current = windowReducer(latestWindowManager.current, action);
        dispatchWindow(action);
      }
    } catch {
      publishNotification({ source: "笔记本", message: "笔记本未能打开，原有内容已保留。", level: "error" });
    }
  }

  function openPersonalWorkspace() {
    const workspaceId = auth.personal_workspace_id;
    if (workspaceId === null || workspaceId === undefined) return;
    requestWindowOpen({
      id: `workspace-summary:${workspaceId}`,
      kind: "workspace_summary",
      contextRef: workspaceId,
      title:
        workspaces.entries.find((entry) => entry.workspace_id === workspaceId)
          ?.display_name ?? "本机个人工作区",
      rect: { x: 72, y: 56, width: 560, height: 340 },
      minWidth: 360,
      minHeight: 240,
    });
  }

  function openForumWindow() {
    if (!workspaceForumAvailable(forumWorkspacePage)) return;
    setForumInitialSelection(null);
    requestWindowOpen({
      id: `server-forum:${forumWorkspacePage.workspace_id}`,
      kind: "server_forum",
      contextRef: forumWorkspacePage.workspace_id,
      title: "服务器论坛",
      rect: { x: 96, y: 64, width: 820, height: 580 },
      minWidth: 480,
      minHeight: 360,
    });
  }

  function openPixelRoomWindow() {
    requestWindowOpen({
      id: "fixed-module:system.pixel_room",
      kind: "fixed_module",
      contextRef: "system.pixel_room",
      title: "像素房间",
      rect: { x: 96, y: 64, width: 640, height: 440 },
      minWidth: 360,
      minHeight: 260,
    });
  }
  function openLocalFilesWindow(shortcutId?: string) {
    if (!fileWindowSourceAvailable || fileWindowSessions === null || shortcutId !== undefined &&
      !fileWindowSessions.shortcutSnapshot().shortcuts.some(shortcut => shortcut.shortcut_id === shortcutId)) return;
    void windowLifecycleOperations.run(async () => {
      if (latestFileWindowSessions.current !== fileWindowSessions) return;
      const manager = latestWindowManager.current;
      const limit = workspacePage.kind === "local_personal" ? 5 : 3;
      if (manager.windows.filter(window => isLocalFilesWindow(window) && windowPresentation(window) !== "closed").length >= limit) {
        publishNotification({ source: "文件", message: workspacePage.kind === "local_personal" ?
          "本机最多打开 5 个文件窗口，请先关闭一个。" : "同一服务器成员最多打开 3 个文件窗口，请先关闭一个。", level: "warning" });
        return;
      }
      if (
        !hasLocalFilesWindowLayoutCapacity(
          manager,
          workspacePage.kind === "local_personal",
        )
      ) {
        publishNotification({
          source: "文件",
          message: `当前桌面的布局记录已达 ${MAX_DESKTOP_LAYOUT_WINDOWS} 条，无法新建文件窗口。关闭窗口仍保留布局记录，不会腾出名额。`,
          level: "warning",
        });
        return;
      }
      const id = `fixed-module:local-files:${globalThis.crypto.randomUUID()}`;
      if (shortcutId !== undefined) fileWindowSessions.prepareShortcut(id, shortcutId);
      const action: WindowAction = { type: "window.open", window: { id, kind: "fixed_module",
        contextRef: "system.local_file_manager", title: "文件", rect: { x: 108, y: 72, width: 680, height: 480 },
        minWidth: 360, minHeight: 280 } };
      latestWindowManager.current = windowReducer(manager, action);
      dispatchWindow(action);
    });
  }

  async function focusLocalFilesWindow(windowId: string): Promise<void> {
    const window = latestWindowManager.current.windows.find(value => value.id === windowId && isLocalFilesWindow(value) && windowPresentation(value) !== "closed");
    if (window === undefined) return;
    if (expandedWindowId === windowId) return;
    if (expandedWindowId !== null) await closeExpandedWindow();
    if (window.desktopId !== latestWindowManager.current.activeDesktopId) await switchLogicalDesktop(window.desktopId);
    if (window.desktopId !== latestWindowManager.current.activeDesktopId) return;
    await requestWindowPresentation(windowId, "desktop");
    dispatchWindow({ type: "window.focus", windowId });
  }

  function openForumThread(boardId: string, threadId: string) {
    if (!workspaceForumAvailable(forumWorkspacePage)) return;
    setForumInitialSelection({ boardId, threadId });
    onOpenSubpage("forum");
  }

  function openBrowserWindow(instance: BrowserInstanceSnapshot) {
    const existing = activeDesktopWindows(windowManager, true).find(
      (window) =>
        window.kind === "browser" &&
        window.contextRef === instance.browser_instance_id,
    );
    if (existing !== undefined) {
      void requestWindowPresentation(existing.id, "desktop");
      return;
    }
    const browserUrl = instance.last_successful_url ?? instance.current_url;
    requestWindowOpen({
      id: `browser-window:${instance.browser_instance_id}`,
      kind: "browser",
      contextRef: instance.browser_instance_id,
      browserUrl,
      title: instance.title,
      rect: { x: 118, y: 82, width: 760, height: 480 },
      minWidth: 420,
      minHeight: 260,
    });
  }

  const openBrowserWindowRef = useRef(openBrowserWindow);
  openBrowserWindowRef.current = openBrowserWindow;

  useEffect(() => {
    if (!hasNativeBrowserRuntime()) return;
    let unlisten: (() => void) | undefined;
    void browserRuntime
      .subscribeWindowOpenRequest((payload) =>
        openBrowserWindowRef.current(payload),
      )
      .then((fn) => {
        unlisten = fn;
      });
    return () => {
      unlisten?.();
    };
  }, []);

  function openAiConversationWindow() {
    requestWindowOpen(conversationDesktopWindowInput());
  }

  async function confirmMultimediaEnd() {
    const confirmation = multimediaEnd;
    if (!confirmation || multimediaEndInFlight.current) return;
    multimediaEndInFlight.current = true;
    setMultimediaEnd({ ...confirmation, busy: true, error: null });
    try {
      await windowLifecycleOperations.run(async () => {
        assertDesktopMultimediaCanEnd(confirmation.instanceId, confirmation.scope);
        const current = latestWindowManager.current;
        const action: WindowAction = { type: "window.module_instance_removed", moduleId: "system.multimedia", instanceId: confirmation.instanceId };
        const next = windowReducer(current, action);
        const revision = await onSaveLayout(next);
        if (revision === null || getMultimediaRuntimeScopeVersion() !== confirmation.scope ||
          latestWindowManager.current.layoutEpoch !== current.layoutEpoch) throw new Error("desktop.layout_context_changed");
        assertDesktopMultimediaCanEnd(confirmation.instanceId, confirmation.scope);
        latestWindowManager.current = { ...windowReducer(latestWindowManager.current, action), layoutRevision: revision };
        dispatchWindow(action);
        dispatchWindow({ type: "layout.projection_save_succeeded", revision });
        if (expandedWindowIdRef.current && current.windows.some(window => window.id === expandedWindowIdRef.current &&
          window.kind === "fixed_module" && window.contextRef === "system.multimedia" && window.moduleInstance?.instanceId === confirmation.instanceId)) {
          expandedWindowIdRef.current = null;
          setExpandedWindowId(null);
        }
        await endDesktopMultimediaInstance(confirmation.instanceId, confirmation.scope);
      });
      setMultimediaEnd(null);
    } catch {
      setMultimediaEnd({ ...confirmation, busy: false, error: "实例或布局状态已变化，或资源释放尚未完成。请检查系统状态后重试。" });
    } finally { multimediaEndInFlight.current = false; }
  }

  function showMinimizedWindowContextMenu(
    event: ReactMouseEvent<HTMLButtonElement>,
    window: DesktopWindowRecord,
  ) {
    event.preventDefault();
    event.stopPropagation();
    const viewport = event.currentTarget.ownerDocument.documentElement;
    setContextMenu({
      x: Math.max(8, Math.min(event.clientX, viewport.clientWidth - 190)),
      y: Math.max(8, Math.min(event.clientY, viewport.clientHeight - 88)),
      label: `${window.title}后台视窗菜单`,
      commands: minimizedWindowContextCommands(window, (windowId, state) => {
        void requestWindowPresentation(windowId, state);
      }),
    });
  }

  async function persistBrowserInstanceRemoval(
    browserInstanceId: string,
  ): Promise<number> {
    const layoutEpoch = windowManager.layoutEpoch;
    const saved = await desktopLayout.removeInstanceProjection(
      desktopLayoutIdForWorkspace(
        workspacePage.workspace_id,
        workspacePage.kind === "local_personal",
      ),
      "browser",
      browserInstanceId,
    );
    if (latestWindowManager.current.layoutEpoch !== layoutEpoch) {
      throw new Error("desktop.layout_context_changed");
    }
    return saved.revision;
  }

  function commitBrowserInstanceRemoval(
    browserInstanceId: string,
    revision: number,
  ) {
    dispatchWindow({
      type: "window.instance_remove_committed",
      kind: "browser",
      contextRef: browserInstanceId,
      revision,
    });
  }

  return (
    <div
      className="desktop-system"
      data-subpage-open={blockingLayerOpen}
      data-native-surface-blocked={nativeSurfaceBlocked}
      data-ui-scale={windowManager.uiScale}
      data-context-menu-open={
        contextMenu !== null || browserMenu !== null || componentMenu !== null
      }
    >
      <div
        className="desktop-underlay"
        inert={blockingLayerOpen || layoutBusy}
        aria-hidden={blockingLayerOpen}
      >
        <aside className="identity-workspace-rail" aria-label="身份与工作区">
          <section className="identity-card">
            <button
              type="button"
              className="identity-main"
              aria-label="个人信息"
              onClick={() => onOpenSubpage("profile")}
              {...effectAttributes("press_feedback")}
            >
              <IdentityAvatar
                personId={auth.person_id ?? null}
                displayName={auth.display_name ?? ""}
              />
              <span>
                <strong>{auth.display_name}</strong>
                <small>{runtimeModeLabel(modeStatus.mode)}</small>
              </span>
            </button>
            <IdentityGlance personId={auth.person_id ?? null} />
            <div className="identity-actions">
              <button
                type="button"
                aria-label="退出易辰"
                title="退出易辰"
                onClick={() => void onExit()}
                {...effectAttributes("press_feedback")}
              >
                <Power size={17} aria-hidden="true" />
              </button>
            </div>
          </section>
          <section className="workspace-switcher" aria-label="工作区列表">
            <header>
              <span className="workspace-switcher-title">
                <PanelsTopLeft size={16} aria-hidden="true" />
                <span>工作区</span>
              </span>
              <button
                type="button"
                aria-label="管理工作区"
                title="管理工作区"
                onClick={() => onOpenSubpage("workspaces")}
                {...effectAttributes("press_feedback")}
              >
                <Settings2 size={15} aria-hidden="true" />
              </button>
            </header>
            <div className="workspace-switcher-list">
              {workspaces.entries.map((workspace) => (
                <button
                  type="button"
                  key={workspace.workspace_id}
                  aria-current={workspace.is_current ? "page" : undefined}
                  disabled={
                    !modeStatus.capability_policy.workspace_client ||
                    workspaceBusy ||
                    workspace.connection_state === "membership_required"
                  }
                  onClick={() => void onSelectWorkspace(workspace.workspace_id)}
                  {...effectAttributes("press_feedback")}
                >
                  <Monitor size={15} aria-hidden="true" />
                  <span>
                    <strong>{workspace.display_name}</strong>
                    <small title={workspaceSubtitle(workspace)}>
                      {workspaceSubtitle(workspace)}
                    </small>
                  </span>
                </button>
              ))}
            </div>
            <WorkspaceConnectionStatus connecting={workspaceBusy} />
            {errors.workspace === undefined ? null : (
              <p className="workspace-switch-error" role="alert">
                {errors.workspace}
              </p>
            )}
          </section>
          <nav className="system-toolbar" aria-label="当前工作区工具栏">
            <div className="system-toolbar-group">
              {primaryTools
                .filter(
                  (tool) =>
                    systemToolAvailable(
                      tool.target,
                      modeStatus.capability_policy,
                    ) && workspaceToolAvailable(tool.target, workspacePage),
                )
                .map((tool) => (
                  <ToolButton
                    key={tool.target}
                    {...tool}
                    active={activeTool === tool.target}
                    onSelect={onSelectTool}
                    onContextMenu={showToolContextMenu}
                  />
                ))}
            </div>
            <div className="system-toolbar-group system-toolbar-bottom">
              {systemTools
                .filter(
                  (tool) =>
                    systemToolAvailable(
                      tool.target,
                      modeStatus.capability_policy,
                    ) && workspaceToolAvailable(tool.target, workspacePage),
                )
                .map((tool) => (
                  <ToolButton
                    key={tool.target}
                    {...tool}
                    active={activeTool === tool.target}
                    onSelect={onSelectTool}
                    onContextMenu={showToolContextMenu}
                  />
                ))}
            </div>
          </nav>
          <section className="system-sidebar" aria-label="当前功能栏">
            <SidebarSurface
              auth={auth}
              modeStatus={modeStatus}
              workspaces={workspaces}
              workspacePage={workspacePage}
              serverRuntimes={serverRuntimes}
              activeTool={activeTool}
              componentCatalog={componentCatalog.state}
              errors={errors}
              onOpenSubpage={onOpenSubpage}
              onOpenLocalFilesWindow={openLocalFilesWindow}
              localFilesWindows={fileSidebarWindows}
              localFilesSessions={fileWindowSessions}
              onFocusLocalFilesWindow={windowId => { void focusLocalFilesWindow(windowId); }}
              onOpenLocalFilesShortcut={shortcutId => openLocalFilesWindow(shortcutId)}
              onOpenResourceLogic={() => {
                setResourceManagerLaunch((current) => ({
                  requestId: current.requestId + 1,
                  page: "overview",
                  indexTarget: null,
                }));
                onOpenSubpage("resource_manager");
              }}
              onOpenResourceIndexTarget={(indexTarget) => {
                setResourceManagerLaunch((current) => ({
                  requestId: current.requestId + 1,
                  page: "table",
                  indexTarget,
                }));
                onOpenSubpage("resource_manager");
              }}
              planningRuntime={planningRuntime}
              onOpenPlanner={(target) => {
                setPlanningTarget(planningRuntime === null ? undefined : { runtime: planningRuntime, target });
                onOpenSubpage("planner");
              }}
              onOpenPersonalWorkspace={openPersonalWorkspace}
              onSelectWorkspace={onSelectWorkspace}
              workspaceBusy={workspaceBusy}
              onOpenComponent={openCatalogItem}
              onOpenCatalogComponent={onOpenCatalogComponent}
              onComponentContextMenu={showComponentContextMenu}
              onModuleContextMenu={(event, moduleId, label) =>
                showFixedModuleContextMenu(event, moduleId, label)
              }
              onOpenForumThread={openForumThread}
              onOpenForumWindow={openForumWindow}
              forumWorkspacePage={forumWorkspacePage}
              forumCapabilityRuntime={forumCapabilityRuntime}
              localServerForumPhase={localServerWorkspacePage.phase}
              onRefreshForumProjection={onRefreshForumProjection}
              onRefreshWorkspaceProjection={onRefreshWorkspaceProjection}
            />
          </section>
        </aside>
        <main className="desktop-work-area">
          <header className="desktop-status-bar">
            <div className="desktop-status-primary">
              <span className="desktop-workspace-name">
                {workspacePage.display_name}
              </span>
              <div
                className="desktop-tabs"
                role="tablist"
                aria-label="桌面列表"
              >
                {windowManager.desktops.map((desktop) => (
                  <button
                    type="button"
                    role="tab"
                    key={desktop.desktopId}
                    aria-selected={
                      desktop.desktopId === windowManager.activeDesktopId
                    }
                    disabled={windowManager.layoutMode === "editing"}
                    onClick={() => void switchLogicalDesktop(desktop.desktopId)}
                    onContextMenu={(event) =>
                      showDesktopTabContextMenu(event, desktop)
                    }
                    {...effectAttributes("press_feedback")}
                  >
                    {desktop.name}
                  </button>
                ))}
                {windowManager.desktops.length >=
                MAX_WORKSPACE_DESKTOPS ? null : (
                  <button
                    type="button"
                    className="desktop-add-button"
                    aria-label="新建桌面"
                    title="新建桌面"
                    disabled={
                      windowManager.layoutMode === "editing" || layoutBusy
                    }
                    onClick={() =>
                      void commitDesktopMutation({ type: "desktop.created" })
                    }
                    {...effectAttributes("press_feedback")}
                  >
                    <Plus size={14} aria-hidden="true" />
                  </button>
                )}
              </div>
            </div>
            <div className="desktop-layout-actions">
              {minimizedDesktopWindows.length === 0 ? null : (
                <div
                  className="desktop-hidden-window-area"
                  role="toolbar"
                  aria-label="后台视窗"
                >
                  {minimizedDesktopWindows.map((window) => {
                    const WindowIcon = minimizedWindowIcon(window);
                    return (
                      <button
                        type="button"
                        className="desktop-hidden-window-button"
                        key={`${window.desktopId}:${window.id}`}
                        data-window-kind={window.kind}
                        aria-label={`展开后台视窗：${window.title}`}
                        title={window.title}
                        disabled={windowManager.layoutMode === "editing"}
                        onClick={() =>
                          void requestWindowPresentation(window.id, "desktop")
                        }
                        onMouseEnter={() =>
                          setPreviewedMinimizedWindowId(window.id)
                        }
                        onMouseLeave={() =>
                          setPreviewedMinimizedWindowId((current) =>
                            current === window.id ? null : current,
                          )
                        }
                        onFocus={() => setPreviewedMinimizedWindowId(window.id)}
                        onBlur={() =>
                          setPreviewedMinimizedWindowId((current) =>
                            current === window.id ? null : current,
                          )
                        }
                        onContextMenu={(event) =>
                          showMinimizedWindowContextMenu(event, window)
                        }
                        {...effectAttributes("press_feedback")}
                      >
                        <WindowIcon size={14} aria-hidden="true" />
                      </button>
                    );
                  })}
                </div>
              )}
              {modeStatus.capability_policy.desktop_workspace ? (
                windowManager.layoutMode === "locked" ? (
                  <button
                    type="button"
                    aria-label="编辑桌面布局"
                    onClick={() =>
                      dispatchWindow({ type: "layout.edit_started" })
                    }
                    {...effectAttributes("press_feedback")}
                  >
                    <Pencil size={15} aria-hidden="true" />
                    编辑布局
                  </button>
                ) : (
                  <>
                    <fieldset
                      className="layout-strategy-segments"
                      aria-label="布局方式"
                    >
                      <button
                        type="button"
                        aria-pressed={
                          windowManager.layoutStrategy === "overlap"
                        }
                        onClick={() =>
                          dispatchWindow({
                            type: "layout.strategy_changed",
                            strategy: "overlap",
                          })
                        }
                        {...effectAttributes("press_feedback")}
                      >
                        重叠
                      </button>
                      <button
                        type="button"
                        aria-pressed={
                          windowManager.layoutStrategy === "magnetic"
                        }
                        onClick={() => {
                          dispatchWindow({
                            type: "layout.strategy_changed",
                            strategy: "magnetic",
                          });
                          if (
                            overlappingWindowPairs(visibleDesktopWindows)
                              .length > 0
                          ) {
                            publishNotification({
                              source: "桌面布局",
                              message:
                                "当前视窗存在重叠，请分离后再保存磁吸布局",
                              level: "warning",
                              durationMs: 3_000,
                            });
                          }
                        }}
                        {...effectAttributes("press_feedback")}
                      >
                        磁吸
                      </button>
                    </fieldset>
                    <label className="desktop-ui-scale">
                      <span>界面比例</span>
                      <input
                        type="range"
                        min="0.75"
                        max="1.5"
                        step="0.05"
                        value={uiScaleDraft}
                        onChange={(event) =>
                          setUiScaleDraft(event.currentTarget.valueAsNumber)
                        }
                        onPointerUp={commitUiScaleDraft}
                        onPointerCancel={() =>
                          setUiScaleDraft(windowManager.uiScale)
                        }
                        onKeyUp={commitUiScaleDraft}
                        onBlur={commitUiScaleDraft}
                      />
                      <output>{Math.round(uiScaleDraft * 100)}%</output>
                    </label>
                    <button
                      type="button"
                      disabled={layoutBusy}
                      onClick={() => void saveEditedLayout()}
                      {...effectAttributes("press_feedback")}
                    >
                      <Save size={15} aria-hidden="true" />
                      保存
                    </button>
                    <button
                      type="button"
                      disabled={layoutBusy}
                      onClick={() =>
                        dispatchWindow({ type: "layout.edit_cancelled" })
                      }
                      {...effectAttributes("press_feedback")}
                    >
                      <XCircle size={15} aria-hidden="true" />
                      取消
                    </button>
                  </>
                )
              ) : null}
              <span>
                {auth.display_name} · {runtimeModeLabel(modeStatus.mode)}
              </span>
            </div>
          </header>
          {errors.layout === undefined ? null : (
            <p className="desktop-layout-error" role="alert">
              {errors.layout}
            </p>
          )}
          <div
            className="desktop-stage"
            role="application"
            aria-label="易辰桌面工作区"
            onContextMenu={showDesktopContextMenu}
          >
            <section className="desktop-canvas" aria-label="桌面" />
            {modeStatus.capability_policy.desktop_workspace ? (
              <WindowLayer
                onOpenTransfers={() => onOpenSubpage("downloads")}
                localFilesSessions={fileWindowSessions ?? undefined}
                onOpenLocalFileMedia={openLocalFileMedia}
                componentLocalFileInputs={componentLocalFileInputs}
                onConsumeLocalFileMediaSeed={onConsumeLocalFileMediaSeed}
                key={`${workspacePage.workspace_id}:${windowManager.layoutEpoch}`}
                manager={windowManager}
                auth={auth}
                modeStatus={modeStatus}
                workspacePage={workspacePage}
                forumWorkspacePage={forumWorkspacePage}
                forumCapabilityRuntime={forumCapabilityRuntime}
                forumOwnerRuntime={serverRuntimes.forumOwner}
                serverRuntimes={serverRuntimes}
                forumOwnerControlsEnabled={forumOwnerControlsEnabled}
                onRefreshForumProjection={onRefreshForumProjection}
                dispatch={dispatchWindow}
                onRefreshWorkspaceProjection={onRefreshWorkspaceProjection}
                onActivitySelectionChange={onActivitySelectionChange}
                onOpenFullPage={openExpandedWindow}
                onRequestWindowPresentation={requestWindowPresentation}
                aiConversation={aiConversation}
                aiActivityContext={desktopAiActivityContext}
                aiSurfaceActive={!blockingLayerOpen}
                suspendedWindowId={expandedWindow?.id ?? null}
                previewWindowId={previewedMinimizedWindowId}
                pixelRoomPresentation={pixelRoomPresentation}
              />
            ) : null}
          </div>
        </main>
      </div>
      {expandedWindow !== undefined ? (
        <FullPageLayer
          title={expandedWindow.title}
          showTerminal={expandedWindow.kind !== "fixed_module" || expandedWindow.moduleInstance === undefined}
          onClose={() => void closeExpandedWindow()}
          visualOwner={
            auth.person_id === null ||
            auth.person_id === undefined ||
            expandedVisualOwnerRef === null
              ? null
              : {
                  personId: auth.person_id,
                  ownerRef: expandedVisualOwnerRef,
                }
          }
          onRefresh={
            expandedWindow.kind === "browser"
              ? () => {
                  void browserRuntime
                    .refresh(expandedWindow.contextRef)
                    .catch(() =>
                      publishNotification({
                        source: "浏览器",
                        message: "网页刷新失败，请稍后重试",
                        level: "error",
                      }),
                    );
                }
              : undefined
          }
        >
          <WindowContentHost
            onOpenTransfers={() => onOpenSubpage("downloads")}
            localFilesSessions={fileWindowSessions ?? undefined}
            onOpenLocalFileMedia={openLocalFileMedia}
            componentLocalFileInputs={componentLocalFileInputs}
            onConsumeLocalFileMediaSeed={onConsumeLocalFileMediaSeed}
            window={expandedWindow}
            onModuleTitleChange={title => {
              if (expandedWindow.kind === "fixed_module" && expandedWindow.moduleInstance !== undefined) dispatchWindow({ type: "window.module_instance_named", moduleId: expandedWindow.contextRef, instanceId: expandedWindow.moduleInstance.instanceId, title });
            }}
            onModuleBindingChange={binding => {
              if (expandedWindow.kind === "fixed_module" && expandedWindow.moduleInstance !== undefined) dispatchWindow({ type: "window.module_instance_bound", moduleId: expandedWindow.contextRef, instanceId: expandedWindow.moduleInstance.instanceId, binding });
            }}
            onModulePresentationChange={presentation => {
              dispatchWindow({ type: "window.module_style_changed", windowId: expandedWindow.id, presentation });
            }}
            auth={auth}
            modeStatus={modeStatus}
            workspacePage={workspacePage}
            forumWorkspacePage={forumWorkspacePage}
            forumCapabilityRuntime={forumCapabilityRuntime}
            forumOwnerRuntime={serverRuntimes.forumOwner}
            serverRuntimes={serverRuntimes}
            forumOwnerControlsEnabled={forumOwnerControlsEnabled}
            onRefreshForumProjection={onRefreshForumProjection}
            onRefreshWorkspaceProjection={onRefreshWorkspaceProjection}
            componentPresentationHost={{
              hostKind: "full_page",
              appContentFullscreen: true,
              setAppContentFullscreen: (fullscreen) =>
                fullscreen ? Promise.resolve() : closeExpandedWindow(),
            }}
            browserOpacityPercent={
              expandedWindowVisualStyles[expandedWindow.id]?.opacityPercent ??
              100
            }
            onActivitySelectionChange={onActivitySelectionChange}
            aiConversation={aiConversation}
            aiActivityContext={desktopAiActivityContext}
            active
            onBrowserSnapshotChange={(url, title) =>
              dispatchWindow({
                type: "window.browser_updated",
                windowId: expandedWindow.id,
                url,
                title,
              })
            }
          />
        </FullPageLayer>
      ) : activeSubpage === "settings" ? (
        <FullPageLayer title="易辰设置" onClose={onCloseSubpage}>
          <SettingsContent
            section={activeSettingsSection}
            personId={auth.person_id ?? null}
            assistantName={aiConversation.state.assistantName}
            personalWorkspaceId={auth.personal_workspace_id ?? null}
            modeStatus={modeStatus}
            autostart={autostart}
            closePreference={closePreference}
            visualPreferences={visualPreferences}
            modeBusy={modeBusy}
            autostartBusy={autostartBusy}
            closePreferenceBusy={closePreferenceBusy}
            closePreferenceError={closePreferenceError}
            errors={errors}
            onChangeMode={onChangeMode}
            onChangeAutostart={onChangeAutostart}
            onChangeClosePreference={onChangeClosePreference}
            onChangeVisualPreferences={onChangeVisualPreferences}
            onLoadBeichenFrontend={onLoadBeichenFrontend}
            onRefreshAiAppearance={aiConversation.onRefreshAppearance}
            onSelectSection={onSelectSettingsSection}
            onPrepareMaintenanceExit={onPrepareMaintenanceExit}
          />
        </FullPageLayer>
      ) : activeSubpage !== null ? (
        <FullPageLayer
          title={surfaceLabel(activeSubpage)}
          onClose={onCloseSubpage}
        >
          <FullToolSurface
            auth={auth}
            onOpenTransfers={() => onOpenSubpage("downloads")}
            onOpenLocalFileMedia={openLocalFileMedia}
            onOpenStandardTasks={() => {
              if (auth.personal_workspace_id == null) return;
              systemJobStatusCoordinatorFor(
                serverRuntimes.runtimeScope,
                auth.personal_workspace_id,
                serverRuntimes.identityScope,
              ).setTaskProviderFilter("yichen.resource_manager");
              onOpenSubpage("jobs");
            }}
            modeStatus={modeStatus}
            modeBusy={modeBusy}
            workspaces={workspaces}
            workspacePage={workspacePage}
            serverRuntimes={serverRuntimes}
            activeTool={activeSubpage}
            resourceManagerLaunch={resourceManagerLaunch}
            componentCatalog={componentCatalog.state}
            logoutBusy={logoutBusy}
            errors={errors}
            onChangeMode={onChangeMode}
            onLogout={onLogout}
            onSelectWorkspace={onSelectWorkspace}
            onWorkspaceDirectoryChanged={onWorkspaceDirectoryChanged}
            onRefreshWorkspaceProjection={onRefreshWorkspaceProjection}
            onOpenComponent={openCatalogItem}
            onOpenCatalogComponent={onOpenCatalogComponent}
            onComponentContextMenu={showComponentContextMenu}
            onModuleContextMenu={showFixedModuleContextMenu}
            forumInitialSelection={forumInitialSelection}
            planningRuntime={planningRuntime}
            planningTarget={planningOpenTargetForRuntime(planningRuntime, planningTarget)}
            onSendPlanningAnalysis={async (text) => {
              if (planningRuntime === null || workspacePage.kind !== "local_personal" || aiConversation?.onSendPlanningAnalysis === undefined) return false;
              const accepted = await aiConversation.onSendPlanningAnalysis(text, desktopAiActivityContext);
              if (accepted) openAiConversationWindow();
              return accepted;
            }}
            forumWorkspacePage={forumWorkspacePage}
            forumCapabilityRuntime={forumCapabilityRuntime}
            forumOwnerControlsEnabled={forumOwnerControlsEnabled}
            localServerForumPhase={localServerWorkspacePage.phase}
            onRefreshForumProjection={onRefreshForumProjection}
          />
        </FullPageLayer>
      ) : null}
      {contextualAiActivityContext === null ? null : (
        <ConversationFloatingLayer
          aiConversation={aiConversation}
          activityContext={contextualAiActivityContext}
          modeStatus={modeStatus}
          serverRuntimes={serverRuntimes}
          workspacePage={workspacePage}
          visualStyle={
            aiVisualStyle.scope === "instance"
              ? aiVisualStyle.surface
              : undefined
          }
          windowOpacity={aiVisualStyle.opacityPercent / 100}
        />
      )}
      {multimediaEnd === null ? null : <LocalConfirmationLayer
        model={{ risk: "destructive", title: "结束多媒体实例", summary: `结束“${multimediaEnd.title}”？`,
          details: ["播放将停止，此实例的临时队列和日志草稿将被丢弃。", "已保存的歌单和资源文件不会删除。"],
          confirmLabel: "结束实例", cancelLabel: "取消" }} busy={multimediaEnd.busy} error={multimediaEnd.error}
        onCancel={() => { if (!multimediaEndInFlight.current) setMultimediaEnd(null); }} onConfirm={confirmMultimediaEnd} />}
      {desktopPrompt === null ? null : (
        <div className="desktop-management-backdrop">
          <form
            className="desktop-management-dialog"
            role="dialog"
            aria-modal="true"
            aria-labelledby="desktop-management-title"
            onSubmit={(event) => {
              event.preventDefault();
              confirmDesktopManagement();
            }}
          >
            <header>
              <h2 id="desktop-management-title">
                {desktopPrompt.mode === "rename" ? "重命名桌面" : "删除桌面"}
              </h2>
            </header>
            {desktopPrompt.mode === "rename" ? (
              <label>
                <span>桌面名称</span>
                <input
                  maxLength={64}
                  value={desktopNameDraft}
                  onChange={(event) =>
                    setDesktopNameDraft(event.currentTarget.value)
                  }
                />
              </label>
            ) : (
              <p>
                确认删除“
                {windowManager.desktops.find(
                  (desktop) => desktop.desktopId === desktopPrompt.desktopId,
                )?.name ?? "该桌面"}
                ”？该桌面的视窗布局会一并移除，运行实例仍由工作区共享。
              </p>
            )}
            <footer>
              <button
                type="button"
                onClick={() => setDesktopPrompt(null)}
                {...effectAttributes("press_feedback")}
              >
                取消
              </button>
              <button
                type="submit"
                className={
                  desktopPrompt.mode === "delete" ? "danger-command" : undefined
                }
                disabled={
                  layoutBusy ||
                  (desktopPrompt.mode === "rename" &&
                    desktopNameDraft.trim().length === 0)
                }
                {...effectAttributes("press_feedback")}
              >
                {desktopPrompt.mode === "delete" ? (
                  <Trash2 size={15} aria-hidden="true" />
                ) : (
                  <Pencil size={15} aria-hidden="true" />
                )}
                {desktopPrompt.mode === "delete" ? "删除" : "保存"}
              </button>
            </footer>
          </form>
        </div>
      )}
      {!aiAppearanceOpen ||
      auth.person_id === null ||
      auth.person_id === undefined ? null : (
        <div className="desktop-management-backdrop">
          <section
            className="ai-appearance-dialog"
            role="dialog"
            aria-modal="true"
            aria-labelledby="ai-appearance-title"
          >
            <header>
              <h2 id="ai-appearance-title">北辰对话外观</h2>
              <button
                type="button"
                aria-label="关闭北辰对话外观"
                title="关闭"
                onClick={() => setAiAppearanceOpen(false)}
                {...effectAttributes("press_feedback")}
              >
                <XCircle size={17} aria-hidden="true" />
              </button>
            </header>
            <InstanceAppearanceEditor
              personId={auth.person_id}
              ownerRef={AI_VISUAL_OWNER_REF}
              disabled={false}
              subjectLabel="北辰对话"
            />
          </section>
        </div>
      )}
      {contextMenu === null ? null : (
        <ContextMenuLayer
          state={contextMenu}
          onClose={() => setContextMenu(null)}
        />
      )}
      {browserMenu === null ? null : (
        <BrowserModuleMenu
          x={browserMenu.x}
          y={browserMenu.y}
          layoutMode={windowManager.layoutMode}
          personId={auth.person_id ?? null}
          onClose={() => setBrowserMenu(null)}
          onOpen={openBrowserWindow}
          onPersistInstanceRemoval={persistBrowserInstanceRemoval}
          onInstanceRemovalCommitted={commitBrowserInstanceRemoval}
          onRename={(browserInstanceId, label) =>
            dispatchWindow({
              type: "window.browser_renamed",
              contextRef: browserInstanceId,
              label,
            })
          }
          onEditUnavailable={notifyInstanceEditUnavailable}
          labelForInstance={(browserInstanceId) =>
            windowManager.windows.find(
              (window) =>
                window.kind === "browser" &&
                window.contextRef === browserInstanceId &&
                window.browserLabel !== null &&
                window.browserLabel !== undefined,
            )?.title ?? null
          }
        />
      )}
      {componentMenu === null || componentMenuItem === null ? null : (
        <ComponentInstanceMenu
          x={componentMenu.x}
          y={componentMenu.y}
          item={componentMenuItem}
          busyInstanceId={componentMenuBusyId}
          layoutMode={windowManager.layoutMode}
          onCreate={() => openComponentCreatePrompt(componentMenuItem)}
          onOpen={(instanceId) => {
            setComponentMenu(null);
            openCatalogItem(componentMenuItem, instanceId);
          }}
          onEdit={(instanceId) =>
            openComponentEditPrompt(componentMenuItem, instanceId)
          }
          onEditUnavailable={notifyInstanceEditUnavailable}
          onControl={(instanceId, revision, action) =>
            void controlComponentFromMenu(instanceId, revision, action)
          }
          onDestroy={(instanceId) => {
            const instance = componentMenuItem.instances.find(
              (candidate) => candidate.instance_id === instanceId,
            );
            if (instance === undefined) return;
            setComponentMenu(null);
            setComponentDestroyConfirmation(
              createComponentInstanceDestroyConfirmation(
                componentMenuItem,
                instance,
              ),
            );
          }}
          onClose={() => setComponentMenu(null)}
        />
      )}
      {componentInstancePrompt === null ||
      componentPromptItem === null ? null : (
        <ComponentInstanceDialog
          key={`${componentInstancePrompt.mode}:${componentInstancePrompt.componentId}:${componentInstancePrompt.instanceId ?? "new"}`}
          mode={componentInstancePrompt.mode}
          componentName={componentPromptItem.displayName}
          instance={componentPromptInstance}
          personId={auth.person_id ?? null}
          styles={componentWindowViewportStyles(componentPromptItem)}
          initialStyleId={componentInstancePrompt.initialStyleId}
          busy={componentInstancePrompt.busy}
          error={componentInstancePrompt.error}
          onCancel={() => {
            if (!componentInstancePrompt.busy) {
              setComponentInstancePrompt(null);
            }
          }}
          onConfirm={(draft) => void submitComponentInstancePrompt(draft)}
        />
      )}
      {componentDestroyConfirmation === null ? null : (
        <ConfirmationLayer
          model={componentFeedbackTool.confirmation(
            componentDestroyConfirmation.request,
          )}
          busy={componentDestroyConfirmation.busy}
          error={componentDestroyConfirmation.error}
          onCancel={cancelComponentDestroy}
          onConfirm={confirmComponentDestroy}
        />
      )}
    </div>
  );
}

function IdentityGlance({ personId }: Readonly<{ personId: string | null }>) {
  const [now, setNow] = useState(() => new Date());
  const [weather, setWeather] = useState<HourlyWeather | null>(null);

  useEffect(() => {
    const updateTime = window.setInterval(() => setNow(new Date()), 60_000);
    return () => window.clearInterval(updateTime);
  }, []);

  useEffect(() => {
    let active = true;
    setWeather(null);
    const updateWeather = () => {
      if (personId === null) return;
      void loadHourlyWeather(personId).then((next) => {
        if (active) setWeather(next);
      });
    };
    updateWeather();
    const hourlyRefresh = window.setInterval(updateWeather, 60 * 60 * 1000);
    return () => {
      active = false;
      window.clearInterval(hourlyRefresh);
    };
  }, [personId]);

  const time = identityTimeFormatter.format(now);
  const date = identityDateFormatter.format(now);
  const weatherText =
    weather?.temperatureC === null || weather?.temperatureC === undefined
      ? (weather?.label ?? "正在获取天气")
      : `${weather.label} ${weather.temperatureC}°`;
  const weatherTitle =
    weather?.status === "stale"
      ? `${weatherText}（网络不可用，显示一小时以上的缓存） · 数据：Open-Meteo`
      : `${weatherText} · 数据：Open-Meteo`;

  return (
    <div className="identity-glance">
      <span title={`${date} ${time}`}>
        <Clock3 size={14} aria-hidden="true" />
        <strong>{time}</strong>
        <small>{date}</small>
      </span>
      <span
        className="identity-weather"
        data-state={weather?.status ?? "loading"}
        title={weatherTitle}
      >
        <CloudSun size={14} aria-hidden="true" />
        <strong>{weatherText}</strong>
      </span>
    </div>
  );
}

function ToolButton({
  target,
  label,
  icon: IconComponent,
  active,
  onSelect,
  onContextMenu,
}: Readonly<{
  target: SystemToolTarget;
  label: string;
  icon: Icon;
  active: boolean;
  onSelect: (target: SystemToolTarget) => void;
  onContextMenu: (
    event: ReactMouseEvent<HTMLButtonElement>,
    target: SystemToolTarget,
  ) => void;
}>) {
  return (
    <button
      className="system-tool-button"
      type="button"
      aria-label={label}
      aria-pressed={active}
      data-tooltip={label}
      onClick={() => onSelect(target)}
      onContextMenu={(event) => onContextMenu(event, target)}
      {...effectAttributes("press_feedback")}
    >
      <IconComponent size={20} strokeWidth={1.8} aria-hidden="true" />
    </button>
  );
}

function SidebarSurface({
  auth,
  modeStatus,
  workspaces,
  workspacePage,
  serverRuntimes,
  activeTool,
  componentCatalog,
  errors,
  onOpenSubpage,
  onOpenLocalFilesWindow,
  localFilesWindows,
  localFilesSessions,
  onFocusLocalFilesWindow,
  onOpenLocalFilesShortcut,
  onOpenResourceLogic,
  onOpenResourceIndexTarget,
  onOpenPlanner,
  planningRuntime,
  onOpenPersonalWorkspace,
  onSelectWorkspace,
  workspaceBusy,
  onOpenComponent,
  onOpenCatalogComponent,
  onComponentContextMenu,
  onModuleContextMenu,
  onOpenForumThread,
  onOpenForumWindow,
  forumWorkspacePage,
  forumCapabilityRuntime,
  localServerForumPhase,
  onRefreshForumProjection,
  onRefreshWorkspaceProjection,
}: Readonly<{
  auth: IdentityAuthStatus;
  modeStatus: RuntimeModeStatus;
  workspaces: WorkspaceListResult;
  workspacePage: WorkspacePageDeclaration;
  serverRuntimes: AuthenticatedServerRuntimeBundle;
  activeTool: SystemToolTarget;
  componentCatalog: ComponentCatalogViewState;
  errors: Readonly<{ component?: string }>;
  onOpenSubpage: (target: FullPageTarget) => void;
  onOpenLocalFilesWindow: () => void;
  localFilesWindows: ReadonlyArray<LocalFilesSidebarWindow>;
  localFilesSessions: LocalFilesWindowSessions | null;
  onFocusLocalFilesWindow: (windowId: string) => void;
  onOpenLocalFilesShortcut: (shortcutId: string) => void;
  onOpenResourceLogic: () => void;
  onOpenResourceIndexTarget: (
    target: ResourceManagerLogicIndexTargetResult,
  ) => void;
  onOpenPlanner: (target?: PlanningOpenTarget) => void;
  planningRuntime: PlanningRuntimePort | null;
  onOpenPersonalWorkspace: () => void;
  onSelectWorkspace: (
    workspaceId: string,
    forceReload?: boolean,
  ) => Promise<void>;
  workspaceBusy: boolean;
  onOpenComponent: (
    item: ComponentCatalogItem,
    instanceId?: string | null,
    createNew?: boolean,
  ) => void;
  onOpenCatalogComponent: (
    componentId: string,
    instanceId?: string | null,
    createNew?: boolean,
  ) => Promise<ComponentCatalogOpenResult>;
  onComponentContextMenu: (
    event: ReactMouseEvent<HTMLButtonElement>,
    item: ComponentCatalogItem,
  ) => void;
  onModuleContextMenu: (
    event: ReactMouseEvent<HTMLButtonElement>,
    moduleId: string,
    label: string,
  ) => void;
  onOpenForumThread: (boardId: string, threadId: string) => void;
  onOpenForumWindow: () => void;
  forumWorkspacePage: WorkspacePageDeclaration | null;
  forumCapabilityRuntime: WorkspaceCapabilityRuntimePort;
  localServerForumPhase: LocalServerPageAuthorityState["phase"];
  onRefreshForumProjection: (workspaceId: string) => Promise<void>;
  onRefreshWorkspaceProjection: (workspaceId: string) => Promise<void>;
}>) {
  if (activeTool === "jobs") {
    return (
      <SystemJobStatusView
        runtimeScope={serverRuntimes.runtimeScope}
        localTaskWorkspaceId={auth.personal_workspace_id ?? null}
        localTaskOwnerScope={serverRuntimes.identityScope}
        presentation="sidebar"
        sidebarMode="quick_status"
        onOpenFullPage={() => onOpenSubpage("jobs")}
      />
    );
  }
  if (activeTool === "llm_jobs" || activeTool === "notifications") {
    return (
      <SystemJobStatusView
        runtimeScope={serverRuntimes.runtimeScope}
        localTaskWorkspaceId={auth.personal_workspace_id ?? null}
        localTaskOwnerScope={serverRuntimes.identityScope}
        presentation="sidebar"
        onOpenFullPage={() => onOpenSubpage("jobs")}
      />
    );
  }
  if (
    activeTool === "server_control" &&
    workspacePage.kind === "local_personal"
  ) {
    return (
      <ServerControlView
        presentation="sidebar"
        rosterRuntime={serverRuntimes.roster}
        personalWorkspaceId={workspacePage.workspace_id}
        serverRuntime={serverRuntimes.serverControl}
        authorizationRuntime={serverRuntimes.localAuthorization}
        personalRuntime={serverRuntimes.personalDeviceControl}
        networkRuntime={serverRuntimes.interconnectNetwork}
        initializationRuntime={serverRuntimes.serverInitialization}
        onOpenFullPage={() => onOpenSubpage("server_control")}
        onWorkspaceProjectionRefresh={onRefreshWorkspaceProjection}
      />
    );
  }
  if (activeTool === "server_control" && workspacePage.kind === "server") {
    return (
      <section>
      <WorkspaceMemberList runtime={serverRuntimes.roster}
        source={{ kind: "server", workspaceId: workspacePage.workspace_id, localHost: false }} />
      <ServerAuthorizationPanel
        runtime={serverRuntimes.remoteAuthorization(workspacePage.workspace_id)}
      />
      </section>
    );
  }
  if (activeTool === "mods") {
    return (
      <ModuleSidebarSurface
        workspacePage={workspacePage}
        onModuleContextMenu={onModuleContextMenu}
        onOpenFullPage={() => onOpenSubpage("mods")}
      />
    );
  }
  if (activeTool === "forum" && workspaceForumAvailable(forumWorkspacePage)) {
    return (
      <RemoteForumSidebar
        workspaceId={forumWorkspacePage.workspace_id}
        onOpenThread={onOpenForumThread}
        onOpenWindow={onOpenForumWindow}
        onProjectionRefresh={onRefreshForumProjection}
        capabilityRuntime={forumCapabilityRuntime}
      />
    );
  }
  if (activeTool === "forum" && workspacePage.kind === "local_personal") {
    return (
      <section className="sidebar-surface sidebar-empty" role="status">
        {localServerForumPhase === "loading" ? (
          <LoaderCircle className="spin" size={24} aria-hidden="true" />
        ) : (
          <MessageSquareText size={24} aria-hidden="true" />
        )}
        <strong>
          {localServerForumPhase === "loading"
            ? "正在读取本机服务器论坛"
            : "开放服务器或加入服务器后可用"}
        </strong>
      </section>
    );
  }
  if (activeTool === "planner" && planningRuntime !== null) {
    return <PlanningSidebar runtime={planningRuntime} onOpen={onOpenPlanner} />;
  }
  if (
    activeTool === "resource_manager" &&
    workspacePage.kind === "local_personal"
  ) {
    return (
      <ResourceLogicSidebar
        onOpenManager={onOpenResourceLogic}
        onOpenIndexTarget={onOpenResourceIndexTarget}
        onOpenComponent={onOpenCatalogComponent}
      />
    );
  }
  if (activeTool === "local_files") {
    return <LocalFilesSidebar workspace={workspacePage} personId={auth.person_id ?? null}
      windows={localFilesWindows} sessions={localFilesSessions} onOpenWindow={onOpenLocalFilesWindow}
      onFocusWindow={onFocusLocalFilesWindow} onOpenShortcut={onOpenLocalFilesShortcut} />;
  }
  if (workspacePage.kind !== "local_personal") {
    const selected = workspacePage.fixed_modules.find(
      (module) => moduleIdForTool(activeTool) === module.module_id,
    );
    return (
      <section className="sidebar-surface remote-workspace-surface">
        <header className="sidebar-heading">
          <PanelsTopLeft size={20} aria-hidden="true" />
          <div>
            <h1>{selected?.display_name ?? workspacePage.display_name}</h1>
            <p>{workspacePage.display_name}</p>
          </div>
        </header>
        <p>
          此处仅使用该工作区提供的目录与能力，不会回退到本地模组、组件或数据。
        </p>
        {selected?.availability === "available" ? (
          <small>远端运行适配器尚未连接</small>
        ) : (
          <small>该工作区未开放此能力</small>
        )}
      </section>
    );
  }
  if (!systemToolAvailable(activeTool, modeStatus.capability_policy)) {
    return (
      <section className="sidebar-surface sidebar-empty" role="status">
        <PanelsTopLeft size={24} aria-hidden="true" />
        <strong>当前模式未启用此功能</strong>
      </section>
    );
  }

  if (activeTool === "profile") {
    return (
      <section className="sidebar-surface">
        <header className="sidebar-heading">
          <IdentityAvatar
            personId={auth.person_id ?? null}
            displayName={auth.display_name ?? ""}
          />
          <div>
            <h1>个人</h1>
            <p>{auth.display_name}</p>
          </div>
        </header>
        {auth.person_id === null || auth.person_id === undefined ? (
          <p role="alert">当前身份不可用。</p>
        ) : (
          <ProfileSummary
            personId={auth.person_id}
            defaultDisplayName={auth.display_name ?? ""}
            onOpenProfile={() => onOpenSubpage("profile")}
          />
        )}
      </section>
    );
  }

  if (activeTool === "workspaces") {
    const visible = workspaces.entries.filter(
      (workspace) =>
        workspace.kind !== "local_personal" ||
        modeStatus.capability_policy.personal_workspace,
    );
    return (
      <section className="sidebar-surface">
        <header className="sidebar-heading">
          <PanelsTopLeft size={20} aria-hidden="true" />
          <div>
            <h1>工作区</h1>
            <p>{visible.length} 个可见入口</p>
          </div>
        </header>
        <div className="sidebar-list">
          {visible.map((workspace) => (
            <button
              type="button"
              key={workspace.workspace_id}
              disabled={
                !modeStatus.capability_policy.workspace_client ||
                workspaceBusy ||
                workspace.connection_state === "membership_required"
              }
              onClick={
                workspace.kind === "local_personal"
                  ? onOpenPersonalWorkspace
                  : () => void onSelectWorkspace(workspace.workspace_id)
              }
              {...effectAttributes("press_feedback")}
            >
              <Monitor size={17} aria-hidden="true" />
              <span>
                <strong>{workspace.display_name}</strong>
                <small title={workspaceSubtitle(workspace, true)}>
                  {workspaceSubtitle(workspace, true)}
                </small>
              </span>
            </button>
          ))}
        </div>
        <button
          className="sidebar-primary-command"
          type="button"
          onClick={() => onOpenSubpage("workspaces")}
          {...effectAttributes("press_feedback")}
        >
          打开工作区管理
        </button>
        <WorkspaceConnectionStatus connecting={workspaceBusy} />
      </section>
    );
  }

  if (activeTool === "components") {
    return (
      <section className="sidebar-surface">
        <header className="sidebar-heading">
          <Blocks size={20} aria-hidden="true" />
          <div>
            <h1>组件</h1>
            <p>创建标准组件实例</p>
          </div>
        </header>
        <ComponentCatalogLaunchers
          state={componentCatalog}
          compact
          onOpen={onOpenComponent}
          onContextMenu={onComponentContextMenu}
        />
        {errors.component === undefined ? null : (
          <p className="sidebar-error" role="alert">
            {errors.component}
          </p>
        )}
        <button
          className="sidebar-primary-command"
          type="button"
          onClick={() => onOpenSubpage("components")}
          {...effectAttributes("press_feedback")}
        >
          打开组件管理
        </button>
      </section>
    );
  }

  if (activeTool === "vision_control") {
    return (
      <VisionControlSidebar
        onOpenFullPage={() => onOpenSubpage("vision_control")}
      />
    );
  }

  const summary = sidebarSummary(activeTool);
  const SummaryIcon = summary.icon;
  return (
    <section className="sidebar-surface">
      <header className="sidebar-heading">
        <SummaryIcon size={20} aria-hidden="true" />
        <div>
          <h1>{summary.title}</h1>
          <p>{summary.message}</p>
        </div>
      </header>
      {isFullPageTarget(activeTool) ? (
        <button
          className="sidebar-primary-command"
          type="button"
          onClick={() => onOpenSubpage(activeTool)}
          {...effectAttributes("press_feedback")}
        >
          打开完整页面
        </button>
      ) : null}
    </section>
  );
}

function ComponentCatalogLaunchers({
  state,
  compact = false,
  onOpen,
  onContextMenu,
}: Readonly<{
  state: ComponentCatalogViewState;
  compact?: boolean;
  onOpen: (
    item: ComponentCatalogItem,
    instanceId?: string | null,
    createNew?: boolean,
  ) => void;
  onContextMenu: (
    event: ReactMouseEvent<HTMLButtonElement>,
    item: ComponentCatalogItem,
  ) => void;
}>) {
  if (state.items.length === 0 && state.phase === "loading") {
    return (
      <div className="component-catalog-state" role="status">
        <LoaderCircle className="spin" size={18} aria-hidden="true" />
        <span>正在读取组件注册表</span>
      </div>
    );
  }
  if (state.items.length === 0 && state.phase === "failed") {
    return (
      <div className="component-catalog-state" role="alert">
        <XCircle size={18} aria-hidden="true" />
        <span>{state.message}</span>
      </div>
    );
  }
  if (state.items.length === 0) {
    return <p className="component-catalog-state">当前工作区没有声明组件。</p>;
  }
  return (
    <div
      className={
        compact
          ? "sidebar-list component-sidebar-list"
          : "component-catalog-grid"
      }
      aria-busy={state.phase === "loading"}
    >
      {state.items.map((item) => {
        const ComponentIcon = iconForComponentRef(item.iconRef);
        const preferred = preferredComponentInstance(item);
        const mayOpen = preferred !== null || item.mayCreateInstance;
        const instanceState = preferred?.state ?? item.instances[0]?.state;
        const stateSummary =
          instanceState === undefined
            ? availabilityLabel(item.availability)
            : `${item.instances.length} 个实例 · ${componentInstanceStateLabel(
                instanceState,
              )}`;
        return (
          <button
            type="button"
            key={item.componentId}
            aria-disabled={!mayOpen}
            data-available={mayOpen}
            onClick={() => {
              if (preferred !== null) {
                onOpen(item, preferred.instance_id);
              } else if (item.mayCreateInstance) {
                onOpen(item, null, true);
              }
            }}
            onContextMenu={(event) => onContextMenu(event, item)}
            {...effectAttributes("press_feedback")}
          >
            <ComponentIcon size={compact ? 17 : 22} aria-hidden="true" />
            <span>
              <strong>{item.displayName}</strong>
              <small>{stateSummary}</small>
              {compact ? null : <span>{item.summary}</span>}
            </span>
          </button>
        );
      })}
      {state.phase === "failed" ? (
        <p className="component-catalog-inline-error" role="alert">
          {state.message}
        </p>
      ) : null}
    </div>
  );
}

function ModuleSidebarSurface({
  workspacePage,
  onModuleContextMenu,
  onOpenFullPage,
}: Readonly<{
  workspacePage: WorkspacePageDeclaration;
  onModuleContextMenu: (
    event: ReactMouseEvent<HTMLButtonElement>,
    moduleId: string,
    label: string,
  ) => void;
  onOpenFullPage: () => void;
}>) {
  const modules = workspaceCatalogModules(workspacePage).filter((module) =>
    moduleVisibleInCatalog(module.module_id),
  );
  const channels = workspacePage.channels ?? [];
  return (
    <section className="sidebar-surface">
      <header className="sidebar-heading">
        <PackageOpen size={20} aria-hidden="true" />
        <div>
          <h1>模组</h1>
          <p>当前工作区提供的模组与直接渠道</p>
        </div>
      </header>
      <div className="sidebar-list module-sidebar-list">
        {modules.map((module) => {
          const ModuleIcon = iconForModuleId(module.module_id);
          return (
            <button
              type="button"
              key={module.module_id}
              disabled={module.availability !== "available"}
              onClick={(event) =>
                onModuleContextMenu(
                  event,
                  module.module_id,
                  module.display_name,
                )
              }
              onContextMenu={(event) =>
                onModuleContextMenu(
                  event,
                  module.module_id,
                  module.display_name,
                )
              }
              {...effectAttributes("press_feedback")}
            >
              <ModuleIcon size={17} aria-hidden="true" />
              <span>
                <strong>
                  {fixedModuleDisplayName(
                    module.module_id,
                    module.display_name,
                  )}
                </strong>
                <small>{availabilityLabel(module.availability)}</small>
              </span>
            </button>
          );
        })}
        {channels.map((channel) => (
          <div
            className="workspace-channel-sidebar-row"
            data-available={channel.availability === "available"}
            key={`channel:${channel.channel_id}`}
          >
            <Database size={17} aria-hidden="true" />
            <span>
              <strong>{channel.display_name}</strong>
              <small>
                直接渠道 · {availabilityLabel(channel.availability)}
              </small>
            </span>
          </div>
        ))}
      </div>
      <button
        className="sidebar-primary-command"
        type="button"
        onClick={onOpenFullPage}
        {...effectAttributes("press_feedback")}
      >
        打开模组管理
      </button>
    </section>
  );
}

function FullToolSurface({
  auth,
  onOpenTransfers,
  onOpenLocalFileMedia,
  onOpenStandardTasks,
  modeStatus,
  modeBusy,
  workspaces,
  workspacePage,
  serverRuntimes,
  activeTool,
  resourceManagerLaunch,
  componentCatalog,
  logoutBusy,
  errors,
  onChangeMode,
  onLogout,
  onSelectWorkspace,
  onWorkspaceDirectoryChanged,
  onRefreshWorkspaceProjection,
  onOpenComponent,
  onOpenCatalogComponent,
  onComponentContextMenu,
  onModuleContextMenu,
  forumInitialSelection,
  planningRuntime,
  planningTarget,
  onSendPlanningAnalysis,
  forumWorkspacePage,
  forumCapabilityRuntime,
  forumOwnerControlsEnabled,
  localServerForumPhase,
  onRefreshForumProjection,
}: Readonly<{
  auth: IdentityAuthStatus;
  modeStatus: RuntimeModeStatus;
  modeBusy: boolean;
  onOpenTransfers: () => void;
  onOpenLocalFileMedia: OpenLocalFileMedia;
  onOpenStandardTasks: () => void;
  workspaces: WorkspaceListResult;
  workspacePage: WorkspacePageDeclaration;
  serverRuntimes: AuthenticatedServerRuntimeBundle;
  activeTool: SystemToolTarget;
  resourceManagerLaunch: Readonly<{
    requestId: number;
    page: "overview" | "table" | "logic";
    indexTarget: ResourceManagerLogicIndexTargetResult | null;
  }>;
  componentCatalog: ComponentCatalogViewState;
  logoutBusy: boolean;
  errors: Readonly<{
    logout?: string;
    mode?: string;
    autostart?: string;
    component?: string;
  }>;
  onChangeMode: (mode: RuntimeMode) => Promise<boolean>;
  onLogout: () => Promise<void>;
  onSelectWorkspace: (
    workspaceId: string,
    forceReload?: boolean,
  ) => Promise<void>;
  onWorkspaceDirectoryChanged: (workspaces: WorkspaceListResult) => void;
  onRefreshWorkspaceProjection: (workspaceId: string) => Promise<void>;
  onOpenComponent: (
    item: ComponentCatalogItem,
    instanceId?: string | null,
    createNew?: boolean,
  ) => void;
  onOpenCatalogComponent: (
    componentId: string,
    instanceId?: string | null,
    createNew?: boolean,
    viewportStyleId?: string | null,
  ) => Promise<ComponentCatalogOpenResult>;
  onComponentContextMenu: (
    event: ReactMouseEvent<HTMLButtonElement>,
    item: ComponentCatalogItem,
  ) => void;
  onModuleContextMenu: (
    event: ReactMouseEvent<HTMLButtonElement>,
    moduleId: string,
    label: string,
  ) => void;
  forumInitialSelection: Readonly<{
    boardId: string;
    threadId: string;
  }> | null;
  planningRuntime: PlanningRuntimePort | null;
  planningTarget: PlanningOpenTarget | undefined;
  onSendPlanningAnalysis: (text: string) => Promise<boolean>;
  forumWorkspacePage: WorkspacePageDeclaration | null;
  forumCapabilityRuntime: WorkspaceCapabilityRuntimePort;
  forumOwnerControlsEnabled: boolean;
  localServerForumPhase: LocalServerPageAuthorityState["phase"];
  onRefreshForumProjection: (workspaceId: string) => Promise<void>;
}>) {
  const currentForumAvailable = workspaceForumAvailable(forumWorkspacePage);
  if (
    activeTool === "forum" &&
    forumWorkspacePage !== null &&
    currentForumAvailable
  ) {
    if (auth.person_id === null || auth.person_id === undefined) {
      return <p role="alert">请先完成身份认证后再打开服务器论坛。</p>;
    }
    return (
      <RemoteForumView
        personId={auth.person_id}
        workspaceId={forumWorkspacePage.workspace_id}
        onProjectionRefresh={onRefreshForumProjection}
        capabilityRuntime={forumCapabilityRuntime}
        ownerRuntime={serverRuntimes.forumOwner}
        initialBoardId={forumInitialSelection?.boardId ?? null}
        initialThreadId={forumInitialSelection?.threadId ?? null}
        ownerControlsEnabled={forumOwnerControlsEnabled}
      />
    );
  }
  if (activeTool === "forum" && workspacePage.kind === "local_personal") {
    return (
      <section className="system-surface empty-system-surface" role="status">
        {localServerForumPhase === "loading" ? (
          <LoaderCircle className="spin" size={28} aria-hidden="true" />
        ) : (
          <MessageSquareText size={28} aria-hidden="true" />
        )}
        <h1>论坛</h1>
        <p>
          {localServerForumPhase === "loading"
            ? "正在读取本机服务器论坛。"
            : "开放服务器或加入服务器后可用"}
        </p>
      </section>
    );
  }
  if (activeTool === "jobs") {
    return (
      <SystemJobStatusView
        runtimeScope={serverRuntimes.runtimeScope}
        localTaskWorkspaceId={auth.personal_workspace_id ?? null}
        localTaskOwnerScope={serverRuntimes.identityScope}
        presentation="full"
      />
    );
  }
  if (activeTool === "llm_jobs" || activeTool === "notifications") {
    return (
      <SystemJobStatusView
        runtimeScope={serverRuntimes.runtimeScope}
        localTaskWorkspaceId={auth.personal_workspace_id ?? null}
        localTaskOwnerScope={serverRuntimes.identityScope}
        presentation="full"
      />
    );
  }
  if (activeTool === "server_control" && workspacePage.kind === "server") {
    return (
      <section>
      <WorkspaceMemberList runtime={serverRuntimes.roster}
        source={{ kind: "server", workspaceId: workspacePage.workspace_id, localHost: false }} />
      <ServerAuthorizationPanel
        runtime={serverRuntimes.remoteAuthorization(workspacePage.workspace_id)}
      />
      </section>
    );
  }
  if (
    workspacePage.kind !== "local_personal" &&
    activeTool !== "profile" &&
    activeTool !== "workspaces" &&
    activeTool !== "mods" &&
    activeTool !== "planner"
  ) {
    return (
      <section className="system-surface remote-workspace-full" role="status">
        <PanelsTopLeft size={28} aria-hidden="true" />
        <h1>{workspacePage.display_name}</h1>
        <p>当前页面由远端工作区声明，本地功能与数据不会在此工作区中加载。</p>
      </section>
    );
  }
  if (activeTool === "server_control") {
    return (
      <ServerControlView
        presentation="full"
        rosterRuntime={serverRuntimes.roster}
        personalWorkspaceId={workspacePage.workspace_id}
        serverRuntime={serverRuntimes.serverControl}
        authorizationRuntime={serverRuntimes.localAuthorization}
        personalRuntime={serverRuntimes.personalDeviceControl}
        networkRuntime={serverRuntimes.interconnectNetwork}
        initializationRuntime={serverRuntimes.serverInitialization}
        initialPage="server"
        modeChangeBusy={modeBusy}
        onEnableServerMode={() =>
          onChangeMode(modeStatus.mode === "server" ? "server" : "hybrid")
        }
        onWorkspaceProjectionRefresh={onRefreshWorkspaceProjection}
      />
    );
  }
  if (activeTool === "mods") {
    const modules = workspaceCatalogModules(workspacePage).filter((module) =>
      moduleVisibleInCatalog(module.module_id),
    );
    const channels = workspacePage.channels ?? [];
    return (
      <section className="system-surface" aria-labelledby="modules-title">
        <h1 id="modules-title">模组</h1>
        <div className="component-launchers">
          {modules.map((module) => {
            const ModuleIcon = iconForModuleId(module.module_id);
            return (
              <button
                type="button"
                key={module.module_id}
                disabled={module.availability !== "available"}
                onClick={(event) =>
                  onModuleContextMenu(
                    event,
                    module.module_id,
                    module.display_name,
                  )
                }
                onContextMenu={(event) =>
                  onModuleContextMenu(
                    event,
                    module.module_id,
                    module.display_name,
                  )
                }
                {...effectAttributes("press_feedback")}
              >
                <ModuleIcon size={18} aria-hidden="true" />
                {fixedModuleDisplayName(module.module_id, module.display_name)}
              </button>
            );
          })}
        </div>
        {channels.length === 0 ? null : (
          <section
            className="workspace-channel-catalog"
            aria-labelledby="workspace-channels-title"
          >
            <header>
              <div>
                <h2 id="workspace-channels-title">直接渠道</h2>
                <p>仅显示当前工作区和当前角色获准使用的渠道</p>
              </div>
              <span>{channels.length}</span>
            </header>
            <div className="workspace-channel-list">
              {channels.map((channel) => (
                <div
                  data-available={channel.availability === "available"}
                  key={channel.channel_id}
                >
                  <Database size={18} aria-hidden="true" />
                  <span>
                    <strong>{channel.display_name}</strong>
                    <small>{availabilityLabel(channel.availability)}</small>
                  </span>
                  <code>{channel.channel_id}</code>
                </div>
              ))}
            </div>
          </section>
        )}
      </section>
    );
  }
  if (activeTool === "mod_store") {
    return (
      <ModStorePanel
        onRefreshInstalledWorkspace={() => {
          if (
            workspacePage.kind !== "local_personal" ||
            workspacePage.workspace_id !== auth.personal_workspace_id
          ) {
            return Promise.reject(
              new Error("mod_store.local_workspace_projection_required"),
            );
          }
          return onRefreshWorkspaceProjection(workspacePage.workspace_id);
        }}
      />
    );
  }
  if (activeTool === "planner") {
    return planningRuntime === null ? (
      <p role="status">计划仅在本机个人工作区可用。</p>
    ) : (
      <PlanningPage
        key={planningRuntime.scopeKey}
        runtime={planningRuntime}
        onSendAnalysis={onSendPlanningAnalysis}
        {...(planningTarget === undefined
          ? {}
          : { initialTarget: planningTarget })}
      />
    );
  }
  if (activeTool === "vision_control") {
    return <VisionControlPage />;
  }
  if (!systemToolAvailable(activeTool, modeStatus.capability_policy)) {
    return (
      <section className="system-surface empty-system-surface" role="status">
        <PanelsTopLeft size={28} strokeWidth={1.6} aria-hidden="true" />
        <h1>当前模式未启用此工作面</h1>
      </section>
    );
  }
  if (activeTool === "profile") {
    return (
      <section className="system-surface" aria-labelledby="profile-title">
        <h1 className="visually-hidden" id="profile-title">
          个人信息
        </h1>
        {auth.person_id === null || auth.person_id === undefined ? (
          <p role="alert">当前身份不可用。</p>
        ) : (
          <ProfilePage
            personId={auth.person_id}
            defaultDisplayName={auth.display_name ?? ""}
          />
        )}
        <button
          className="surface-command"
          type="button"
          disabled={logoutBusy}
          onClick={() => void onLogout()}
          {...effectAttributes("press_feedback")}
        >
          <LogOut size={16} aria-hidden="true" />
          退出当前身份
        </button>
        {errors.logout === undefined ? null : (
          <p className="surface-error" role="alert">
            {errors.logout}
          </p>
        )}
      </section>
    );
  }
  if (activeTool === "workspaces") {
    return (
      <WorkspaceManagementView
        authorizationRuntimeForWorkspace={serverRuntimes.remoteAuthorization}
        workspaces={workspaces}
        workspacePage={workspacePage}
        workspaceClientAvailable={modeStatus.capability_policy.workspace_client}
        personalHostingAvailable={
          modeStatus.capability_policy.personal_device_service
        }
        onDirectoryChanged={onWorkspaceDirectoryChanged}
        onSelectWorkspace={onSelectWorkspace}
        runtime={serverRuntimes.workspaceInterconnect}
      />
    );
  }
  if (activeTool === "components") {
    return (
      <section className="system-surface" aria-labelledby="components-title">
        <header className="component-catalog-heading">
          <div>
            <h1 id="components-title">组件</h1>
            <p>当前工作区声明并由组件注册器确认的功能单元</p>
          </div>
          <span>{componentCatalog.items.length} 个组件</span>
        </header>
        <ComponentCatalogLaunchers
          state={componentCatalog}
          onOpen={onOpenComponent}
          onContextMenu={onComponentContextMenu}
        />
        {errors.component === undefined ? null : (
          <p className="surface-error" role="alert">
            {errors.component}
          </p>
        )}
      </section>
    );
  }
  if (
    activeTool === "resource_manager" &&
    typeof auth.personal_workspace_id === "string"
  ) {
    return (
      <ResourceManagerView
        key={`resource-manager:${resourceManagerLaunch.requestId}`}
        workspaceId={auth.personal_workspace_id}
        ownerId={auth.person_id ?? null}
        initialPage={resourceManagerLaunch.page}
        initialIndexTarget={resourceManagerLaunch.indexTarget}
        onOpenComponent={onOpenCatalogComponent}
        onOpenStandardTasks={onOpenStandardTasks}
      />
    );
  }
  if (activeTool === "downloads") {
    return <TransferCenterView workspace={workspacePage} personId={auth.person_id ?? null}
      personalWorkspaceId={auth.personal_workspace_id ?? null} workspaces={workspaces}
      serverControlRuntime={serverRuntimes.serverControl} runtimeScope={serverRuntimes.runtimeScope} />;
  }
  const empty = emptyState(activeTool);
  const EmptyIcon = empty.icon;
  return (
    <section className="system-surface empty-system-surface" aria-live="polite">
      <EmptyIcon size={28} strokeWidth={1.6} aria-hidden="true" />
      <h1>{empty.title}</h1>
      <p>{empty.message}</p>
    </section>
  );
}

export function localServerForumOwnerControlsAvailable(
  shellWorkspacePage: WorkspacePageDeclaration,
  serverWorkspacePage: WorkspacePageDeclaration | null,
): boolean {
  return (
    shellWorkspacePage.kind === "local_personal" &&
    workspaceForumAvailable(serverWorkspacePage)
  );
}

export function resolveSettingsSection(
  section: SettingsSection,
  beichenSettingsAvailable = true,
): SettingsSection {
  if (!beichenSettingsAvailable && section === "beichen") return "general";
  return section;
}

type FrameworkSettingsSection = Exclude<SettingsSection, "beichen">;

const frameworkSettingsNavigation: ReadonlyArray<{
  section: FrameworkSettingsSection;
  label: string;
  description: string;
  icon: Icon;
}> = [
  {
    section: "maintenance",
    label: "版本维护",
    description: "本地更新、冷备份与完整回退",
    icon: PackageOpen,
  },
  {
    section: "dependencies",
    label: "依赖",
    description: "检查记录与可选环境补全",
    icon: ListChecks,
  },
  {
    section: "general",
    label: "常规",
    description: "运行、启动与窗口行为",
    icon: Settings2,
  },
  {
    section: "appearance",
    label: "外观",
    description: "桌面与框架的全局外观",
    icon: Sparkles,
  },
  {
    section: "conversation_stickers",
    label: "对话用表情库",
    description: "非北辰中枢用",
    icon: Smile,
  },
  {
    section: "registry",
    label: "能力注册表",
    description: "统一管理模块、组件与渠道的北辰暴露范围",
    icon: Blocks,
  },
  {
    section: "live2d",
    label: "北辰中枢扩展",
    description: "AI 形象与自动语音唤醒",
    icon: Monitor,
  },
  {
    section: "pixel_room",
    label: "像素房间",
    description: "房间开关、色调与成员状态",
    icon: House,
  },
  {
    section: "llm",
    label: "LLM 工作台",
    description: "模型、并发与上下文设置",
    icon: BrainCircuit,
  },
];

function isFrameworkSettingsSection(
  section: SettingsSection,
): section is FrameworkSettingsSection {
  return section !== "beichen";
}

function SettingsContent({
  section,
  personId,
  assistantName,
  personalWorkspaceId,
  modeStatus,
  autostart,
  closePreference,
  visualPreferences,
  modeBusy,
  autostartBusy,
  closePreferenceBusy,
  closePreferenceError,
  errors,
  onChangeMode,
  onChangeAutostart,
  onChangeClosePreference,
  onChangeVisualPreferences,
  onLoadBeichenFrontend,
  onRefreshAiAppearance,
  onSelectSection,
  onPrepareMaintenanceExit,
}: Readonly<{
  section: SettingsSection;
  personId: string | null;
  assistantName: string;
  personalWorkspaceId: string | null;
  modeStatus: RuntimeModeStatus;
  autostart: DesktopAutostartStatus | null;
  closePreference: DesktopClosePreference | null;
  visualPreferences: VisualPreferences;
  modeBusy: boolean;
  autostartBusy: boolean;
  closePreferenceBusy: boolean;
  closePreferenceError: string | null;
  errors: Readonly<{ mode?: string; autostart?: string }>;
  onChangeMode: (mode: RuntimeMode) => Promise<boolean>;
  onChangeAutostart: (enabled: boolean) => Promise<boolean>;
  onChangeClosePreference: (behavior: DesktopCloseBehavior) => Promise<boolean>;
  onChangeVisualPreferences: (preferences: VisualPreferences) => void;
  onLoadBeichenFrontend: () => Promise<string>;
  onRefreshAiAppearance: () => Promise<void> | void;
  onSelectSection: (section: SettingsSection) => void;
  onPrepareMaintenanceExit: () => Promise<void>;
}>) {
  const beichenSettingsAvailable =
    modeStatus.capability_policy.personal_beichen;
  const [draftMode, setDraftMode] = useState<RuntimeMode>(modeStatus.mode);
  const [draftAutostart, setDraftAutostart] = useState(
    autostart?.enabled ?? false,
  );
  const [draftCloseBehavior, setDraftCloseBehavior] =
    useState<DesktopCloseBehavior>(closePreference?.behavior ?? "ask");
  const [draftReduceMotion, setDraftReduceMotion] = useState(
    visualPreferences.reduceMotion,
  );
  const [saving, setSaving] = useState(false);
  const [saveNotice, setSaveNotice] = useState<string | null>(null);
  const [beichenToolbarTarget, setBeichenToolbarTarget] =
    useState<HTMLDivElement | null>(null);

  useEffect(() => {
    setDraftMode(modeStatus.mode);
  }, [modeStatus.mode]);
  useEffect(() => {
    setDraftAutostart(autostart?.enabled ?? false);
  }, [autostart?.enabled]);
  useEffect(() => {
    setDraftCloseBehavior(closePreference?.behavior ?? "ask");
  }, [closePreference?.behavior]);
  useEffect(() => {
    setDraftReduceMotion(visualPreferences.reduceMotion);
  }, [visualPreferences.reduceMotion]);

  const settingsDirty =
    draftMode !== modeStatus.mode ||
    draftAutostart !== (autostart?.enabled ?? false) ||
    draftCloseBehavior !== (closePreference?.behavior ?? "ask") ||
    draftReduceMotion !== visualPreferences.reduceMotion;

  async function saveFrameworkSettings() {
    if (!settingsDirty || saving) return;
    setSaving(true);
    setSaveNotice(null);
    try {
      let saved = true;
      if (draftMode !== modeStatus.mode) {
        saved = (await onChangeMode(draftMode)) && saved;
      }
      if (autostart !== null && draftAutostart !== autostart.enabled) {
        saved = (await onChangeAutostart(draftAutostart)) && saved;
      }
      if (draftCloseBehavior !== (closePreference?.behavior ?? "ask")) {
        saved = (await onChangeClosePreference(draftCloseBehavior)) && saved;
      }
      if (draftReduceMotion !== visualPreferences.reduceMotion) {
        onChangeVisualPreferences({
          ...visualPreferences,
          reduceMotion: draftReduceMotion,
        });
      }
      setSaveNotice(saved ? "设置已保存" : "部分设置未保存，请检查错误提示");
    } catch {
      setSaveNotice("保存未完成，部分设置可能已生效。请核对当前设置后再试。");
    } finally {
      setSaving(false);
    }
  }

  useEffect(() => {
    const next = resolveSettingsSection(section, beichenSettingsAvailable);
    if (next !== section) onSelectSection(next);
  }, [beichenSettingsAvailable, onSelectSection, section]);

  return (
    <section className="settings-content" aria-label="易辰框架设置" onClickCapture={(event) => {
      const target = event.target;
      if (!(target instanceof Element)) return;
      const button = target.closest(".settings-tabs > button, .framework-settings-nav > button, .beichen-extension-tabs > button");
      if (!button || button.getAttribute("aria-current") === "page" || button.getAttribute("aria-selected") === "true") return;
      const pending = event.currentTarget.querySelector('[data-settings-pending="true"]');
      const dirty = event.currentTarget.querySelector('[data-settings-dirty="true"]');
      if (pending || (dirty && !window.confirm("当前页面有尚未保存的修改，离开将放弃这些修改。确定继续？"))) {
        event.preventDefault();
        event.stopPropagation();
      }
    }}>
      <nav className="settings-tabs" aria-label="设置分区">
        <button
          type="button"
          title="本机能力与使用偏好"
          aria-current={
            isFrameworkSettingsSection(section) ? "page" : undefined
          }
          onClick={() => onSelectSection("general")}
          {...effectAttributes("press_feedback")}
        >
          易辰框架
        </button>
        {beichenSettingsAvailable ? (
          <button
            type="button"
            title="北辰中枢独立智能体设置"
            aria-current={section === "beichen" ? "page" : undefined}
            onClick={() => onSelectSection("beichen")}
            {...effectAttributes("press_feedback")}
          >
            北辰中枢
          </button>
        ) : null}
        <div className="settings-tab-tools" ref={setBeichenToolbarTarget} />
      </nav>
      {section === "beichen" ? (
        <BeichenSettingsPanel
          personId={personId}
          personalWorkspaceId={personalWorkspaceId}
          loadFrontend={onLoadBeichenFrontend}
          onRefreshAppearance={onRefreshAiAppearance}
          toolbarTarget={beichenToolbarTarget}
        />
      ) : (
        <div className="settings-framework-shell">
          <nav className="framework-settings-nav" aria-label="易辰框架设置页面">
            <header>
              <strong>易辰框架</strong>
              <span>本机能力与使用偏好</span>
            </header>
            {frameworkSettingsNavigation.map((item) => {
              const NavigationIcon = item.icon;
              return (
                <button
                  key={item.section}
                  type="button"
                  title={`${item.label}：${item.description}`}
                  aria-current={section === item.section ? "page" : undefined}
                  onClick={() => onSelectSection(item.section)}
                  {...effectAttributes("press_feedback")}
                >
                  <NavigationIcon size={17} aria-hidden="true" />
                  <span>
                    <strong>{item.label}</strong>
                    <small>{item.description}</small>
                  </span>
                </button>
              );
            })}
          </nav>
          <div className="framework-settings-page">
            {section === "maintenance" ? (
              <VersionMaintenanceSettings onPrepareExit={onPrepareMaintenanceExit} />
            ) : section === "dependencies" ? (
              <DependencySettings key={personId} personId={personId} />
            ) : section === "general" ? (
              <div className="settings-framework-section" data-settings-dirty={settingsDirty} data-settings-pending={saving}>
                <header className="framework-settings-page-header">
                  <div>
                    <h2>常规</h2>
                  </div>
                </header>
                <div className="settings-row">
                  <span>运行模式</span>
                  <fieldset className="mode-segments">
                    <legend className="visually-hidden">运行模式</legend>
                    {(["personal", "server", "hybrid"] as const).map((mode) => (
                      <button
                        key={mode}
                        type="button"
                        aria-pressed={draftMode === mode}
                        disabled={saving}
                        onClick={() => {
                          setDraftMode(mode);
                          setSaveNotice(null);
                        }}
                        {...effectAttributes("press_feedback")}
                      >
                        {modeLabel(mode)}
                      </button>
                    ))}
                  </fieldset>
                </div>
                {autostart === null ? null : (
                  <label className="settings-row checkbox-setting">
                    <span>开机后在后台启动易辰</span>
                    <input
                      type="checkbox"
                      checked={draftAutostart}
                      disabled={saving}
                      onChange={(event) => {
                        setDraftAutostart(event.target.checked);
                        setSaveNotice(null);
                      }}
                    />
                  </label>
                )}
                <label className="settings-row">
                  <span>关闭主窗口时</span>
                  <select
                    value={draftCloseBehavior}
                    disabled={saving || closePreferenceBusy}
                    onChange={(event) => {
                      setDraftCloseBehavior(
                        event.target.value as DesktopCloseBehavior,
                      );
                      setSaveNotice(null);
                    }}
                  >
                    <option value="ask">每次询问</option>
                    <option value="background">关闭到后台</option>
                    <option value="exit">直接退出程序</option>
                  </select>
                </label>
                <label className="settings-row checkbox-setting">
                  <span>减少动态效果</span>
                  <input
                    type="checkbox"
                    checked={draftReduceMotion}
                    disabled={saving}
                    onChange={(event) => {
                      setDraftReduceMotion(event.target.checked);
                      setSaveNotice(null);
                    }}
                  />
                </label>
                {errors.mode === undefined ? null : (
                  <p className="surface-error" role="alert">
                    {errors.mode}
                  </p>
                )}
                {errors.autostart === undefined ? null : (
                  <p className="surface-error" role="alert">
                    {errors.autostart}
                  </p>
                )}
                {closePreferenceError === null ? null : (
                  <p className="surface-error" role="alert">
                    {closePreferenceError}
                  </p>
                )}
                <footer className="framework-settings-savebar">
                  <span role="status">
                    {saveNotice ??
                      (settingsDirty ? "存在尚未保存的修改" : "当前设置已保存")}
                  </span>
                  <button
                    type="button"
                    disabled={
                      !settingsDirty ||
                      saving ||
                      modeBusy ||
                      autostartBusy ||
                      closePreferenceBusy
                    }
                    onClick={() => void saveFrameworkSettings()}
                    {...effectAttributes("press_feedback")}
                  >
                    <Save size={16} aria-hidden="true" />
                    {saving ? "正在保存" : "保存设置"}
                  </button>
                </footer>
              </div>
            ) : section === "appearance" ? (
              personId === null ? (
                <p className="surface-error" role="alert">
                  当前身份不可用，无法管理外观图片。
                </p>
              ) : (
                <VisualCustomizationSettings
                  personId={personId}
                  preferences={visualPreferences}
                  onChange={onChangeVisualPreferences}
                />
              )
            ) : section === "conversation_stickers" ? (
              <div className="settings-framework-section">
                <header className="framework-settings-page-header">
                  <h2>对话用表情库（非北辰中枢用）</h2>
                </header>
                {personId === null ? (
                  <p className="surface-error" role="alert">
                    当前身份不可用，无法管理对话用表情库。
                  </p>
                ) : (
                  <ConversationStickerManager
                    key={personId}
                    scopeKey={`conversation-sticker-library:${personId}`}
                  />
                )}
              </div>
            ) : section === "registry" ? (
              <CapabilityRegistryView key={personId} personId={personId} />
            ) : section === "live2d" ? (
              personId === null ? (
                <p className="surface-error" role="alert">
                  当前身份不可用，无法管理 AI 形象。
                </p>
              ) : (
                <BeichenExtensionSettings personId={personId} assistantName={assistantName} />
              )
            ) : section === "pixel_room" ? (
              personId === null ? (
                <p className="surface-error" role="alert">
                  当前身份不可用，无法管理像素房间。
                </p>
              ) : (
                <PixelRoomSettingsPanel personId={personId} />
              )
            ) : (
              <LlmWorkbenchSettingsPanel />
            )}
          </div>
        </div>
      )}
    </section>
  );
}

function surfaceLabel(target: SystemToolTarget): string {
  if (target === "notebook") return "笔记本";
  if (target === "multimedia") return "多媒体";
  if (target === "settings") return "易辰设置";
  if (target === "profile") return "个人信息";
  if (target === "workspaces") return "工作区";
  if (target === "notifications" || target === "llm_jobs") {
    return "系统作业状态";
  }
  return (
    primaryTools.concat(systemTools).find((item) => item.target === target)
      ?.label ?? "易辰"
  );
}

function moduleIdForTool(target: SystemToolTarget): string | null {
  switch (target) {
    case "notebook":
      return "system.notebook";
    case "multimedia":
      return "system.multimedia";
    case "browser":
      return "system.browser";
    case "vision_control":
      return "system.vision_control";
    case "components":
      return "system.component_catalog";
    case "planner":
      return "system.planning";
    case "pixel_room":
      return null;
    case "resource_manager":
      return "system.resource_manager";
    case "downloads":
      return "system.download_center";
    case "local_files":
      return "system.local_file_manager";
    case "forum":
      return "server.forum";
    case "mods":
      return null;
    case "mod_store":
      return "system.mod_store";
    case "llm_jobs":
      return "system.job_center";
    case "jobs":
      return "system.job_center";
    case "ai":
      return "system.ai_floating";
    case "profile":
      return "system.profile";
    case "workspaces":
      return "system.workspaces";
    case "server_control":
      return null;
    case "settings":
      return "system.settings";
    case "live2d":
      return null;
    case "notifications":
      return "system.job_center";
  }
}

function toolForModuleId(moduleId: string): SystemToolTarget | null {
  if (moduleId === "server.local_files") return "local_files";
  if (
    moduleId === "system.resource_explorer" ||
    moduleId === "system.knowledge_tables"
  ) {
    return "resource_manager";
  }
  for (const target of [
    "notebook",
    "multimedia",
    "components",
    "resource_manager",
    "downloads",
    "local_files",
    "forum",
    "mod_store",
    "jobs",
    "llm_jobs",
    "vision_control",
    "planner",
  ] as const) {
    if (moduleIdForTool(target) === moduleId) return target;
  }
  return null;
}

function iconForModuleId(moduleId: string): Icon {
  switch (moduleId) {
    case "system.notebook":
      return BookOpen;
    case "system.multimedia":
      return Music2;
    case "system.browser":
      return Globe2;
    case "system.ai_floating":
    case "server.conversation":
      return Bot;
    case "system.component_catalog":
      return Blocks;
    case "system.resource_manager":
    case "system.knowledge_tables":
    case "system.resource_explorer":
      return Database;
    case "system.download_center":
      return Download;
    case "system.local_file_manager":
    case "server.local_files":
      return Folder;
    case "system.job_center":
      return Activity;
    case "system.pixel_room":
    case "server.pixel_room":
      return House;
    case "system.vision_control":
      return Camera;
    case "system.planning":
      return ListChecks;
    case "server.forum":
      return MessageSquareText;
    default:
      return PackageOpen;
  }
}

function iconForComponentRef(iconRef: string): Icon {
  switch (iconRef) {
    case "icon.journal":
      return BookOpen;
    case "icon.music":
      return Music2;
    default:
      return Blocks;
  }
}

function fixedModuleDisplayName(moduleId: string, fallback: string): string {
  if (moduleId === "system.browser") return "浏览器";
  if (moduleId === "system.ai_floating" || moduleId === "server.conversation") {
    return "对话";
  }
  return fallback;
}

function moduleVisibleInCatalog(moduleId: string): boolean {
  return ![
    "system.planning",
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

export function workspaceCatalogModules(
  page: WorkspacePageDeclaration,
): ReadonlyArray<WorkspaceFixedModuleDeclaration> {
  const pixelRoomModules = page.fixed_modules.filter(
    (module) =>
      module.module_id === "system.pixel_room" ||
      module.module_id === "server.pixel_room",
  );
  if (pixelRoomModules.length === 0) {
    return [...page.fixed_modules, localPixelRoomModule];
  }
  if (pixelRoomModules.length === 1) return page.fixed_modules;
  const preferred =
    pixelRoomModules.find(
      (module) => module.module_id === "server.pixel_room",
    ) ?? pixelRoomModules[0];
  return page.fixed_modules.filter(
    (module) =>
      (module.module_id !== "system.pixel_room" &&
        module.module_id !== "server.pixel_room") ||
      module === preferred,
  );
}

function workspaceToolAvailable(
  target: SystemToolTarget,
  page: WorkspacePageDeclaration,
): boolean {
  if (
    target === "notifications" ||
    target === "llm_jobs" ||
    target === "jobs" ||
    target === "settings"
  ) {
    return true;
  }
  if (target === "ai") return true;
  if (target === "planner") return page.kind === "local_personal";
  if (target === "pixel_room") return true;
  if (target === "local_files") return localFilesSourceAvailable(page);
  if (target === "server_control") return page.kind === "local_personal";
  if (target === "live2d" || target === "vision_control")
    return page.kind === "local_personal";
  if (target === "components" && page.components.length > 0) return true;
  if (target === "forum") return true;
  if (target === "mods") {
    return (
      page.fixed_modules.some(
        (module) =>
          moduleVisibleInCatalog(module.module_id) &&
          module.availability === "available",
      ) ||
      (page.channels ?? []).some(
        (channel) => channel.availability === "available",
      )
    );
  }
  const moduleId = moduleIdForTool(target);
  return (
    moduleId !== null &&
    page.fixed_modules.some(
      (module) =>
        canonicalWorkspaceModuleId(module.module_id) === moduleId &&
        module.availability === "available",
    )
  );
}

function workspaceForumAvailable(
  page: WorkspacePageDeclaration | null,
): page is WorkspacePageDeclaration {
  return (
    page !== null &&
    page.kind === "server" &&
    page.fixed_modules.some(
      (module) =>
        module.module_id === "server.forum" &&
        module.kind === "forum" &&
        module.availability === "available" &&
        module.service_mode === "workspace_service",
    )
  );
}

function canonicalWorkspaceModuleId(moduleId: string): string {
  return moduleId === "system.resource_explorer" ||
    moduleId === "system.knowledge_tables"
    ? "system.resource_manager"
    : moduleId;
}

function workspaceConnectionLabel(state: string): string {
  switch (state) {
    case "local":
      return "本机";
    case "connected":
      return "已连接";
    case "connecting":
    case "resolving":
    case "authenticating":
      return "连接中";
    case "session_expired":
      return "会话过期";
    case "fingerprint_changed":
      return "指纹变化";
    case "membership_required":
      return "需加入";
    case "blocked":
      return "已阻止";
    case "unavailable":
      return "不可用";
    default:
      return "未连接";
  }
}

export function workspaceSubtitle(
  workspace: WorkspaceListResult["entries"][number],
  currentLabel = false,
): string {
  return [
    currentLabel && workspace.is_current
      ? "当前工作区"
      : workspaceConnectionLabel(workspace.connection_state),
    workspace.kind === "server" ? workspaceCachedRoleLabel(workspace) : null,
    workspace.public_description,
  ]
    .filter(Boolean)
    .join(" · ");
}

function workspaceCachedRoleLabel(
  workspace: WorkspaceListResult["entries"][number],
): string {
  if (workspace.cached_role_display_name) {
    return workspace.cached_role_display_name;
  }
  if (workspace.cached_role === "owner") return "所有者";
  if (workspace.cached_role === "core_administrator") return "核心管理员";
  if (workspace.cached_role === "member") return "普通用户";
  return "角色待同步";
}

function availabilityLabel(state: string): string {
  switch (state) {
    case "available":
      return "可用";
    case "blocked":
      return "已阻止";
    case "incompatible":
      return "不兼容";
    default:
      return "缺失";
  }
}

function modeLabel(mode: RuntimeMode): string {
  return mode === "personal" ? "个人" : mode === "server" ? "服务器" : "混合";
}

function emptyState(target: SystemToolTarget): {
  title: string;
  message: string;
  icon: Icon;
} {
  if (target === "browser") {
    return { title: "浏览器", message: "浏览器模块尚未加载", icon: Globe2 };
  }
  if (target === "components") {
    return { title: "组件", message: "当前没有已注册组件", icon: Blocks };
  }
  if (target === "vision_control") {
    return { title: "视觉模块", message: "模块尚未加载", icon: Camera };
  }
  return { title: "对话", message: "选择联系人或服务器公共聊天室", icon: Bot };
}

function isFullPageTarget(target: SystemToolTarget): target is FullPageTarget {
  return (
    target === "profile" ||
    target === "workspaces" ||
    target === "server_control" ||
    target === "components" ||
    target === "resource_manager" ||
    target === "jobs" ||
    target === "downloads" ||
    target === "forum" ||
    target === "mods" ||
    target === "mod_store" ||
    target === "llm_jobs" ||
    target === "settings" ||
    target === "notifications" ||
    target === "vision_control"
  );
}

function sidebarSummary(target: SystemToolTarget): {
  title: string;
  message: string;
  icon: Icon;
} {
  switch (target) {
    case "resource_manager":
      return {
        title: "资源管理器",
        message: "管理本地资源凭证",
        icon: Database,
      };
    case "jobs":
      return {
        title: "系统作业状态",
        message: "查看持续作业、LLM 状态与提醒",
        icon: Activity,
      };
    case "downloads":
      return {
        title: "上传与下载",
        message: "查看统一传输任务",
        icon: Download,
      };
    case "local_files":
      return { title: "文件", message: "当前来源的文件", icon: Folder };
    case "forum":
      return {
        title: "论坛",
        message: "查看服务器最新帖子",
        icon: MessageSquareText,
      };
    case "mods":
      return {
        title: "模组",
        message: "管理当前工作区提供的模组目录",
        icon: PackageOpen,
      };
    case "vision_control":
      return {
        title: "视觉模块",
        message: "桌面视觉感知与快捷截图",
        icon: Camera,
      };
    case "mod_store":
      return {
        title: "仓库",
        message: "浏览和管理当前工作区可用模组",
        icon: PackageOpen,
      };
    case "llm_jobs":
      return {
        title: "系统作业状态",
        message: "查看持续作业、LLM 状态与提醒",
        icon: Activity,
      };
    default:
      return {
        title: surfaceLabel(target),
        message: "选择一个可用操作",
        icon: PanelsTopLeft,
      };
  }
}
