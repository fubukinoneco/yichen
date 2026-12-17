import {
  type Dispatch,
  useCallback,
  useEffect,
  useReducer,
  useRef,
  useState,
} from "react";
import { preparePersonalModuleExit } from "../platform/personal-module-lifecycle.js";
import { ExitPreparationRecovery } from "./exit-preparation-recovery.js";
import { desktopUpdateRuntime, type AvailableUpdate } from "../platform/desktop-update-runtime.js";
import { confirmMultimediaNativeOwnerReleased } from "../platform/multimedia-runtime.js";

import type {
  ActivityContextEnvelope,
  ActivityObjectRef,
  ComponentInstanceControlAction,
  ComponentViewBinding,
  ConfirmationBinding,
  ConversationAttachmentMetadataV1,
  DesktopCloseBehavior,
  DesktopCloseDecision,
  DesktopClosePreference,
  IdentityAuthStatus,
  IdentityCreateRequest,
  IdentityImportRequest,
  IdentityLoginRequest,
  RuntimeMode,
  SystemFilePickerRequest,
  SystemFilePickerSelection,
  WorkspaceListResult,
} from "../../../../.tmp/yichen-contracts/index.js";
import {
  createAiDraftAttachmentMutations,
  discardOwnedAiDraftAttachment,
  findAiDraftAttachment,
  saveReceivedAiAttachment,
} from "../ai/ai-attachment-actions.js";
import {
  AI_INTERACTION_FEEDBACK_MAX_LENGTH,
  type AiAttachmentMediaKind,
  type AiConversationAttachment,
  type AiConversationBlock,
  type AiConversationInteractionTarget,
  type AiConversationMessage,
  type AiConversationProgress,
  type AiConversationReasoning,
  type AiFloatingAction,
  hasAiAttachmentCapacity,
  isWholeNativeHistoryBody,
  normalizeConversationBlocks,
} from "../ai/ai-floating-state.js";
import { prepareAiConversationActivityContext } from "../ai/conversation-activity-context.js";
import { planningAnalysisCanSend } from "../ai/planning-analysis-submission.js";
import {
  DESKTOP_CONVERSATION_SESSION_ID,
  desktopConversationHistoryScope,
} from "../ai/conversation-history-scope.js";
import {
  checkedConversationSessionReceipt,
  conversationSessionMutationId,
  conversationSessionResultUnknown,
  nativeConversationDirectory,
  type ConversationSessionMutation,
  type ConversationSessionRef,
} from "../platform/conversation-session-runtime.js";
import { createConversationVisibilityRegistry } from "../ai/conversation-view-visibility.js";
import { componentBindingCompensations } from "../components/component-binding-compensation.js";
import {
  type ComponentCatalogOpenResult,
  resolveComponentWindowViewportStyle,
} from "../components/component-catalog-model.js";
import {
  disposeAllComponentInstanceResources,
  disposeComponentInstanceResources,
} from "../components/component-instance-resource-owner.js";
import {
  commitPendingComponentProjectionRemoval,
  restoreComponentLayoutProjections,
} from "../components/component-layout-restoration.js";
import { runComponentProjectionTransition } from "../components/component-projection-handoff.js";
import {
  authErrorMessage,
  isIdentityLogoutRevokedFailure,
  readIdentityLogoutRecovery,
  readLockedIdentityRecovery,
} from "../core/auth-view.js";
import {
  exitPreparationErrorText,
  maintenanceActivityInProgressText,
  requiresShutdownConfirmation,
  systemActivityReadErrors,
} from "../core/exit-view.js";
import { executeRevisionedWrite } from "../core/revisioned-write.js";
import {
  componentInstanceCapacityErrorText,
  runtimeErrorText,
} from "../core/runtime-error-text.js";
import type { VisualPreferences } from "../design/visual-preferences.js";
import { recordYichenDiagnostic } from "../diagnostics/yichen-diagnostics.js";
import {
  AiAvatarConversationActionGate,
  DESKTOP_PET_ACTION_CUES,
  gateAiAvatarSettingsByRuntime,
  loadAiAvatarSettings,
  publishActiveVrm3dAction,
  routeAiAvatarConversationUpdate,
  withAiAvatarControlContext,
} from "../modules/ai-avatar/index.js";
import {
  createVisionControlPollLifecycle,
  isVisionControlSentinelRequest,
  isVisionControlSentinelSession,
  VISION_CONTROL_SENTINEL_REQUEST_PREFIX,
} from "../modules/vision-control/active-poll.js";
import {
  buildVisionControlActiveRequest,
  buildVisionControlUserPrefix,
} from "../modules/vision-control/prompt-contract.js";
import {
  stopUnavailableVisionObservation,
  useVisionControlSentinel,
} from "../modules/vision-control/sentinel.js";
import {
  defaultVisionControlSettings,
  disableVisionControlForUnavailableTarget,
  loadVisionControlSettings,
  saveVisionControlSettings,
  type VisionControlSettings,
  visionControlStorageKey,
} from "../modules/vision-control/settings.js";
import { publishNotification } from "../notifications/notification-center.js";
import { retryBeichenHistoryLoad } from "../platform/beichen-history-retry.js";
import {
  loadNewBeichenHistoryMessages,
  startBeichenHistorySync,
} from "../platform/beichen-history-sync.js";
import {
  beichenRuntime,
  loadBeichenSettingsFrontendUrl,
  readScopedBeichenRuntimeMode,
  stableBeichenErrorCode,
} from "../platform/beichen-runtime.js";
import {
  createTerminalDeliveryAcknowledger,
  listenForDesktopForeground,
  startBeichenTerminalCatchUp,
  watchVisibleNativeTerminal,
} from "../platform/beichen-terminal-catch-up.js";
import { componentRuntime } from "../platform/component-runtime.js";
import {
  desktopLayout,
  desktopLayoutIdForWorkspace,
} from "../platform/desktop-layout.js";
import { desktopLifecycle } from "../platform/desktop-lifecycle";
import { publishDesktopPetSurfaceAction } from "../platform/desktop-pet-surface-runtime.js";
import { desktopRuntime } from "../platform/desktop-runtime";
import { identityRuntime } from "../platform/identity-runtime";
import { DesktopRuntimeError } from "../platform/ipc-client.js";
import { listenForNativeWindowClose } from "../platform/native-window-close.js";
import type { RemoteWorkspaceConnectionState } from "../platform/remote-capability-runtime.js";
import { remoteComponentRuntime } from "../platform/remote-component-runtime.js";
import {
  type BeichenOutboundNotification,
  type FrontendRuntimeEvent,
  replayBeichenTerminalDeliveries,
  subscribeRuntimeEvents,
} from "../platform/runtime-events";
import { runtimeMode } from "../platform/runtime-mode";
import { visualPreferencesStorage } from "../platform/visual-preferences-storage.js";
import { workspaceInterconnectRuntime } from "../platform/workspace-interconnect-runtime.js";
import { workspacePageRuntime } from "../platform/workspace-page-runtime.js";
import { WorkspaceProjectionRefreshGuard } from "../platform/workspace-projection-refresh-guard.js";
import { workspaceRuntime } from "../platform/workspace-runtime.js";
import { voiceErrorCode } from "../speech/automatic-voice-controller.js";
import { nativeVoiceAdmissionFailure, stageVoiceParts, type ScopedVoiceSubmission } from "../speech/voice-submission.js";
import { VOICE_MAX_PARTS, type VoiceRecordingPart } from "../speech/voice-buffer.js";
import {
  registerDroppedSystemFiles,
  selectSystemFiles,
} from "../tools/system-file-picker.js";
import { overlappingWindowPairs } from "../windows/window-layout.js";
import {
  type WindowLifecycleOperationContext,
  windowLifecycleOperations,
} from "../windows/window-lifecycle-operation-coordinator.js";
import {
  activeDesktopWindows,
  createLayoutSnapshot,
  type DesktopWindowRecord,
  pendingComponentProjections,
  type WindowAction,
  type WindowManagerState,
  windowReducer,
  windowPresentation,
} from "../windows/window-state";
import { buildActivityContextEnvelope } from "./activity-projection.js";
import {
  type AppAction,
  type AppState,
  appReducer,
  type FullPageTarget,
  initialAppState,
  isAuthenticated,
  type SystemToolTarget,
  selectAppPhase,
  selectFailureMessage,
} from "./app-state";
import { personalBeichenWorkspaceId } from "./beichen-workspace-policy.js";
import {
  loadWorkspaceScopedLayout,
  PrivateSystemReadError,
  privateSystemReadErrorMessage,
  readPrivateSystemStage,
  switchWorkspaceProjection,
  WorkspaceProjectionExpiredError,
  WorkspaceSwitchRecoveryError,
} from "./private-system-startup.js";
import type { SettingsPopupAction } from "./settings-popup-state.js";
import { observeStartupRead, type StartupReadObserver } from "./startup-progress.js";

type BeichenConversationRuntimeObservation = Readonly<{
  personId: string;
  scope: string;
  mode: "unknown" | "normal" | "repair";
}>;

export function useAppController() {
  const [state, dispatch] = useReducer(appReducer, initialAppState);
  const latestState = useRef(state);
  latestState.current = state;
  const identityLogoutInFlight = useRef(false);
  const exitConfirmationInFlight = useRef(false);
  const aiAvatarPersonId = useRef<string | null>(null);
  const activeAiRequestId = useRef<string | null>(null);
  const aiSubmissionInFlight = useRef(new Set<string>());
  const [lockedAiDraftAttachments, setLockedAiDraftAttachments] = useState<ReadonlySet<string>>(() => new Set());
  const [aiDraftAttachmentMutations] = useState(() => createAiDraftAttachmentMutations(setLockedAiDraftAttachments));
  const quickSessionCreate = useRef<{ owner: string; operation: ConversationSessionMutation } | null>(null);
  const [aiSessionDirectoryEpoch, setAiSessionDirectoryEpoch] = useState(0);
  const [selectedConversationProjection, setSelectedConversationProjection] = useState<Readonly<{ owner: string; session: ConversationSessionRef }> | null>(null);
  const visionControlPollGeneration = useRef(0);
  const [visionControlPoll] = useState(() => createVisionControlPollLifecycle({
    readAdmission: beichenRuntime.readVisionControlPollAdmission,
    cancel: beichenRuntime.cancel,
    discard: beichenRuntime.discardAttachment,
    notify: publishNotification,
  }));
  const aiAvatarActionGate = useRef<AiAvatarConversationActionGate | null>(
    null,
  );
  if (aiAvatarActionGate.current === null) {
    aiAvatarActionGate.current = new AiAvatarConversationActionGate(
      () => {
        const personId = aiAvatarPersonId.current;
        if (personId === null)
          throw new Error("ai_avatar.identity_unavailable");
        return gateAiAvatarSettingsByRuntime(
          personId,
          loadAiAvatarSettings(personId),
        );
      },
      {
        desktop_pet: async (command) => {
          const cue = command.action.slice("desktop_pet.".length);
          if (
            !DESKTOP_PET_ACTION_CUES.includes(
              cue as (typeof DESKTOP_PET_ACTION_CUES)[number],
            )
          ) {
            return;
          }
          await publishDesktopPetSurfaceAction(
            cue as (typeof DESKTOP_PET_ACTION_CUES)[number],
          );
        },
        vrm3d: async (command) => {
          await publishActiveVrm3dAction(
            command.action as Parameters<typeof publishActiveVrm3dAction>[0],
          );
        },
      },
    );
  }
  const [closePreference, setClosePreference] =
    useState<DesktopClosePreference | null>(null);
  const [closePreferenceBusy, setClosePreferenceBusy] = useState(false);
  const [closePromptOpen, setClosePromptOpen] = useState(false);
  const [closeDecisionBusy, setCloseDecisionBusy] = useState(false);
  const [closePreferenceError, setClosePreferenceError] = useState<
    string | null
  >(null);
  const exitPlanActive = useRef(false);
  const exitRecovery = useRef(new ExitPreparationRecovery());
  const [terminalExitPending, setTerminalExitPending] = useState(false);
  const [updateExitTarget, setUpdateExitTarget] = useState<AvailableUpdate | null>(null);
  const layoutSaveInFlight = useRef<object | null>(null);
  const workspaceSwitchInFlight = useRef<{
    target: string;
    connecting: boolean;
  } | null>(null);
  const [pendingWorkspace, setPendingWorkspace] = useState<{
    name: string;
    cancel: () => void;
  } | null>(null);
  const workspaceProjectionRefreshGuard = useRef(
    new WorkspaceProjectionRefreshGuard(),
  );
  const bootstrapLoadInFlight = useRef<{
    attempt: number;
    promise: ReturnType<typeof loadBootstrapSnapshot>;
  } | null>(null);
  const privateSystemsLoadInFlight = useRef<{
    personId: string;
    attempt: number;
    epoch: number;
    promise: ReturnType<typeof loadPrivateSystemSnapshot>;
  } | null>(null);
  const nativeCloseRequest = useRef<() => void>(() => undefined);
  const resourceOwnerPersonId = useRef<string | null>(null);
  const activeAiHistoryScope = useRef<string | null>(null);
  const activeAiHistoryWorkspaceId = useRef<string | null>(null);
  const activeAiHistorySessionKey = useRef<string | null>(null);
  const outboundConversationRefresh = useRef<
    (notification: BeichenOutboundNotification) => void
  >(() => undefined);
  const outboundHistorySyncWake = useRef<(() => void) | null>(null);
  const aiHistoryReadAnchor = useRef<{
    scope: string;
    messageId: string | null;
    firstMessageId: string | null;
    cotEnabled: boolean;
  } | null>(null);
  const terminalInboxWake = useRef<(() => void) | null>(null);
  const [acknowledgeTerminalDelivery] = useState(() => createTerminalDeliveryAcknowledger<IdentityAuthStatus>(
    (deliveryId) => beichenRuntime.acknowledgeTerminalDelivery(deliveryId),
  ));
  const beichenConversationRuntime = useRef<BeichenConversationRuntimeObservation | null>(null);
  const [beichenConversationRuntimeState, setBeichenConversationRuntimeState] =
    useState<BeichenConversationRuntimeObservation | null>(null);
  nativeCloseRequest.current = requestCloseChoice;

  useEffect(
    () => () => {
      activeAiRequestId.current = null;
      aiAvatarActionGate.current?.reset();
      disposeAllComponentInstanceResources();
    },
    [],
  );

  useEffect(() => {
    const invalidateActivePoll = () => {
      visionControlPollGeneration.current += 1;
      visionControlPoll.invalidate();
    };
    const invalidateStoredActivePoll = (event: StorageEvent) => {
      if (event.key === visionControlStorageKey) invalidateActivePoll();
    };
    window.addEventListener("vision-control:changed", invalidateActivePoll);
    window.addEventListener("storage", invalidateStoredActivePoll);
    return () => {
      invalidateActivePoll();
      window.removeEventListener(
        "vision-control:changed",
        invalidateActivePoll,
      );
      window.removeEventListener("storage", invalidateStoredActivePoll);
    };
  }, [visionControlPoll]);

  useEffect(() => {
    let disposed = false;
    let unlisten: () => void = () => undefined;
    void listenForNativeWindowClose(() => nativeCloseRequest.current()).then(
      (remove) => {
        if (disposed) remove();
        else unlisten = remove;
      },
      () => undefined,
    );
    return () => {
      disposed = true;
      unlisten();
    };
  }, []);

  useEffect(() => {
    const attempt = state.attempts.bootstrap;
    let active = true;
    let flight = bootstrapLoadInFlight.current;
    if (flight?.attempt !== attempt) {
      flight = {
        attempt,
        promise: loadBootstrapSnapshot((stage, status) => {
          if (stage === "desktop_core" || stage === "identity") {
            dispatch({ type: "startup.bootstrap_read", attempt, stage, status });
          }
        }),
      };
      bootstrapLoadInFlight.current = flight;
      void flight.promise
        .finally(() => {
          if (bootstrapLoadInFlight.current === flight) {
            bootstrapLoadInFlight.current = null;
          }
        })
        .catch(() => undefined);
    }
    void flight.promise
      .then(([health, auth]) => {
        if (active) {
          dispatch({ type: "bootstrap.ready", attempt, health, auth });
        }
      })
      .catch(() => {
        if (active) {
          dispatch({
            type: "bootstrap.failed",
            attempt,
            message: "桌面核心未连接",
          });
        }
      });
    return () => {
      active = false;
    };
  }, [state.attempts.bootstrap]);

  const cancelWorkspaceConnection = useCallback(() => {
    if (!workspaceSwitchInFlight.current?.connecting) return;
    workspaceSwitchInFlight.current = null;
    setPendingWorkspace(null);
    dispatch({ type: "command.finished", command: "workspace" });
  }, []);

  const prepareExitFor = useCallback(async (update: AvailableUpdate | null) => {
    if (exitPlanActive.current || identityLogoutInFlight.current) {
      return;
    }
    cancelWorkspaceConnection();
    exitPlanActive.current = true;
    setUpdateExitTarget(update);
    dispatch({ type: "command.started", command: "exit" });
    let hold: { release(): void } | undefined;
    let accepted = false;
    try {
      hold = await exitRecovery.current.prepare(() => preparePersonalModuleExit());
      const plan = await desktopLifecycle.exitPlan();
      const readErrors = systemActivityReadErrors(plan.activity);
      if (readErrors.length > 0) {
        exitPlanActive.current = false;
        setUpdateExitTarget(null);
        dispatch({
          type: "command.failed",
          command: "exit",
          message: readErrors.join("；"),
        });
        return;
      }
      const unfinished = requiresShutdownConfirmation(plan.activity);
      if (update !== null && unfinished) {
        exitPlanActive.current = false;
        setUpdateExitTarget(null);
        dispatch({ type: "command.failed", command: "exit", message: maintenanceActivityInProgressText });
        return;
      }
      if (!unfinished) {
        if (!exitRecovery.current.terminalPending) remoteComponentRuntime.closeAll();
        const result = await requestDesktopExit(plan.confirmation, update);
        if (!result.accepted) throw new Error("exit request rejected");
        accepted = true;
        return;
      }
      dispatch({ type: "exit.planned", plan });
    } catch (error) {
      if (exitRecovery.current.noteFailure(error)) setTerminalExitPending(true);
      exitPlanActive.current = false;
      setUpdateExitTarget(null);
      dispatch({
        type: "command.failed",
        command: "exit",
        message: exitPreparationErrorText(error),
      });
    } finally {
      exitRecovery.current.finish(hold, accepted);
    }
  }, [cancelWorkspaceConnection]);
  const prepareExit = useCallback(() => prepareExitFor(null), [prepareExitFor]);
  const prepareUpgrade = useCallback((target: AvailableUpdate) => { void prepareExitFor(target); }, [prepareExitFor]);

  const openClosePrompt = useCallback(() => {
    setClosePreferenceError(null);
    setClosePromptOpen(true);
  }, []);

  useEffect(() => {
    let active = true;
    void desktopLifecycle
      .closePreference()
      .then((preference) => {
        if (active) setClosePreference(preference);
      })
      .catch(() => {
        if (active) setClosePreferenceError("无法读取主窗口关闭设置");
      });
    return () => {
      active = false;
    };
  }, []);

  useEffect(() => {
    const attempt = state.attempts.events;
    let active = true;
    let stop: (() => void) | undefined;
    void subscribeRuntimeEvents((event) => {
      if (!active) {
        return;
      }
      if (event.type === "beichen.conversation_update") {
        if (isVisionControlSentinelRequest(event.update.request_id)) {
          visionControlPoll.acceptUpdate(event.update);
          return;
        }
        if (
          event.update.kind === "started" &&
          activeAiRequestId.current === null
        ) {
          activeAiRequestId.current = event.update.request_id;
        }
        const route = routeAiAvatarConversationUpdate(
          event.update,
          activeAiRequestId.current,
        );
        if (route.acceptByActionGate) {
          void aiAvatarActionGate.current?.accept(event.update);
        }
        if (route.clearActiveRequest) {
          activeAiRequestId.current = null;
        }
        if (route.hideFromConversationUi) return;
        if (event.update.cot_enabled !== undefined) {
          outboundHistorySyncWake.current?.();
        }
      } else if (event.type === "beichen.conversation_terminal_wake") {
        terminalInboxWake.current?.();
        return;
      } else if (event.type === "beichen.outbound_notification") {
        if (isVisionControlSentinelSession(event.notification.session_id)) {
          visionControlPoll.acceptOutbound(event.notification);
          return;
        }
        outboundConversationRefresh.current(event.notification);
        return;
      }
      handleRuntimeEvent(event, dispatch, prepareExit, openClosePrompt);
    })
      .then((unsubscribe) => {
        if (active) {
          stop = unsubscribe;
          dispatch({ type: "events.ready", attempt });
        } else {
          unsubscribe();
        }
      })
      .catch(() => {
        if (active) {
          dispatch({
            type: "events.failed",
            attempt,
            message: "桌面事件通道未连接",
          });
        }
      });
    return () => {
      active = false;
      stop?.();
    };
  }, [openClosePrompt, prepareExit, state.attempts.events, visionControlPoll]);

  const authenticatedStatus =
    state.auth.status === "ready" && isAuthenticated(state.auth.value)
      ? state.auth.value
      : null;
  const nextAiAvatarPersonId = authenticatedStatus?.person_id ?? null;
  desktopLayout.bindOwner(nextAiAvatarPersonId);
  remoteComponentRuntime.bindContext(
    nextAiAvatarPersonId,
    state.privateSystems.status === "ready"
      ? state.privateSystems.value.workspacePage
      : null,
  );
  if (aiAvatarPersonId.current !== nextAiAvatarPersonId) {
    aiAvatarPersonId.current = nextAiAvatarPersonId;
    activeAiRequestId.current = null;
    aiAvatarActionGate.current.reset();
  }

  useEffect(() => {
    const nextPersonId = authenticatedStatus?.person_id ?? null;
    if (
      resourceOwnerPersonId.current !== null &&
      resourceOwnerPersonId.current !== nextPersonId
    ) {
      disposeAllComponentInstanceResources();
    }
    resourceOwnerPersonId.current = nextPersonId;
  }, [authenticatedStatus]);

  useEffect(() => {
    if (authenticatedStatus === null) {
      return;
    }
    const personId = authenticatedStatus.person_id;
    if (personId === null || personId === undefined) {
      dispatch({
        type: "private.failed",
        attempt: state.attempts.privateSystems,
        message: privateSystemReadErrorMessage(
          new PrivateSystemReadError("identity_context"),
        ),
      });
      return;
    }
    const attempt = state.attempts.privateSystems;
    const epoch = workspaceProjectionRefreshGuard.current.captureEpoch();
    const isCurrent = () =>
      workspaceProjectionRefreshGuard.current.isCurrentEpoch(epoch);
    let active = true;
    dispatch({ type: "private.loading", attempt });
    let flight = privateSystemsLoadInFlight.current;
    if (
      flight?.personId !== personId ||
      flight.attempt !== attempt ||
      flight.epoch !== epoch
    ) {
      flight = {
        personId,
        attempt,
        epoch,
        promise: loadPrivateSystemSnapshot(personId, isCurrent, (stage, status) => {
          if (stage !== "desktop_core" && stage !== "identity" && isCurrent()) {
            dispatch({ type: "startup.private_read", attempt, stage, status });
          }
        }),
      };
      privateSystemsLoadInFlight.current = flight;
      void flight.promise
        .finally(() => {
          if (privateSystemsLoadInFlight.current === flight) {
            privateSystemsLoadInFlight.current = null;
          }
        })
        .catch(() => undefined);
    }
    void flight.promise
      .then(
        ([mode, visualPreferences, { workspaces, workspacePage, layout }]) => {
          if (active && isCurrent()) {
            dispatch({
              type: "private.ready",
              attempt,
              mode,
              autostart: null,
              visualPreferences,
              layout,
              workspaces,
              workspacePage,
            });
          }
        },
      )
      .catch((cause: unknown) => {
        if (active && isCurrent()) {
          dispatch({
            type: "private.failed",
            attempt,
            message: privateSystemReadErrorMessage(cause),
          });
        }
      });
    return () => {
      active = false;
    };
  }, [authenticatedStatus, state.attempts.privateSystems]);

  const privateSystemsReady = state.privateSystems.status === "ready";
  useEffect(() => {
    if (authenticatedStatus === null || !privateSystemsReady) return;
    let active = true;
    const attempt = state.attempts.privateSystems;
    void desktopLifecycle.autostartStatus().then((autostart) => {
      const current = latestState.current;
      if (active && current.attempts.privateSystems === attempt &&
          current.privateSystems.status === "ready" &&
          current.privateSystems.value.autostart === null) {
        dispatch({ type: "autostart.changed", autostart });
      }
    }, () => undefined);
    return () => { active = false; };
  }, [authenticatedStatus, privateSystemsReady, state.attempts.privateSystems]);

  const authenticate = useCallback((auth: IdentityAuthStatus) => {
    workspaceProjectionRefreshGuard.current.invalidateAll();
    workspaceSwitchInFlight.current = null;
    setPendingWorkspace(null);
    layoutSaveInFlight.current = null;
    desktopLayout.bindOwner(
      isAuthenticated(auth) ? (auth.person_id ?? null) : null,
      true,
    );
    remoteComponentRuntime.bindContext(
      isAuthenticated(auth) ? (auth.person_id ?? null) : null,
      null,
      true,
    );
    dispatch({ type: "auth.changed", auth });
  }, []);

  const recoverIdentityInitialization = useCallback(
    async (code: string, isCurrentRequest: () => boolean) => {
      const epoch = workspaceProjectionRefreshGuard.current.captureEpoch();
      const isCurrent = () =>
        isCurrentRequest() &&
        workspaceProjectionRefreshGuard.current.isCurrentEpoch(epoch) &&
        latestState.current.auth.status === "ready" &&
        latestState.current.auth.value.phase === "locked";
      const recovery = await readLockedIdentityRecovery(
        code,
        () => identityRuntime.status(),
        isCurrent,
      );
      if (recovery.status !== "ready") return recovery;
      if (!isCurrent()) return { status: "obsolete" as const };
      dispatch({ type: "auth.changed", auth: recovery.identity });
      return recovery;
    },
    [],
  );

  useEffect(() => {
    if (
      state.privateSystems.status !== "ready" ||
      authenticatedStatus === null ||
      workspaceSwitchInFlight.current?.connecting === false
    )
      return;
    const page = state.privateSystems.value.workspacePage;
    desktopLayout.remember(
      createLayoutSnapshot(
        state.windowManager,
        desktopLayoutIdForWorkspace(
          page.workspace_id,
          page.kind === "local_personal",
        ),
      ),
    );
  }, [authenticatedStatus, state.privateSystems, state.windowManager]);
  const selectSystemTool = useCallback((target: Exclude<SystemToolTarget, "settings">) => {
    dispatch({ type: "desktop.tool_selected", target });
  }, []);
  const dispatchSettings = useCallback((action: SettingsPopupAction) => {
    dispatch({ type: "desktop.settings", action });
  }, []);
  const updateWorkspaceDirectory = useCallback(
    (workspaces: WorkspaceListResult) => {
      dispatch({ type: "workspace.directory_changed", workspaces });
    },
    [],
  );
  const refreshWorkspaceProjection = useCallback(
    async (workspaceId: string) => {
      const ticket = workspaceProjectionRefreshGuard.current.begin(workspaceId);
      const workspaces = await workspaceRuntime.list();
      if (!workspaceProjectionRefreshGuard.current.isCurrent(ticket)) {
        return;
      }
      if (workspaces.active_workspace_id !== workspaceId) {
        dispatch({ type: "workspace.directory_changed", workspaces });
        return;
      }
      const workspacePage = await workspacePageRuntime.get(workspaceId);
      if (!workspaceProjectionRefreshGuard.current.isCurrent(ticket)) {
        return;
      }
      dispatch({
        type: "workspace.projection_refreshed",
        workspaces,
        workspacePage,
      });
    },
    [],
  );
  const closeSubpage = useCallback(() => {
    dispatch({ type: "desktop.subpage_closed" });
  }, []);
  const openSubpage = useCallback((target: FullPageTarget) => {
    dispatch({ type: "desktop.subpage_opened", target });
  }, []);
  const dispatchWindow = useCallback((action: WindowAction) => {
    const appAction = { type: "desktop.window", action } as const;
    latestState.current = appReducer(latestState.current, appAction);
    dispatch(appAction);
  }, []);
  const dispatchAi = useCallback((action: AiFloatingAction, sessionId?: string) => {
    dispatch({ type: "desktop.ai", action, ...(sessionId === undefined ? {} : { sessionId }) });
  }, []);
  const dispatchAiComposer = useCallback((action: AiFloatingAction, sessionId?: string) => {
    const appAction = { type: "desktop.ai", action, ...(sessionId === undefined ? {} : { sessionId }) } as const;
    latestState.current = appReducer(latestState.current, appAction);
    dispatch(appAction);
  }, []);
  const selectAiSession = useCallback((sessionId: string | null) => {
    const action = { type: "desktop.ai_session_selected", sessionId } as const;
    latestState.current = appReducer(latestState.current, action);
    dispatch(action);
  }, []);

  const aiWorkspaceId =
    state.privateSystems.status === "ready"
      ? personalBeichenWorkspaceId(
          state.privateSystems.value.workspacePage,
          state.privateSystems.value.mode.capability_policy.personal_beichen,
        )
      : null;
  const aiPersonId = authenticatedStatus?.person_id ?? null;
  const conversationWorkspaceId = state.privateSystems.status === "ready" ? state.privateSystems.value.workspacePage.workspace_id : null;
  const projectionOwner = aiPersonId === null || conversationWorkspaceId === null ? null : JSON.stringify([aiPersonId, conversationWorkspaceId]);
  const projectionOwnerRef = useRef(projectionOwner);
  const projectionGenerationRef = useRef(0);
  if (projectionOwnerRef.current !== projectionOwner) {
    projectionOwnerRef.current = projectionOwner;
    projectionGenerationRef.current += 1;
  }
  const projectionGeneration = projectionGenerationRef.current;
  function aiDraftAttachmentMutationKey(sessionId: string | null): string {
    return JSON.stringify([state.attempts.privateSystems, aiPersonId, aiWorkspaceId, sessionId]);
  }
  const selectConversationProjection = useCallback((session: ConversationSessionRef | null) => {
    if (projectionOwner === null || projectionGenerationRef.current !== projectionGeneration || (session !== null && session.source_workspace_id !== conversationWorkspaceId)) return;
    setSelectedConversationProjection(session === null ? null : { owner: projectionOwner, session });
    if (session === null || session.authority === "native") selectAiSession(session?.conversation_id ?? null);
  }, [projectionGeneration, projectionOwner, conversationWorkspaceId, selectAiSession]);
  const aiHistoryScope = desktopConversationHistoryScope(
    aiPersonId,
    aiWorkspaceId,
  );
  const aiSessionId = state.aiFloating.activeSessionId;
  const aiHistorySessionKey = aiHistoryScope && aiWorkspaceId && aiSessionId
    ? JSON.stringify([aiHistoryScope, aiWorkspaceId, aiSessionId])
    : null;
  const [visibleConversationScopes, setVisibleConversationScopes] = useState<
    ReadonlySet<string>
  >(() => new Set());
  const [conversationVisibility] = useState(() =>
    createConversationVisibilityRegistry(setVisibleConversationScopes),
  );
  const registerVisibleAiConversation = useCallback(
    (scope: string) => conversationVisibility.acquire(scope),
    [conversationVisibility],
  );
  const aiHistoryVisible =
    aiHistoryScope !== null && visibleConversationScopes.has(aiHistoryScope);
  const aiPageInfoScope =
    aiPersonId === null || aiWorkspaceId === null
      ? null
      : `${aiPersonId}:${aiWorkspaceId}`;
  useVisionControlSentinel(
    state.privateSystems.status === "ready",
    runVisionControlActivePoll,
  );
  useEffect(() => {
    visionControlPoll.invalidateStale();
  }, [visionControlPoll, authenticatedStatus, state.privateSystems, state.events.status, beichenConversationRuntimeState]);
  activeAiHistoryScope.current = aiHistoryScope;
  activeAiHistoryWorkspaceId.current = aiWorkspaceId;
  activeAiHistorySessionKey.current = aiHistorySessionKey;
  useEffect(() => {
    if (aiPageInfoScope === null) return;
    dispatchAi({ type: "ai.current_page_info_changed", enabled: false });
  }, [aiPageInfoScope, dispatchAi]);
  outboundConversationRefresh.current = (notification) => {
    if (
      aiHistoryScope === null ||
      aiWorkspaceId === null ||
      aiPersonId === null ||
      notification.session_id !== aiSessionId
    ) {
      return;
    }
    // The event is only a hint. Content and authorship come from owner history.
    // Closed windows catch up on opening, even if no hint was delivered.
    outboundHistorySyncWake.current?.();
  };

  useEffect(() => {
    if (aiPersonId === null || authenticatedStatus === null || state.events.status !== "ready") return;
    const isOwnerCurrent = () => {
      const auth = latestState.current.auth;
      return auth.status === "ready" && auth.value === authenticatedStatus;
    };
    const reader = startBeichenTerminalCatchUp({
      isCurrent: isOwnerCurrent,
      read: (isCurrent) => replayBeichenTerminalDeliveries((event) => {
        if (!isCurrent()) return;
        if (
          event.type === "beichen.conversation_terminal_delivery" &&
          isVisionControlSentinelSession(event.delivery.session_id)
        ) {
          visionControlPoll.acceptTerminalDelivery(event.delivery);
          void acknowledgeTerminalDelivery(authenticatedStatus, event.delivery.delivery_id, isOwnerCurrent)
            .catch(() => undefined);
          return;
        }
        handleRuntimeEvent(event, dispatch, prepareExit, openClosePrompt);
      }),
    });
    terminalInboxWake.current = reader.wake;
    const stopForeground = listenForDesktopForeground(window, document, () => {
      reader.wake();
      outboundHistorySyncWake.current?.();
    });
    return () => {
      stopForeground();
      reader.dispose();
      if (terminalInboxWake.current === reader.wake) terminalInboxWake.current = null;
    };
  }, [
    acknowledgeTerminalDelivery,
    aiPersonId,
    authenticatedStatus,
    openClosePrompt,
    prepareExit,
    state.events.status,
    visionControlPoll,
  ]);

  useEffect(() => {
    const deliveryIds = state.aiFloating.terminalDeliveryAckIds;
    if (deliveryIds.length === 0 || aiPersonId === null || authenticatedStatus === null) return;
    let active = true;
    const isOwnerCurrent = () => {
      const auth = latestState.current.auth;
      return auth.status === "ready" && auth.value === authenticatedStatus;
    };
    let retryTimer: ReturnType<typeof globalThis.setTimeout> | undefined;
    const acknowledge = async () => {
      for (const deliveryId of deliveryIds) {
        try {
          if (!active || !isOwnerCurrent()) return;
          const receipt = await acknowledgeTerminalDelivery(authenticatedStatus, deliveryId, isOwnerCurrent);
          if (receipt === null || !active || !isOwnerCurrent()) return;
          dispatchAi({
            type: receipt.acknowledged === true
              ? "ai.terminal_delivery_acknowledged"
              : "ai.terminal_delivery_not_pending",
            deliveryId,
          });
        } catch {
          if (active && isOwnerCurrent()) {
            retryTimer = globalThis.setTimeout(() => void acknowledge(), 1_000);
          }
          return;
        }
      }
    };
    void acknowledge();
    return () => {
      active = false;
      if (retryTimer !== undefined) globalThis.clearTimeout(retryTimer);
    };
  }, [acknowledgeTerminalDelivery, aiPersonId, authenticatedStatus, dispatchAi, state.aiFloating.terminalDeliveryAckIds]);
  const beichenConversationRepairMode = (() => {
    const runtime = beichenConversationRuntimeState;
    return (
      aiPersonId !== null &&
      runtime?.personId === aiPersonId &&
      runtime.mode === "repair"
    );
  })();
  const beichenConversationRichMediaEnabled = (() => {
    const runtime = beichenConversationRuntimeState;
    return (
      aiPersonId !== null &&
      runtime?.personId === aiPersonId &&
      runtime.mode === "normal"
    );
  })();
  const beichenReadyDirectoryWorkspaceId = beichenConversationRichMediaEnabled &&
    beichenConversationRuntimeState?.scope === aiHistoryScope ? aiWorkspaceId : null;
  const visibleNativeTurnPending = state.aiFloating.pendingRequestIds.length > 0;
  useEffect(() => {
    if (!aiHistoryVisible || aiHistorySessionKey === null || !beichenConversationRichMediaEnabled ||
        state.events.status !== "ready" || authenticatedStatus === null) return;
    return watchVisibleNativeTerminal({
      document,
      isCurrent: () => activeAiHistorySessionKey.current === aiHistorySessionKey &&
        latestState.current.auth.status === "ready" && latestState.current.auth.value === authenticatedStatus,
      hasPending: () => visibleNativeTurnPending && latestState.current.aiFloating.pendingRequestIds.length > 0,
      wake: () => terminalInboxWake.current?.(),
      schedule: (callback, delayMs) => {
        const timer = globalThis.setTimeout(callback, delayMs);
        return () => globalThis.clearTimeout(timer);
      },
    });
  }, [aiHistoryVisible, aiHistorySessionKey, beichenConversationRichMediaEnabled,
    state.events.status, authenticatedStatus, visibleNativeTurnPending]);

  function beichenConversationModeFor(
    personId: string | null | undefined,
  ): "unknown" | "normal" | "repair" {
    const runtime = beichenConversationRuntime.current;
    if (
      personId === null ||
      personId === undefined ||
      runtime?.personId !== personId
    ) {
      return "unknown";
    }
    return runtime.mode;
  }

  useEffect(() => {
    if (aiPersonId === null || aiHistoryScope === null) {
      beichenConversationRuntime.current = null;
      setBeichenConversationRuntimeState(null);
      return;
    }
    const personId = aiPersonId;
    let active = true;
    const isCurrent = () =>
      active && activeAiHistoryScope.current === aiHistoryScope &&
      activeAiHistoryWorkspaceId.current === aiWorkspaceId && aiAvatarPersonId.current === personId;
    const pause = (delayMs: number) =>
      new Promise<void>((resolve) => {
        globalThis.setTimeout(resolve, delayMs);
      });
    const publish = (mode: "unknown" | "normal" | "repair") => {
      if (!isCurrent()) return;
      const current = beichenConversationRuntime.current;
      if (current?.scope === aiHistoryScope && current.mode === mode) {
        return;
      }
      const next = { personId, scope: aiHistoryScope, mode } as const;
      beichenConversationRuntime.current = next;
      setBeichenConversationRuntimeState(next);
      if (mode === "repair") {
        dispatchAi({ type: "ai.repair_mode_entered" }, DESKTOP_CONVERSATION_SESSION_ID);
      }
    };
    publish("unknown");
    void (async () => {
      while (isCurrent()) {
        const mode = await readScopedBeichenRuntimeMode(personId, isCurrent, () => beichenRuntime.runtimeStatus());
        if (mode === null || !isCurrent()) return;
        publish(mode);
        await pause(1_500);
      }
    })();
    return () => {
      active = false;
      if (beichenConversationRuntime.current?.personId === personId) {
        beichenConversationRuntime.current = null;
      }
    };
  }, [aiHistoryScope, aiPersonId, aiWorkspaceId]);

  const refreshAiAppearance = useCallback(
    async (force = true, isCurrent: () => boolean = () => true) => {
      const personId = aiPersonId;
      if (
        personId === null ||
        aiAvatarPersonId.current !== personId ||
        !isCurrent()
      ) return;
      const info = await beichenRuntime.frontendEmbedInfo(force);
      if (aiAvatarPersonId.current !== personId || !isCurrent()) return;
      dispatch({
        type: "desktop.ai",
        action: {
          type: "ai.appearance_loaded",
          name: info.assistant_name ?? "北辰中枢",
          avatar: info.assistant_avatar ?? null,
        },
      });
    },
    [aiPersonId],
  );

  useEffect(() => {
    // Startup uses the cached payload when available; manual refreshes force a
    // live read so appearance changes made inside Beichen take effect.
    let active = true;
    void refreshAiAppearance(false, () => active).catch(() => undefined);
    return () => {
      active = false;
    };
  }, [refreshAiAppearance]);

  // Recover an early startup read using the already observed normal-ready state.
  useEffect(() => {
    if (!beichenConversationRichMediaEnabled) return;
    let active = true;
    void refreshAiAppearance(false, () => active).catch(() => undefined);
    return () => {
      active = false;
    };
  }, [beichenConversationRichMediaEnabled, refreshAiAppearance]);

  useEffect(() => {
    dispatchAi({ type: "ai.history_scope_changed", scope: aiPersonId });
  }, [aiPersonId, dispatchAi]);

  useEffect(() => {
    if (beichenConversationRepairMode && aiHistoryScope !== null) {
      selectAiSession(DESKTOP_CONVERSATION_SESSION_ID);
    } else if (aiSessionId === DESKTOP_CONVERSATION_SESSION_ID) {
      selectAiSession(null);
    }
  }, [beichenConversationRepairMode, aiHistoryScope, aiSessionId, selectAiSession]);

  useEffect(() => {
    aiHistoryReadAnchor.current = null;
    if (!aiHistoryVisible || aiHistorySessionKey === null || aiSessionId === null || aiWorkspaceId === null || aiPersonId === null || beichenConversationRepairMode) return;
    let active = true;
    const isCurrent = () => active && activeAiHistorySessionKey.current === aiHistorySessionKey;
    dispatchAi({ type: "ai.history_loading" }, aiSessionId);
    const pause = (delayMs: number) =>
      new Promise<void>((resolve) => {
        globalThis.setTimeout(resolve, delayMs);
      });
    void retryBeichenHistoryLoad({
      isCurrent,
      load: async () => {
        const ready = await beichenRuntime.waitForNormalReady(aiPersonId, isCurrent);
        if (ready === null || !isCurrent()) return;
        const messages = await beichenRuntime.historyMessages(aiWorkspaceId, aiSessionId);
        if (!isCurrent()) return;
        aiHistoryReadAnchor.current = {
          scope: aiHistorySessionKey,
          messageId: messages.messages.at(-1)?.message_id ?? null,
          firstMessageId: messages.messages[0]?.message_id ?? null,
          cotEnabled: messages.cot_enabled === true,
        };
        dispatchAi({
            type: "ai.history_messages_loaded",
            sessionId: aiSessionId,
            messages: messages.messages.map(fromHistoryMessage),
            nextCursor: messages.next_cursor,
            prepend: false,
            cotEnabled: messages.cot_enabled === true,
            cotTruncated: messages.cot_truncated === true,
        });
      },
      errorCode: stableBeichenErrorCode,
      reportRetry: (retryCode) => {
        // The initial reader still owns this page. Do not start a delta reader in parallel.
        if (isCurrent()) dispatchAi({ type: "ai.history_loading", retryCode }, aiSessionId);
      },
      pause,
    });
    return () => {
      active = false;
    };
  }, [aiHistoryVisible, aiHistorySessionKey, aiSessionId, aiWorkspaceId, aiPersonId, beichenConversationRepairMode, dispatchAi]);

  useEffect(() => {
    if (
      !aiHistoryVisible ||
      aiHistoryScope === null ||
      aiHistorySessionKey === null ||
      aiSessionId === null ||
      aiWorkspaceId === null ||
      aiPersonId === null ||
      state.aiFloating.historyLoading ||
      !beichenConversationRichMediaEnabled
    )
      return;
    let active = true;
    const isCurrent = () =>
      active &&
      activeAiHistorySessionKey.current === aiHistorySessionKey &&
      activeAiHistoryWorkspaceId.current === aiWorkspaceId &&
      aiAvatarPersonId.current === aiPersonId;
    const sync = startBeichenHistorySync({
      isCurrent,
      load: async () => {
        const anchor = aiHistoryReadAnchor.current;
        let cotEnabled = false;
        let cotTruncated = false;
        const messages = await loadNewBeichenHistoryMessages(
          aiWorkspaceId,
          aiSessionId,
          anchor?.scope === aiHistorySessionKey ? anchor.messageId : null,
          isCurrent,
          async (workspaceId, sessionId, cursor) => {
            const page = await beichenRuntime.historyMessages(
              workspaceId,
              sessionId,
              cursor,
            );
            cotEnabled = page.cot_enabled === true;
            cotTruncated ||= page.cot_truncated === true;
            return page;
          },
          () =>
            anchor?.scope !== aiHistorySessionKey
              ? null
              : cotEnabled !== anchor.cotEnabled
                ? anchor.firstMessageId
                : anchor.messageId,
        );
        if (messages === null || !isCurrent()) return;
        dispatchAi({
          type: "ai.history_messages_synced",
          sessionId: aiSessionId,
          messages: messages.map(fromHistoryMessage),
          cotEnabled,
          cotTruncated,
        });
        aiHistoryReadAnchor.current = {
          scope: aiHistorySessionKey,
          messageId: messages.at(-1)?.message_id ?? anchor?.messageId ?? null,
          firstMessageId:
            anchor?.scope === aiHistorySessionKey
              ? (anchor.firstMessageId ?? messages[0]?.message_id ?? null)
              : (messages[0]?.message_id ?? null),
          cotEnabled,
        };
      },
      schedule: (callback, delayMs) => {
        const timer = globalThis.setTimeout(callback, delayMs);
        return () => globalThis.clearTimeout(timer);
      },
    });
    outboundHistorySyncWake.current = sync.wake;
    return () => {
      active = false;
      if (outboundHistorySyncWake.current === sync.wake)
        outboundHistorySyncWake.current = null;
      sync.dispose();
    };
  }, [
    aiHistoryVisible,
    aiHistoryScope,
    aiHistorySessionKey,
    aiSessionId,
    aiWorkspaceId,
    aiPersonId,
    state.aiFloating.historyLoading,
    beichenConversationRichMediaEnabled,
    dispatchAi,
  ]);

  async function logout() {
    if (identityLogoutInFlight.current || exitPlanActive.current || state.busy.logout) {
      return;
    }
    identityLogoutInFlight.current = true;
    workspaceProjectionRefreshGuard.current.invalidateAll();
    const epoch = workspaceProjectionRefreshGuard.current.captureEpoch();
    const bootstrapAttempt = latestState.current.attempts.bootstrap;
    const isCurrent = () =>
      workspaceProjectionRefreshGuard.current.isCurrentEpoch(epoch) &&
      latestState.current.attempts.bootstrap === bootstrapAttempt;
    workspaceSwitchInFlight.current = null;
    setPendingWorkspace(null);
    layoutSaveInFlight.current = null;
    dispatch({ type: "command.finished", command: "workspace" });
    dispatch({ type: "command.finished", command: "layout" });
    dispatch({ type: "command.started", command: "logout" });
    let reported = false;
    let hold: { release(): void } | undefined;
    let nativeOwnerReleased = false;
    try {
      hold = await preparePersonalModuleExit("identity_logout");
      await beichenRuntime.stopVisionSession().catch(() => undefined);
      const visionSettings = loadVisionControlSettings();
      if (visionSettings.enabled || visionSettings.sentinelEnabled) {
        saveVisionControlSettings({
          ...visionSettings,
          enabled: false,
          sentinelEnabled: false,
          lastExitReason: null,
        });
        window.dispatchEvent(new Event("vision-control:changed"));
      }
      remoteComponentRuntime.closeAll();
      const auth = await identityRuntime.logout();
      if (!isAuthenticated(auth) && state.auth.status === "ready") {
        confirmMultimediaNativeOwnerReleased(state.auth.value.person_id ?? null, state.auth.value.personal_workspace_id ?? null);
        nativeOwnerReleased = true;
      }
      if (!isCurrent()) return;
      disposeAllComponentInstanceResources();
      authenticate(auth);
      dispatch({ type: "command.finished", command: "logout" });
      reported = true;
    } catch (cause) {
      if (!isCurrent()) return;
      const code = cause instanceof DesktopRuntimeError ? cause.code : "";
      const revoked = isIdentityLogoutRevokedFailure(code);
      if (revoked) {
        disposeAllComponentInstanceResources();
        desktopLayout.bindOwner(null, true);
        remoteComponentRuntime.bindContext(null, null, true);
        const invalidation: AppAction = {
          type: "auth.invalidated",
          message: authErrorMessage(code),
        };
        latestState.current = appReducer(latestState.current, invalidation);
        dispatch(invalidation);
      }
      const recovery = await readIdentityLogoutRecovery(
        code,
        () => identityRuntime.status(),
        isCurrent,
      );
      if (!isCurrent() || recovery.status === "obsolete") return;
      if (recovery.status === "ready") {
        if (!isAuthenticated(recovery.identity)) disposeAllComponentInstanceResources();
        authenticate(recovery.identity);
      }
      dispatch({
        type: "command.failed",
        command: "logout",
        message: revoked ? authErrorMessage(code) : cause instanceof Error &&
          (cause.message === "notebook.unsaved_original_source" || cause.message === "desktop.personal_modules_unsettled" || cause.message.startsWith("multimedia."))
          ? exitPreparationErrorText(cause) : "退出身份失败",
      });
      reported = true;
    } finally {
      if (!nativeOwnerReleased) hold?.release();
      identityLogoutInFlight.current = false;
      if (!reported) {
        dispatch({ type: "command.finished", command: "logout" });
      }
    }
  }

  function exitVisionControlForUnavailableTarget(): void {
    if (!disableVisionControlForUnavailableTarget()) return;
    void beichenRuntime.stopVisionSession().catch(() => undefined);
    publishNotification({
      source: "视觉模块",
      message: "捕捉目标已丢失，请重新开启视觉模块并选择目标",
      level: "warning",
      durationMs: 5_000,
    });
  }

  function runVisionControlActivePoll(
    settings: VisionControlSettings,
    targetId: string,
    observationId: string,
  ): void {
    const current = latestState.current;
    if (
      aiSubmissionInFlight.current.size > 0 ||
      current.events.status !== "ready" ||
      current.privateSystems.status !== "ready" ||
      current.privateSystems.value.workspacePage.kind !== "local_personal" ||
      !current.privateSystems.value.mode.capability_policy.personal_beichen ||
      current.auth.status !== "ready" ||
      !isAuthenticated(current.auth.value)
    ) {
      return;
    }
    const personId = current.auth.value.person_id;
    if (
      personId === null ||
      personId === undefined ||
      beichenConversationModeFor(personId) !== "normal"
    ) {
      return;
    }
    const latestSettings = loadVisionControlSettings();
    const latestTargetId =
      latestSettings.captureObject === "window"
        ? latestSettings.captureWindowId
        : latestSettings.captureDisplayId;
    if (
      !latestSettings.enabled ||
      !latestSettings.sentinelEnabled ||
      latestTargetId !== targetId ||
      latestSettings.captureObject !== settings.captureObject
    ) {
      return;
    }
    const pollGeneration = visionControlPollGeneration.current;
    const workspaceId = current.privateSystems.value.workspacePage.workspace_id;
    const auth = current.auth.value;
    const pollStillCurrent = () => {
      if (visionControlPollGeneration.current !== pollGeneration) return false;
      const candidate = latestState.current;
      if (
        candidate.events.status !== "ready" ||
        candidate.privateSystems.status !== "ready" ||
        candidate.privateSystems.value.workspacePage.kind !==
          "local_personal" ||
        candidate.privateSystems.value.workspacePage.workspace_id !==
          workspaceId ||
        !candidate.privateSystems.value.mode.capability_policy
          .personal_beichen ||
        candidate.auth.status !== "ready" ||
        !isAuthenticated(candidate.auth.value) ||
        candidate.auth.value !== auth ||
        beichenConversationModeFor(personId) !== "normal"
      ) {
        return false;
      }
      const candidateSettings = loadVisionControlSettings();
      const candidateTargetId =
        candidateSettings.captureObject === "window"
          ? candidateSettings.captureWindowId
          : candidateSettings.captureDisplayId;
      return (
        candidateSettings.enabled &&
        candidateSettings.sentinelEnabled &&
        candidateTargetId === targetId &&
        candidateSettings.captureObject === latestSettings.captureObject &&
        candidateSettings.modeName === latestSettings.modeName &&
        candidateSettings.sentinelResolution ===
          latestSettings.sentinelResolution &&
        candidateSettings.activePrompt === latestSettings.activePrompt
      );
    };
    const workspace = current.privateSystems.value.workspacePage;
    const mode = current.privateSystems.value.mode;
    visionControlPoll.run({
      requestId: () => `${VISION_CONTROL_SENTINEL_REQUEST_PREFIX}${conversationRandomHex(8)}`,
      isCurrent: pollStillCurrent,
      capture: (requestId) => beichenRuntime.stageScreenCapture(
        latestSettings.sentinelResolution,
        latestSettings.captureObject,
        targetId,
        { observationId, requestId },
      ),
      prepare: (requestId, snapshot) => {
        const prompt = buildVisionControlActiveRequest({
          enabled: true,
          activePrompt: latestSettings.activePrompt.trim()
            ? latestSettings.activePrompt
            : defaultVisionControlSettings.activePrompt,
          hasSnapshot: true,
        });
        const activityContext = buildActivityContextEnvelope(
          {
            surfaceKind: "system_surface",
            surfaceId: "system:vision_control:active_poll",
            title: "视觉模块主动轮询",
            component: null,
            scope: "system",
            moduleId: "system.vision_control",
          },
          auth,
          mode,
          [],
          null,
          { workspace_id: workspace.workspace_id, display_name: workspace.display_name },
        );
        return () => beichenRuntime.sendVisionControlPoll(
          requestId,
          observationId,
          snapshot,
          {
            ...activityContext,
            projection: {
              ...activityContext.projection,
              fields: [...activityContext.projection.fields, ...prompt.observationFields],
            },
          },
          prompt.text,
        );
      },
      targetUnavailable: (isCurrent) => stopUnavailableVisionObservation(observationId, isCurrent),
    });
  }

  async function sendAiMessage(
    text: string,
    attachments: ReadonlyArray<AiConversationAttachment>,
    activityContext: ActivityContextEnvelope,
    includeCurrentPageInfo = state.aiFloating.currentPageInfoEnabled,
    preserveComposer = false,
    expectedInteraction?: AiConversationInteractionTarget,
  ) {
    const sessionId = aiSessionId;
    let releaseDraft: (() => void) | undefined;
    if (!preserveComposer && sessionId !== null) {
      const current = latestState.current.aiFloating;
      if (current.activeSessionId !== sessionId || current.stagingAttachments ||
        attachments.length !== current.pendingAttachments.length || attachments.some((item, index) => {
          const expected = current.pendingAttachments[index];
          return expected === undefined || item.attachmentId !== expected.attachmentId || item.transferId !== expected.transferId;
        })) return false;
      const release = aiDraftAttachmentMutations.claim(aiDraftAttachmentMutationKey(sessionId));
      if (release === null) return false;
      releaseDraft = release;
    }
    try {
      return await submitAiMessage(text, attachments, activityContext, includeCurrentPageInfo, false, "conversation", preserveComposer, undefined, expectedInteraction, releaseDraft);
    } finally {
      releaseDraft?.();
    }
  }

  async function sendPlanningAnalysis(text: string, activityContext: ActivityContextEnvelope): Promise<boolean> {
    const current = latestState.current;
    const currentPerson = current.auth.status === "ready" && isAuthenticated(current.auth.value) ? current.auth.value.person_id : null;
    if (!planningAnalysisCanSend({
      personalReady: current.privateSystems.status === "ready" && current.privateSystems.value.workspacePage.kind === "local_personal" && current.privateSystems.value.mode.capability_policy.personal_beichen,
      sameIdentity: currentPerson != null && currentPerson === authenticatedStatus?.person_id && current.privateSystems.status === "ready" && state.privateSystems.status === "ready" && current.privateSystems.value.workspacePage.workspace_id === state.privateSystems.value.workspacePage.workspace_id,
      conversationMode: beichenConversationModeFor(currentPerson), submissionInFlight: aiSubmissionInFlight.current.has(JSON.stringify([currentPerson, aiWorkspaceId, current.aiFloating.activeSessionId])),
      activeRequestId: current.aiFloating.activeRequestId, pendingRequestIds: current.aiFloating.pendingRequestIds, pendingInteraction: current.aiFloating.pendingInteraction,
    })) return false;
    return submitAiMessage(text, [], activityContext, false, false, "planning_analysis");
  }

  function automaticVoiceSubmissionBusy(): boolean {
    const conversation = latestState.current.aiFloating;
    return conversation.activeRequestId !== null || conversation.pendingRequestIds.length > 0 || conversation.pendingInteraction !== null;
  }

  function isCurrentAiInteraction(target: AiConversationInteractionTarget, sessionId: string | null) {
    const current = latestState.current.aiFloating;
    return sessionId !== null && current.activeSessionId === sessionId &&
      current.pendingInteraction?.runId === target.runId &&
      current.pendingInteraction.interactionId === target.interactionId &&
      current.interactionResponseRequestId === null;
  }

  async function submitAiMessage(
    text: string,
    attachments: ReadonlyArray<AiConversationAttachment>,
    activityContext: ActivityContextEnvelope,
    includeCurrentPageInfo: boolean,
    speechInput: boolean,
    intent: "conversation" | "planning_analysis" = "conversation",
    preserveComposer = false,
    automaticVoice?: ScopedVoiceSubmission,
    expectedInteraction?: AiConversationInteractionTarget,
    onDraftTaken?: () => void,
  ): Promise<boolean> {
    if (
      state.privateSystems.status !== "ready" ||
      !state.privateSystems.value.mode.capability_policy.personal_beichen ||
      state.privateSystems.value.workspacePage.kind !== "local_personal"
    ) {
      return false;
    }
    const personId = authenticatedStatus?.person_id;
    if (personId === null || personId === undefined) return false;
    const workspaceId = state.privateSystems.value.workspacePage.workspace_id;
    const initialSession = state.aiFloating.activeSessionId;
    let submissionKey = JSON.stringify([personId, workspaceId, initialSession]);
    const sourceIsCurrent = () =>
      projectionGenerationRef.current === projectionGeneration && activeAiHistoryScope.current === personId && activeAiHistoryWorkspaceId.current === workspaceId;
    if (!sourceIsCurrent()) return false;
    if (!preserveComposer && onDraftTaken === undefined &&
      aiDraftAttachmentMutations.isLocked(aiDraftAttachmentMutationKey(initialSession))) return false;
    const checkVoiceSubmission = () => {
      if (automaticVoice === undefined) return;
      if (initialSession !== automaticVoice.sessionId || !automaticVoice.isCurrent() || !sourceIsCurrent()) {
        throw new Error("speech.capture_cancelled");
      }
      if (automaticVoiceSubmissionBusy()) throw new Error("speech.voice_send_deferred");
    };
    checkVoiceSubmission();
    const conversationMode = beichenConversationModeFor(personId);
    const repairMode = conversationMode === "repair";
    const richMediaEnabled = conversationMode === "normal";
    const pendingInteraction = automaticVoice === undefined ? state.aiFloating.pendingInteraction : null;
    if (expectedInteraction !== undefined &&
      (pendingInteraction?.runId !== expectedInteraction.runId || pendingInteraction.interactionId !== expectedInteraction.interactionId)) {
      return false;
    }
    if (pendingInteraction !== null && !isCurrentAiInteraction(pendingInteraction, initialSession)) return false;
    if (intent === "planning_analysis" && (conversationMode !== "normal" || pendingInteraction !== null)) return false;
    if (pendingInteraction?.kind === "confirmation") return false;
    if (
      pendingInteraction?.expiresAtUnixMs !== null &&
      pendingInteraction?.expiresAtUnixMs !== undefined &&
      pendingInteraction.expiresAtUnixMs <= Date.now()
    ) {
      return false;
    }
    if (!richMediaEnabled && attachments.length > 0) {
      dispatch({
        type: "desktop.ai",
        action: {
          type: "ai.request_failed",
          code: repairMode
            ? "beichen.repair_attachments_forbidden"
            : "beichen.not_ready",
        },
      });
      return false;
    }
    if (!richMediaEnabled && speechInput) {
      dispatch({
        type: "desktop.ai",
        action: {
          type: "ai.request_failed",
          code: repairMode
            ? "beichen.repair_speech_forbidden"
            : "beichen.not_ready",
        },
      });
      return false;
    }
    if (aiSubmissionInFlight.current.has(submissionKey)) {
      if (automaticVoice !== undefined) throw new Error("speech.voice_send_deferred");
      return false;
    }
    if (text.trim().length === 0 && attachments.length === 0) {
      return false;
    }
    let sessionId = initialSession;
    aiSubmissionInFlight.current.add(submissionKey);
    if (sessionId === null) {
      if (repairMode) sessionId = DESKTOP_CONVERSATION_SESSION_ID;
      else {
        const owner = JSON.stringify([personId, workspaceId]);
        const pending = quickSessionCreate.current;
        const operation: ConversationSessionMutation = pending?.owner === owner ? pending.operation : {
          kind: "create", request: {
            mutation_id: conversationSessionMutationId(),
            target: { kind: "beichen" },
            title: intent === "planning_analysis" ? "计划分析" : "新对话",
          },
        };
        const lease = { owner, operation };
        quickSessionCreate.current = lease;
        try {
          const summary = checkedConversationSessionReceipt(operation, await nativeConversationDirectory.mutate(operation));
          if (summary.session.authority !== "native" || summary.session.source_workspace_id !== workspaceId) {
            throw new Error("Native conversation creation scope mismatch");
          }
          if (quickSessionCreate.current === lease) quickSessionCreate.current = null;
          if (!sourceIsCurrent()) {
            aiSubmissionInFlight.current.delete(submissionKey);
            return false;
          }
          sessionId = summary.session.conversation_id;
          aiSubmissionInFlight.current.delete(submissionKey);
          submissionKey = JSON.stringify([personId, workspaceId, sessionId]);
          aiSubmissionInFlight.current.add(submissionKey);
          setAiSessionDirectoryEpoch((value) => value + 1);
          if (latestState.current.aiFloating.activeSessionId === null) selectConversationProjection(summary.session);
        } catch (error) {
          if (!conversationSessionResultUnknown(error) && quickSessionCreate.current === lease) quickSessionCreate.current = null;
          if (sourceIsCurrent()) dispatchAi({ type: "ai.request_failed", code: stableBeichenErrorCode(error, "beichen.conversation_session_result_unknown") });
          aiSubmissionInFlight.current.delete(submissionKey);
          return false;
        }
      }
    }
    const conversationActivityContext = prepareAiConversationActivityContext(
      activityContext,
      includeCurrentPageInfo,
    );
    const visionSettings = loadVisionControlSettings();
    const visionGeneration = visionControlPollGeneration.current;
    const visionWorkspaceId =
      state.privateSystems.value.workspacePage.workspace_id;
    const visionTargetId =
      visionSettings.captureObject === "window"
        ? visionSettings.captureWindowId
        : visionSettings.captureDisplayId;
    let visionEnabled = intent !== "planning_analysis" && pendingInteraction === null && visionSettings.enabled &&
      (!speechInput || attachments.length < VOICE_MAX_PARTS);
    if (visionEnabled && visionTargetId === null) {
      exitVisionControlForUnavailableTarget();
      visionEnabled = false;
    }
    let visibleAttachments: ReadonlyArray<AiConversationAttachment> =
      attachments;
    let contextAttachments: ReadonlyArray<AiConversationAttachment> = [];
    let voiceVisionAttachment: AiConversationAttachment | null = null;
    let contextText = visionEnabled
      ? buildVisionControlUserPrefix({
          enabled: true,
          passivePrompt: visionSettings.passivePrompt,
          hasSnapshot: false,
        })
      : "";
    // Capture and submit are scoped to the turn's original session.
    if (visionEnabled && richMediaEnabled && visionTargetId !== null) {
      try {
        const snapshotAttachment = await beichenRuntime.stageScreenCapture(
          visionSettings.conversationResolution,
          visionSettings.captureObject,
          visionTargetId,
        );
        const currentVisionSettings = loadVisionControlSettings();
        const currentVisionTargetId =
          currentVisionSettings.captureObject === "window"
            ? currentVisionSettings.captureWindowId
            : currentVisionSettings.captureDisplayId;
        const currentRuntime = latestState.current;
        const visionScopeStillCurrent =
          currentRuntime.privateSystems.status === "ready" &&
          currentRuntime.privateSystems.value.workspacePage.kind ===
            "local_personal" &&
          currentRuntime.privateSystems.value.workspacePage.workspace_id ===
            visionWorkspaceId &&
          currentRuntime.auth.status === "ready" &&
          isAuthenticated(currentRuntime.auth.value) &&
          currentRuntime.auth.value.person_id === personId &&
          beichenConversationModeFor(personId) === "normal";
        const visionContractStillCurrent =
          visionScopeStillCurrent &&
          visionControlPollGeneration.current === visionGeneration &&
          currentVisionSettings.enabled &&
          currentVisionSettings.modeName === visionSettings.modeName &&
          currentVisionSettings.captureObject ===
            visionSettings.captureObject &&
          currentVisionTargetId === visionTargetId &&
          currentVisionSettings.conversationResolution ===
            visionSettings.conversationResolution &&
          currentVisionSettings.showCaptureInConversation ===
            visionSettings.showCaptureInConversation &&
          currentVisionSettings.passivePrompt === visionSettings.passivePrompt;
        if (visionContractStillCurrent) {
          if (speechInput) voiceVisionAttachment = snapshotAttachment;
          if (visionSettings.showCaptureInConversation) {
            visibleAttachments = [snapshotAttachment, ...visibleAttachments];
          } else {
            contextAttachments = [snapshotAttachment];
          }
          contextText = buildVisionControlUserPrefix({
            enabled: true,
            passivePrompt: visionSettings.passivePrompt,
            hasSnapshot: true,
          });
        } else {
          await beichenRuntime
            .discardAttachment(snapshotAttachment.attachmentId)
            .catch(() => undefined);
          contextText = "";
        }
      } catch (error: unknown) {
        if (
          stableBeichenErrorCode(error, "beichen.capture_failed") ===
          "beichen.vision_control_target_unavailable"
        ) {
          if (visionControlPollGeneration.current === visionGeneration) {
            exitVisionControlForUnavailableTarget();
          }
          contextText = "";
        }
      }
    }
    if (!sourceIsCurrent()) {
      aiSubmissionInFlight.current.delete(submissionKey);
      if (voiceVisionAttachment !== null) await beichenRuntime.discardAttachment(voiceVisionAttachment.attachmentId).catch(() => undefined);
      return false;
    }
    try {
      checkVoiceSubmission();
    } catch (error) {
      aiSubmissionInFlight.current.delete(submissionKey);
      if (voiceVisionAttachment !== null) await beichenRuntime.discardAttachment(voiceVisionAttachment.attachmentId).catch(() => undefined);
      throw error;
    }
    const requestId = `conversation-${conversationRandomHex(8)}`;
    const requestStarted = {
      type: "ai.request_started",
      requestId,
      sessionId,
      createdAtUnixMs: Date.now(),
      text,
      attachments: visibleAttachments,
      ...(preserveComposer ? { preserveComposer: true } : {}),
      ...(pendingInteraction === null
        ? {}
        : { interactionId: pendingInteraction.interactionId }),
    } as const;
    if (onDraftTaken === undefined) dispatchAi(requestStarted);
    else {
      dispatchAiComposer(requestStarted);
      onDraftTaken();
    }
    let invokingNative = false;
    try {
      const wireAttachments = richMediaEnabled ? visibleAttachments : [];
      const wireActivityContext = richMediaEnabled && intent !== "planning_analysis"
        ? withAiAvatarControlContext(
            conversationActivityContext,
            gateAiAvatarSettingsByRuntime(
              personId,
              loadAiAvatarSettings(personId),
            ),
          )
        : conversationActivityContext;
      const wireSpeech = richMediaEnabled
        ? {
            speechInput,
            speechOutput: speechInput,
          }
        : { speechInput: false, speechOutput: false };
      const wireModelContext = richMediaEnabled
        ? { text: contextText, attachments: contextAttachments }
        : { text: "", attachments: [] };
      automaticVoice?.onRequest(requestId);
      invokingNative = true;
      const accepted =
        pendingInteraction === null
          ? await beichenRuntime.send(
              requestId,
              sessionId,
              text,
              wireAttachments,
              wireActivityContext,
              wireSpeech,
              wireModelContext,
            )
          : await beichenRuntime.respondInteraction(
              requestId,
              sessionId,
              {
                runId: pendingInteraction.runId,
                interactionId: pendingInteraction.interactionId,
                kind: "input",
              },
              text,
              wireAttachments,
              wireActivityContext,
              wireSpeech,
              wireModelContext,
            );
      if (accepted.request_id !== requestId) {
        throw new Error("Beichen request identity mismatch");
      }
      return true;
    } catch (error: unknown) {
      const admission = speechInput && invokingNative ? nativeVoiceAdmissionFailure(error instanceof DesktopRuntimeError ? error.code : "") : "rejected";
      const stableCode = stableBeichenErrorCode(
        error,
        repairMode
          ? "beichen.repair_guidance_unavailable"
          : "beichen.request_failed",
      );
      dispatch({
        type: "desktop.ai",
        action: {
          type: "ai.request_submit_failed",
          requestId,
          code: stableCode,
          ...(speechInput && (admission !== "rejected" || automaticVoice !== undefined) ? { silent: true } : {}),
          ...(preserveComposer ? { preserveComposer: true } : {}),
        },
      });
      if (speechInput) {
        if (admission === "unknown") throw new Error("speech.voice_send_unknown");
        if (voiceVisionAttachment !== null) await beichenRuntime.discardAttachment(voiceVisionAttachment.attachmentId).catch(() => undefined);
        if (admission === "deferred" && automaticVoice !== undefined) throw new Error("speech.voice_send_deferred");
      }
      return false;
    } finally {
      aiSubmissionInFlight.current.delete(submissionKey);
    }
  }

  async function respondAiInteraction(
    decision: "accepted" | "rejected" | "cancelled",
    activityContext: ActivityContextEnvelope,
    includeCurrentPageInfo: boolean,
    expectedInteraction: AiConversationInteractionTarget,
    decisionFeedback = "",
  ) {
    const pending = state.aiFloating.pendingInteraction;
    const sessionId = state.aiFloating.activeSessionId;
    const submissionKey = JSON.stringify([aiPersonId, aiWorkspaceId, sessionId]);
    const feedback = decisionFeedback.trim();
    if (
      pending === null ||
      pending.runId !== expectedInteraction.runId ||
      pending.interactionId !== expectedInteraction.interactionId ||
      !isCurrentAiInteraction(expectedInteraction, sessionId) ||
      (pending.expiresAtUnixMs !== null &&
        pending.expiresAtUnixMs <= Date.now()) ||
      (pending.kind === "input" && decision !== "cancelled") ||
      (feedback.length > 0 && (decision === "cancelled" || Array.from(feedback).length > AI_INTERACTION_FEEDBACK_MAX_LENGTH)) ||
      aiSubmissionInFlight.current.has(submissionKey) ||
      state.privateSystems.status !== "ready" ||
      !state.privateSystems.value.mode.capability_policy.personal_beichen ||
      state.privateSystems.value.workspacePage.kind !== "local_personal"
    ) {
      return;
    }
    const personId = authenticatedStatus?.person_id;
    if (personId === null || personId === undefined) return;
    if (sessionId === null ||
      projectionGenerationRef.current !== projectionGeneration ||
      activeAiHistoryScope.current !== personId ||
      activeAiHistoryWorkspaceId.current !== state.privateSystems.value.workspacePage.workspace_id) return;
    const decisionLabel = decision === "accepted" ? "确认执行" : decision === "rejected" ? "拒绝执行" : "取消任务";
    const requestId = `conversation-${conversationRandomHex(8)}`;
    aiSubmissionInFlight.current.add(submissionKey);
    dispatch({
      type: "desktop.ai",
      action: {
        type: "ai.request_started",
        requestId,
        sessionId,
        createdAtUnixMs: Date.now(),
        text: feedback ? `${decisionLabel}：${feedback}` : decisionLabel,
        attachments: [],
        preserveComposer: true,
        interactionId: pending.interactionId,
      },
    });
    try {
      const accepted = await beichenRuntime.respondInteraction(
        requestId,
        sessionId,
        {
          runId: pending.runId,
          interactionId: pending.interactionId,
          kind: pending.kind,
          decision,
          ...(feedback ? { decisionFeedback: feedback } : {}),
        },
        "",
        [],
        prepareAiConversationActivityContext(
          activityContext,
          includeCurrentPageInfo,
        ),
      );
      if (accepted.request_id !== requestId) {
        throw new Error("Beichen interaction identity mismatch");
      }
    } catch (error: unknown) {
      dispatch({
        type: "desktop.ai",
        action: {
          type: "ai.request_submit_failed",
          requestId,
          preserveComposer: true,
          code: stableBeichenErrorCode(error, "beichen.request_failed"),
        },
      });
    } finally {
      aiSubmissionInFlight.current.delete(submissionKey);
    }
  }

  async function sendAiVoice(
    wav: Uint8Array,
    durationMs: number,
    activityContext: ActivityContextEnvelope,
    includeCurrentPageInfo = state.aiFloating.currentPageInfoEnabled,
    parts?: ReadonlyArray<VoiceRecordingPart>,
    automaticVoice?: ScopedVoiceSubmission,
  ) {
    const isCurrent = () => activeAiHistorySessionKey.current === aiHistorySessionKey &&
      activeAiHistoryScope.current === aiHistoryScope && aiAvatarPersonId.current === aiPersonId &&
      (automaticVoice === undefined || (automaticVoice.sessionId === aiSessionId && automaticVoice.isCurrent()));
    if (!isCurrent()) throw new Error("speech.capture_cancelled");
    if (automaticVoice !== undefined && (automaticVoiceSubmissionBusy() ||
      aiSubmissionInFlight.current.has(JSON.stringify([aiPersonId, aiWorkspaceId, aiSessionId])))) {
      throw new Error("speech.voice_send_deferred");
    }
    const conversationMode = beichenConversationModeFor(aiPersonId);
    if (conversationMode !== "normal") {
      if (automaticVoice === undefined) dispatch({
        type: "desktop.ai",
        action: {
          type: "ai.request_failed",
          code:
            conversationMode === "repair"
              ? "beichen.repair_speech_forbidden"
              : "beichen.not_ready",
        },
      });
      throw new Error("speech.voice_send_failed");
    }
    let staged: ReadonlyArray<AiConversationAttachment> = [];
    try {
      const attachments = await stageVoiceParts(parts ?? [{ wav, durationMs }], {
        stage: beichenRuntime.stageVoice,
        discard: (attachment) => beichenRuntime.discardAttachment(attachment.attachmentId),
        isCurrent,
      });
      staged = attachments;
      if (!isCurrent()) throw new Error("speech.capture_cancelled");
      const acceptedMode = beichenConversationModeFor(aiPersonId);
      if (acceptedMode !== "normal") {
        if (automaticVoice === undefined) dispatch({
          type: "desktop.ai",
          action: {
            type: "ai.request_failed",
            code:
              acceptedMode === "repair"
                ? "beichen.repair_speech_forbidden"
                : "beichen.not_ready",
          },
        });
        throw new Error("speech.voice_send_failed");
      }
      const accepted = await submitAiMessage(
        "",
        attachments,
        activityContext,
        includeCurrentPageInfo,
        true,
        "conversation",
        automaticVoice !== undefined,
        automaticVoice,
      );
      if (!accepted) throw new Error("speech.voice_send_failed");
    } catch (error: unknown) {
      const code = voiceErrorCode(error);
      // Native may already own the staged paths after an ambiguous response.
      if (code === "speech.voice_send_unknown") throw error;
      for (const attachment of staged) await beichenRuntime.discardAttachment(attachment.attachmentId).catch(() => undefined);
      if (code === "speech.capture_cancelled" || code === "speech.voice_send_deferred") throw error;
      if (automaticVoice !== undefined && error instanceof DesktopRuntimeError && nativeVoiceAdmissionFailure(error.code) === "deferred") {
        throw new Error("speech.voice_send_deferred");
      }
      const failedMode = beichenConversationModeFor(aiPersonId);
      if (automaticVoice === undefined && isCurrent()) dispatch({
        type: "desktop.ai",
        action: {
          type: "ai.request_failed",
          code:
            failedMode === "repair"
              ? "beichen.repair_speech_forbidden"
              : failedMode === "normal"
                ? "beichen.voice_capture_failed"
                : "beichen.not_ready",
        },
      });
      throw new Error("speech.voice_send_failed");
    }
  }

  async function loadOlderAiMessages() {
    const historyScope = aiHistorySessionKey;
    const personId = aiPersonId;
    const sessionId = aiSessionId;
    const cursor = state.aiFloating.messagesCursor;
    if (
      aiWorkspaceId === null ||
      sessionId === null ||
      historyScope === null ||
      personId === null ||
      cursor === null ||
      state.aiFloating.historyLoading
    ) {
      return;
    }
    dispatchAi({ type: "ai.history_loading" });
    try {
      const ready = await beichenRuntime.waitForNormalReady(
        personId,
        () => activeAiHistorySessionKey.current === historyScope,
      );
      if (ready === null || activeAiHistorySessionKey.current !== historyScope)
        return;
      const result = await beichenRuntime.historyMessages(
        aiWorkspaceId,
        sessionId,
        cursor,
      );
      if (activeAiHistorySessionKey.current !== historyScope) return;
      const anchor = aiHistoryReadAnchor.current;
      if (anchor?.scope === historyScope) {
        aiHistoryReadAnchor.current = {
          ...anchor,
          firstMessageId:
            result.messages[0]?.message_id ?? anchor.firstMessageId,
        };
      }
      dispatchAi({
        type: "ai.history_messages_loaded",
        sessionId,
        messages: result.messages.map(fromHistoryMessage),
        nextCursor: result.next_cursor,
        prepend: true,
        cotEnabled: result.cot_enabled === true,
        cotTruncated: result.cot_truncated === true,
      });
    } catch (error: unknown) {
      if (activeAiHistorySessionKey.current !== historyScope) return;
      dispatchAi({
        type: "ai.history_failed",
        code: stableBeichenErrorCode(error),
      });
    }
  }

  async function pickAiAttachments(kind: AiAttachmentMediaKind) {
    const current = latestState.current.aiFloating;
    if (current.activeSessionId !== aiSessionId || projectionGenerationRef.current !== projectionGeneration ||
      aiDraftAttachmentMutations.isLocked(aiDraftAttachmentMutationKey(aiSessionId))) return;
    const conversationMode = beichenConversationModeFor(aiPersonId);
    if (conversationMode !== "normal") {
      dispatchAiAttachmentError(
        conversationMode === "repair"
          ? "beichen.repair_attachments_forbidden"
          : "beichen.not_ready",
      );
      return;
    }
    if (current.stagingAttachments) {
      return;
    }
    if (
      !hasAiAttachmentCapacity(current.pendingAttachments.length, 1)
    ) {
      dispatchAiAttachmentError("beichen.attachment_limit_exceeded");
      return;
    }
    dispatchAiComposer({ type: "ai.attachments_staging_started" }, aiSessionId ?? undefined);
    try {
      const selection = await selectSystemFiles(
        aiAttachmentPickerRequest(kind),
      );
      if (selection.status === "selected") {
        await stageAiSelection(selection, false);
      } else if (aiAvatarPersonId.current === aiPersonId) {
        dispatchAi({ type: "ai.attachments_staged", attachments: [] }, aiSessionId ?? undefined);
      }
    } catch {
      const failedMode = beichenConversationModeFor(aiPersonId);
      dispatchAiAttachmentError(
        failedMode === "repair"
          ? "beichen.repair_attachments_forbidden"
          : failedMode === "normal"
            ? "beichen.attachment_stage_failed"
            : "beichen.not_ready",
      );
    }
  }

  async function pasteAiImage(image: File) {
    const sessionId = aiSessionId;
    const sourceCurrent = () => aiAvatarPersonId.current === aiPersonId && projectionGenerationRef.current === projectionGeneration &&
      activeAiHistoryScope.current === aiHistoryScope && activeAiHistoryWorkspaceId.current === aiWorkspaceId;
    const current = latestState.current.aiFloating;
    if (sessionId === null || !sourceCurrent() || current.activeSessionId !== sessionId || current.stagingAttachments ||
      aiDraftAttachmentMutations.isLocked(aiDraftAttachmentMutationKey(sessionId)) ||
      !hasAiAttachmentCapacity(current.pendingAttachments.length, 1) || beichenConversationModeFor(aiPersonId) !== "normal") return;
    dispatchAiComposer({ type: "ai.attachments_staging_started" }, sessionId);
    try {
      const attachment = await beichenRuntime.stagePastedImage(image, sessionId);
      if (!sourceCurrent() || beichenConversationModeFor(aiPersonId) !== "normal") {
        if (aiAvatarPersonId.current === aiPersonId) {
          void beichenRuntime.discardAttachment(attachment.attachmentId).catch(() => undefined);
          dispatchAi({ type: "ai.attachments_staged", attachments: [] }, sessionId);
        }
        return;
      }
      dispatchAi({ type: "ai.attachments_staged", attachments: [attachment] }, sessionId);
    } catch (cause) {
      if (sourceCurrent()) dispatchAiAttachmentError(stableBeichenErrorCode(cause, "beichen.attachment_stage_failed"));
    }
  }

  async function dropAiAttachments(paths: ReadonlyArray<string>) {
    const current = latestState.current.aiFloating;
    if (current.activeSessionId !== aiSessionId || projectionGenerationRef.current !== projectionGeneration ||
      aiDraftAttachmentMutations.isLocked(aiDraftAttachmentMutationKey(aiSessionId))) return;
    const conversationMode = beichenConversationModeFor(aiPersonId);
    if (conversationMode !== "normal") {
      dispatchAiAttachmentError(
        conversationMode === "repair"
          ? "beichen.repair_attachments_forbidden"
          : "beichen.not_ready",
      );
      return;
    }
    if (paths.length === 0 || current.stagingAttachments) {
      return;
    }
    if (
      !hasAiAttachmentCapacity(
        current.pendingAttachments.length,
        paths.length,
      )
    ) {
      dispatchAiAttachmentError("beichen.attachment_limit_exceeded");
      return;
    }
    dispatchAiComposer({ type: "ai.attachments_staging_started" }, aiSessionId ?? undefined);
    try {
      const selection = await registerDroppedSystemFiles(
        aiAttachmentPickerRequest("file"),
        paths,
      );
      await stageAiSelection(selection, false);
    } catch {
      const failedMode = beichenConversationModeFor(aiPersonId);
      dispatchAiAttachmentError(
        failedMode === "repair"
          ? "beichen.repair_attachments_forbidden"
          : failedMode === "normal"
            ? "beichen.attachment_stage_failed"
            : "beichen.not_ready",
      );
    }
  }

  async function stageAiSelection(
    selection: SystemFilePickerSelection,
    announce = true,
  ) {
    if (aiAvatarPersonId.current !== aiPersonId || projectionGenerationRef.current !== projectionGeneration) return;
    if (activeAiHistoryScope.current !== aiHistoryScope || activeAiHistoryWorkspaceId.current !== aiWorkspaceId) {
      if (aiSessionId !== null) dispatchAi({ type: "ai.attachments_staged", attachments: [] }, aiSessionId);
      return;
    }
    const conversationMode = beichenConversationModeFor(aiPersonId);
    if (conversationMode !== "normal") {
      dispatchAiAttachmentError(
        conversationMode === "repair"
          ? "beichen.repair_attachments_forbidden"
          : "beichen.not_ready",
      );
      return;
    }
    const itemRefs = selection.items.map((item) => item.item_ref);
    if (itemRefs.length === 0) {
      dispatch({
        type: "desktop.ai",
        action: { type: "ai.attachments_staged", attachments: [] },
      });
      return;
    }
    if (
      !hasAiAttachmentCapacity(
        state.aiFloating.pendingAttachments.length,
        itemRefs.length,
      )
    ) {
      dispatchAiAttachmentError("beichen.attachment_limit_exceeded");
      return;
    }
    if (announce) {
      dispatch({
        type: "desktop.ai",
        action: { type: "ai.attachments_staging_started" },
      });
    }
    const attachments = await beichenRuntime.stageAttachments(itemRefs, aiSessionId ?? undefined);
    if (activeAiHistoryScope.current !== aiHistoryScope || activeAiHistoryWorkspaceId.current !== aiWorkspaceId) {
      if (aiAvatarPersonId.current === aiPersonId) {
        for (const attachment of attachments) void beichenRuntime.discardAttachment(attachment.attachmentId).catch(() => undefined);
        if (aiSessionId !== null) dispatchAi({ type: "ai.attachments_staged", attachments: [] }, aiSessionId);
      }
      return;
    }
    if (beichenConversationModeFor(aiPersonId) !== "normal") {
      for (const attachment of attachments) void beichenRuntime.discardAttachment(attachment.attachmentId).catch(() => undefined);
      dispatchAi({ type: "ai.attachments_staged", attachments: [] }, aiSessionId ?? undefined);
      return;
    }
    dispatchAi({ type: "ai.attachments_staged", attachments }, aiSessionId ?? undefined);
  }

  async function removeAiAttachment(attachment: AiConversationAttachment) {
    const sessionId = aiSessionId;
    const sourceCurrent = () => aiAvatarPersonId.current === aiPersonId && projectionGenerationRef.current === projectionGeneration &&
      activeAiHistoryScope.current === aiHistoryScope && activeAiHistoryWorkspaceId.current === aiWorkspaceId;
    const current = latestState.current.aiFloating;
    if (aiHistoryScope === null || sessionId === null || !sourceCurrent() ||
      current.historyScope !== aiHistoryScope || current.activeSessionId !== sessionId) return;
    const release = aiDraftAttachmentMutations.claim(aiDraftAttachmentMutationKey(sessionId));
    if (release === null) return;
    try {
      const action = await discardOwnedAiDraftAttachment(beichenRuntime, current, attachment);
      if (action === null) return;
      const latest = latestState.current;
      if (latest.attempts.privateSystems !== state.attempts.privateSystems || latest.auth.status !== "ready" ||
        !isAuthenticated(latest.auth.value) || latest.auth.value.person_id !== aiPersonId ||
        latest.auth.value.personal_workspace_id !== authenticatedStatus?.personal_workspace_id) return;
      // View changes do not undo an exact release, but its failure is shown only in the original projection.
      if (action.type === "ai.attachment_discard_failed" && !sourceCurrent()) return;
      const origin = latest.aiFloating.activeSessionId === sessionId ? latest.aiFloating : latest.aiSessions.get(sessionId);
      if (origin?.historyScope === aiHistoryScope && findAiDraftAttachment(origin, attachment) !== undefined) {
        dispatchAiComposer(action, sessionId);
      }
    } finally {
      release();
    }
  }

  async function saveAiAttachment(attachment: AiConversationAttachment) {
    const action = await saveReceivedAiAttachment(beichenRuntime, attachment);
    if (action !== null && aiAvatarPersonId.current === aiPersonId) dispatchAi(action, aiSessionId ?? undefined);
  }

  function dispatchAiAttachmentError(code: string) {
    if (aiAvatarPersonId.current === aiPersonId) dispatchAi({ type: "ai.attachments_stage_failed", code }, aiSessionId ?? undefined);
  }

  async function cancelAiMessage(requestId: string) {
    if (
      state.privateSystems.status !== "ready" ||
      !state.privateSystems.value.mode.capability_policy.personal_beichen
    ) {
      return;
    }
    try {
      const result = await beichenRuntime.cancel(requestId);
      if (!result.accepted) {
        dispatch({
          type: "desktop.ai",
          action: {
            type: "ai.request_failed",
            code: "beichen.cancel_not_active",
          },
        });
      }
    } catch {
      dispatch({
        type: "desktop.ai",
        action: { type: "ai.request_failed", code: "beichen.cancel_failed" },
      });
    }
  }

  const loadBeichenFrontend = useCallback(async () => {
    return loadBeichenSettingsFrontendUrl();
  }, []);

  async function selectWorkspace(
    workspaceId: string,
    connectionState?: RemoteWorkspaceConnectionState,
    forceReload = false,
  ) {
    const current = latestState.current;
    const previous = workspaceSwitchInFlight.current;
    if (
      current.busy.logout || exitPlanActive.current ||
      (!previous?.connecting && (previous !== null || current.busy.workspace)) ||
      current.privateSystems.status !== "ready"
    ) {
      if (forceReload && current.privateSystems.status === "ready") {
        workspaceProjectionRefreshGuard.current.invalidateAll();
        disposeAllComponentInstanceResources();
        remoteComponentRuntime.bindContext(
          current.auth.status === "ready"
            ? (current.auth.value.person_id ?? null)
            : null,
          null,
          true,
        );
        dispatch({
          type: "private.failed",
          attempt: current.attempts.privateSystems,
          message: "服务器账号已更改，请重新加载工作区",
        });
      }
      return;
    }
    if (previous?.connecting) {
      if (!forceReload && previous.target === workspaceId) return;
      cancelWorkspaceConnection();
    }
    const currentWorkspaceId = current.privateSystems.value.workspacePage.workspace_id;
    if (
      currentWorkspaceId === workspaceId &&
      !forceReload &&
      !connectionState?.isPaused(workspaceId)
    )
      return;
    workspaceProjectionRefreshGuard.current.invalidateAll();
    const epoch = workspaceProjectionRefreshGuard.current.captureEpoch();
    const flight = { target: workspaceId, connecting: false };
    const isCurrent = () =>
      workspaceSwitchInFlight.current === flight &&
      workspaceProjectionRefreshGuard.current.isCurrentEpoch(epoch);
    workspaceSwitchInFlight.current = flight;
    const currentPage = current.privateSystems.value.workspacePage;
    const entry = current.privateSystems.value.workspaces.entries.find(
      (item) => item.workspace_id === workspaceId,
    );
    if (forceReload) {
      disposeAllComponentInstanceResources();
      remoteComponentRuntime.bindContext(
        current.auth.status === "ready"
          ? (current.auth.value.person_id ?? null)
          : null,
        currentPage,
        true,
      );
      desktopLayout.discardRemoteLayout(
        desktopLayoutIdForWorkspace(workspaceId, false),
      );
    } else {
      desktopLayout.remember(
        createLayoutSnapshot(
          latestState.current.windowManager,
          desktopLayoutIdForWorkspace(
            currentWorkspaceId,
            currentPage.kind === "local_personal",
          ),
        ),
      );
    }
    dispatch({ type: "command.started", command: "workspace" });
    try {
      const result = await switchWorkspaceProjection({
        currentWorkspaceId,
        targetWorkspaceId: workspaceId,
        switchWorkspace: (target) => target !== workspaceId
          ? workspaceRuntime.switchTo(target)
          : workspaceRuntime.activate(target, connectionState, {
              disconnected: entry !== undefined &&
                entry.kind !== "local_personal" && entry.connection_state !== "connected",
              isCurrent,
              setConnecting(connecting) {
                // A forced identity refresh cannot expose the old projection again.
                if (forceReload) return;
                flight.connecting = connecting;
                setPendingWorkspace(connecting ? {
                  name: entry?.display_name ?? "工作区",
                  cancel() {
                    if (isCurrent()) cancelWorkspaceConnection();
                  },
                } : null);
              },
            }),
        listWorkspaces: () => workspaceRuntime.list(),
        loadWorkspacePage: (target) => workspacePageRuntime.get(target),
        layoutIdForWorkspace: desktopLayoutIdForWorkspace,
        loadLayout: (layoutId) => desktopLayout.load(layoutId),
        isCurrent,
      });
      if (!isCurrent()) return;
      if (
        !forceReload &&
        result.workspacePage.workspace_id !== currentWorkspaceId
      ) {
        disposeAllComponentInstanceResources();
      }
      workspaceProjectionRefreshGuard.current.invalidateAll();
      const action = {
        type: "workspace.changed",
        workspaces: result.workspaces,
        workspacePage: result.workspacePage,
        layout: result.layout,
      } as const;
      latestState.current = appReducer(latestState.current, action);
      dispatch(action);
      if (result.status === "switched") {
        dispatch({ type: "command.finished", command: "workspace" });
      } else {
        dispatch({
          type: "command.failed",
          command: "workspace",
          message:
            result.status === "rolled_back"
              ? "目标工作区加载失败，已恢复原工作区"
              : "目标工作区加载失败，已同步当前实际工作区",
        });
      }
    } catch (error) {
      if (!isCurrent() || error instanceof WorkspaceProjectionExpiredError)
        return;
      if (forceReload || error instanceof WorkspaceSwitchRecoveryError) {
        dispatch({
          type: "private.failed",
          attempt: current.attempts.privateSystems,
          message: "工作区切换恢复失败，请重新加载",
        });
      }
      dispatch({
        type: "command.failed",
        command: "workspace",
        message: "无法切换到该工作区",
      });
    } finally {
      if (workspaceSwitchInFlight.current === flight) {
        workspaceSwitchInFlight.current = null;
        setPendingWorkspace(null);
      }
    }
  }

  async function changeMode(mode: RuntimeMode) {
    if (state.busy.mode || state.privateSystems.status !== "ready") {
      return false;
    }
    const workspaceId =
      state.auth.status === "ready"
        ? state.auth.value.personal_workspace_id
        : null;
    if (workspaceId === null || workspaceId === undefined) {
      return false;
    }
    dispatch({ type: "command.started", command: "mode" });
    try {
      const currentRevision = state.privateSystems.value.mode.revision;
      const write = await executeRevisionedWrite({
        origin: "page",
        precondition: {
          target_type: "runtime.mode",
          target_id: workspaceId,
          expected_revision: currentRevision,
        },
        activeEdit: null,
        knownCurrentRevision: currentRevision,
        execute: (precondition) =>
          runtimeMode.change(mode, precondition.expected_revision),
      });
      if (write.status === "conflict") {
        dispatch({
          type: "command.failed",
          command: "mode",
          message: "运行模式已变化，请刷新后重试",
        });
        return false;
      }
      const result = write.value;
      dispatch({ type: "mode.changed", mode: result.status });
      dispatch({ type: "command.finished", command: "mode" });
      return true;
    } catch {
      dispatch({
        type: "command.failed",
        command: "mode",
        message: "运行模式保存失败，请刷新后重试",
      });
      return false;
    }
  }

  async function changeAutostart(enabled: boolean) {
    if (state.busy.autostart || state.privateSystems.status !== "ready") {
      return false;
    }
    dispatch({ type: "command.started", command: "autostart" });
    try {
      const autostart = await desktopLifecycle.changeAutostart(enabled);
      dispatch({ type: "autostart.changed", autostart });
      dispatch({ type: "command.finished", command: "autostart" });
      return true;
    } catch {
      dispatch({
        type: "command.failed",
        command: "autostart",
        message: "开机启动设置失败",
      });
      return false;
    }
  }

  async function changeClosePreference(behavior: DesktopCloseBehavior) {
    if (closePreferenceBusy) return false;
    setClosePreferenceBusy(true);
    setClosePreferenceError(null);
    try {
      setClosePreference(
        await desktopLifecycle.changeClosePreference(behavior),
      );
      return true;
    } catch {
      setClosePreferenceError("主窗口关闭设置保存失败");
      return false;
    } finally {
      setClosePreferenceBusy(false);
    }
  }

  async function decideClose(
    decision: DesktopCloseDecision,
    remember: boolean,
  ) {
    if (closeDecisionBusy) return;
    setCloseDecisionBusy(true);
    setClosePreferenceError(null);
    try {
      const result = await desktopLifecycle.decideClose(decision, remember);
      if (!result.accepted) throw new Error("close decision rejected");
      setClosePreference(result.preference);
      setClosePromptOpen(false);
      if (decision === "exit") await prepareExit();
    } catch {
      setClosePreferenceError("无法执行关闭操作，请重试");
    } finally {
      setCloseDecisionBusy(false);
    }
  }

  function requestCloseChoice() {
    if (exitRecovery.current.terminalPending) {
      void prepareExit();
      return;
    }
    if (closeDecisionBusy) return;
    if (closePreference?.behavior === "background") {
      void decideClose("background", false);
      return;
    }
    if (closePreference?.behavior === "exit") {
      void decideClose("exit", false);
      return;
    }
    openClosePrompt();
  }

  function changeVisualPreferences(preferences: VisualPreferences) {
    const personId =
      state.auth.status === "ready" ? state.auth.value.person_id : null;
    if (personId === null || personId === undefined) return;
    dispatch({ type: "command.started", command: "visual" });
    try {
      visualPreferencesStorage.save(personId, preferences);
      dispatch({ type: "visual.changed", visualPreferences: preferences });
    } finally {
      dispatch({ type: "command.finished", command: "visual" });
    }
  }

  async function saveLayout(
    managerOverride?: WindowManagerState,
    failureMessage = "布局保存失败，请重新载入后再试",
    options: Readonly<{ deferEditingCommit?: boolean }> = {},
  ): Promise<number | null> {
    const current = latestState.current;
    const manager = managerOverride ?? current.windowManager;
    const explicitEditingSave =
      manager.layoutMode === "editing" &&
      (managerOverride === undefined || options.deferEditingCommit === true);
    if (
      layoutSaveInFlight.current !== null ||
      current.busy.logout ||
      current.busy.layout ||
      current.privateSystems.status !== "ready" ||
      manager.layoutEpoch !== current.windowManager.layoutEpoch ||
      (managerOverride === undefined && manager.layoutMode !== "editing")
    ) {
      return null;
    }
    if (
      explicitEditingSave &&
      manager.layoutStrategy === "magnetic" &&
      overlappingWindowPairs(activeDesktopWindows(manager)).length > 0
    ) {
      publishNotification({
        source: "桌面布局",
        message: "磁吸模式下仍有视窗重叠，布局未保存",
        level: "warning",
        durationMs: 3_000,
      });
      return null;
    }
    const page = current.privateSystems.value.workspacePage;
    const epoch = workspaceProjectionRefreshGuard.current.captureEpoch();
    const isCurrent = () =>
      workspaceProjectionRefreshGuard.current.isCurrentEpoch(epoch) &&
      latestState.current.windowManager.layoutEpoch === manager.layoutEpoch;
    const flight = {};
    layoutSaveInFlight.current = flight;
    dispatch({ type: "command.started", command: "layout" });
    try {
      const saved = await desktopLayout.save(
        createLayoutSnapshot(
          manager,
          desktopLayoutIdForWorkspace(
            page.workspace_id,
            page.kind === "local_personal",
          ),
        ),
      );
      if (!isCurrent()) return null;
      if (managerOverride === undefined && !options.deferEditingCommit) {
        dispatchWindow({
          type: "layout.save_succeeded",
          revision: saved.revision,
        });
      }
      dispatch({ type: "command.finished", command: "layout" });
      return saved.revision;
    } catch {
      if (!isCurrent()) return null;
      dispatch({
        type: "command.failed",
        command: "layout",
        message: failureMessage,
      });
      return null;
    } finally {
      if (layoutSaveInFlight.current === flight) {
        layoutSaveInFlight.current = null;
      }
    }
  }

  function openCatalogComponent(
    componentId: string,
    requestedInstanceId: string | null = null,
    createNew = false,
    requestedViewportStyleId: string | null = null,
    resourceUseId: string | null = null,
  ): Promise<ComponentCatalogOpenResult> {
    const opening = latestState.current;
    const workspaceEpoch = workspaceProjectionRefreshGuard.current.captureEpoch();
    return windowLifecycleOperations.run((lifecycle) =>
      openCatalogComponentNow(
        lifecycle,
        opening,
        workspaceEpoch,
        componentId,
        requestedInstanceId,
        createNew,
        requestedViewportStyleId,
        resourceUseId,
      ),
    );
  }

  async function openCatalogComponentNow(
    lifecycle: WindowLifecycleOperationContext,
    opening: AppState,
    workspaceEpoch: number,
    componentId: string,
    requestedInstanceId: string | null = null,
    createNew = false,
    requestedViewportStyleId: string | null = null,
    resourceUseId: string | null = null,
  ): Promise<ComponentCatalogOpenResult> {
    if (opening.busy.component || opening.privateSystems.status !== "ready") {
      return { status: "failed" };
    }
    const workspacePage = opening.privateSystems.value.workspacePage;
    const targetDesktopId = opening.windowManager.activeDesktopId;
    const openingProjectionCurrent = () => {
      const current = latestState.current;
      return (
        workspaceProjectionRefreshGuard.current.isCurrentEpoch(workspaceEpoch) &&
        current.privateSystems.status === "ready" &&
        current.privateSystems.value.workspacePage.workspace_id ===
          workspacePage.workspace_id &&
        current.windowManager.layoutEpoch === opening.windowManager.layoutEpoch &&
        current.windowManager.activeDesktopId === targetDesktopId
      );
    };
    const openingContextCurrent = () =>
      openingProjectionCurrent() &&
      workspaceSwitchInFlight.current?.connecting !== false &&
      !identityLogoutInFlight.current &&
      !exitPlanActive.current &&
      !exitRecovery.current.terminalPending;
    if (!openingContextCurrent()) return { status: "failed" };
    const assertOpeningContext = () => {
      if (!openingContextCurrent()) throw new Error("remote.request_context_changed");
    };
    const awaitPreparation = <T>(response: Promise<T>): Promise<T> =>
      workspacePage.kind === "local_personal"
        ? response
        : lifecycle.awaitRemotePreparation(response);
    const declared = workspacePage.components.find(
      (component) => component.component_id === componentId,
    );
    if (
      declared?.availability !== "available" ||
      (workspacePage.kind !== "local_personal" &&
        (declared.service_mode !== "workspace_service" ||
          resourceUseId !== null))
    ) {
      dispatch({
        type: "command.failed",
        command: "component",
        message: "当前工作区未提供此组件",
      });
      return { status: "failed" };
    }

    dispatch({ type: "command.started", command: "component" });
    let retainedInstanceId: string | null = null;
    try {
      const catalog = await awaitPreparation(componentRuntime.catalog());
      assertOpeningContext();
      const registration = catalog.components.find(
        (component) => component.component_id === componentId,
      );
      if (registration === undefined || !registration.enabled) {
        throw new Error("component registration unavailable");
      }
      const defaultViewId =
        registration.default_view_id || declared.default_view_id;
      if (resourceUseId !== null) {
        if (requestedInstanceId === null || createNew) {
          throw new Error("resource reservation projection invalid");
        }
        const selectedViewportStyle = resolveComponentWindowViewportStyle(
          registration,
          defaultViewId,
          requestedViewportStyleId,
          null,
        );
        if (selectedViewportStyle === null) {
          throw new Error("component viewport style unavailable");
        }
        const binding = await componentRuntime.activateReserved(
          resourceUseId,
          defaultViewId,
          targetDesktopId,
          selectedViewportStyle.viewport_style_id,
        );
        if (
          !openingContextCurrent() ||
          !latestState.current.windowManager.desktops.some(
            (desktop) => desktop.desktopId === targetDesktopId,
          )
        ) {
          await compensateUnmaterializedBinding(binding, componentId);
          throw new Error("component target desktop unavailable");
        }
        const projectionAction: WindowAction = {
          type: "window.component_projection_materialized",
          desktopId: targetDesktopId,
          binding,
          businessObjectRef: null,
        };
        const managerWithProjection = windowReducer(
          latestState.current.windowManager,
          projectionAction,
        );
        dispatchWindow(projectionAction);
        dispatch({ type: "command.finished", command: "component" });
        if (managerWithProjection.layoutMode !== "editing") {
          const savedRevision = await saveLayout(
            managerWithProjection,
            "组件视窗已打开，但布局尚未保存。请重新载入布局后再试。",
          );
          if (!openingProjectionCurrent()) return { status: "failed" };
          if (savedRevision === null) {
            void recordYichenDiagnostic({
              code: "component.projection_restore_deferred",
              componentId,
              instanceId: requestedInstanceId,
              causeCode: "component.layout_save_failed",
            });
          } else {
            dispatchWindow({
              type: "layout.projection_save_succeeded",
              revision: savedRevision,
            });
          }
        }
        return { status: "opened", instanceId: binding.instance_id };
      }
      const listed = await componentRuntime.list();
      assertOpeningContext();
      let instance =
        requestedInstanceId === null
          ? createNew
            ? undefined
            : listed.instances.find(
                (candidate) =>
                  candidate.component_id === componentId &&
                  candidate.workspace_id === workspacePage.workspace_id &&
                  (candidate.state === "active" ||
                    candidate.state === "suspended"),
              )
          : listed.instances.find(
              (candidate) =>
                candidate.instance_id === requestedInstanceId &&
                candidate.component_id === componentId &&
                candidate.workspace_id === workspacePage.workspace_id,
            );
      const existingInstanceState = instance?.state ?? null;
      if (requestedInstanceId !== null && instance === undefined) {
        throw new Error("component instance unavailable");
      }
      if (instance?.state === "suspended") {
        instance = (
          await componentRuntime.control(
            instance.instance_id,
            instance.revision,
            "resume",
          )
        ).instance;
        assertOpeningContext();
      }
      if (instance === undefined) {
        const created = await awaitPreparation(
          componentRuntime.create(catalog.catalog, componentId, createNew),
        );
        if (
          created.instance === null ||
          created.status === "blocked_dependency"
        ) {
          throw new Error("component dependencies unavailable");
        }
        instance = created.instance;
        retainedInstanceId = instance.instance_id;
        assertOpeningContext();
      }
      if (instance.state !== "active") {
        throw new Error("component instance is not active");
      }
      const currentProjection = latestState.current.windowManager.windows.find(
        (window) =>
          window.kind === "component_view" &&
          window.desktopId === targetDesktopId &&
          window.instanceId === instance.instance_id,
      );
      const selectedViewportStyle = resolveComponentWindowViewportStyle(
        registration,
        defaultViewId,
        requestedViewportStyleId,
        currentProjection?.kind === "component_view"
          ? currentProjection.viewportStyleId
          : null,
      );
      if (selectedViewportStyle === null) {
        throw new Error("component viewport style unavailable");
      }
      const savedProjection = pendingComponentProjections(
        latestState.current.windowManager,
        targetDesktopId,
        true,
      ).find(
        (projection) =>
          projection.instanceId === instance.instance_id &&
          projection.componentId === componentId,
      );
      if (savedProjection !== undefined) {
        const restored = await restoreComponentLayoutProjections(
          [savedProjection],
          {
            catalog: async () => catalog,
            listInstances: async () =>
              listed.instances.map((candidate) =>
                candidate.instance_id === instance.instance_id
                  ? instance
                  : candidate,
              ),
            controlInstance: (instanceId, expectedRevision) =>
              componentRuntime.control(instanceId, expectedRevision, "resume"),
            activate: (...args) => {
              assertOpeningContext();
              return awaitPreparation(componentRuntime.activate(...args));
            },
            release: (bindingId, expectedRevision) =>
              componentRuntime.release(bindingId, expectedRevision),
            transition: (ownerComponentId, instanceId, operation) =>
              runComponentProjectionTransition(
                ownerComponentId,
                instanceId,
                operation,
                {
                  preserveInstanceResources: true,
                  reason: "layout_restore",
                },
              ),
          },
        );
        const rebound = restored.restored[0];
        if (rebound !== undefined) {
          if (!openingContextCurrent()) {
            await compensateUnmaterializedBinding(rebound.binding, componentId);
            throw new Error("remote.request_context_changed");
          }
          const currentManager = latestState.current.windowManager;
          const stillPending = pendingComponentProjections(
            currentManager,
            rebound.projection.desktopId,
            true,
          ).some(
            (projection) =>
              projection.windowId === rebound.projection.windowId &&
              projection.instanceId === rebound.projection.instanceId &&
              projection.componentId === rebound.projection.componentId &&
              projection.viewId === rebound.projection.viewId &&
              projection.styleProfileRef === rebound.projection.styleProfileRef,
          );
          if (!stillPending) {
            await compensateUnmaterializedBinding(
              rebound.binding,
              rebound.projection.componentId,
            );
            throw new Error("component projection no longer pending");
          }
          dispatchWindow({
            type: "window.component_projection_materialized",
            desktopId: rebound.projection.desktopId,
            binding: rebound.binding,
          });
          dispatch({ type: "command.finished", command: "component" });
          return { status: "opened", instanceId: rebound.binding.instance_id };
        }
        if (restored.permanent.length > 0) {
          assertOpeningContext();
          const failure = restored.permanent[0];
          const cleanup = await commitPendingComponentProjectionRemoval(
            latestState.current.windowManager,
            savedProjection,
            saveLayout,
          );
          if (!openingProjectionCurrent()) throw new Error("remote.request_context_changed");
          if (cleanup.disposition !== "committed") {
            if (cleanup.disposition === "deferred") {
              void recordYichenDiagnostic({
                code: "component.projection_restore_deferred",
                componentId,
                instanceId: instance.instance_id,
                causeCode: "component.layout_save_failed",
              });
            }
            throw new Error("stale component projection cleanup failed");
          }
          dispatchWindow({
            type: "window.pending_component_projection_remove_committed",
            desktopId: savedProjection.desktopId,
            windowId: savedProjection.windowId,
            revision: cleanup.revision,
          });
          void recordYichenDiagnostic({
            code: "component.projection_restore_failed",
            componentId,
            instanceId: instance.instance_id,
            causeCode: `component.projection_restore.${failure?.reason ?? "invalid_metadata"}`,
          });
        } else {
          const failure = restored.deferred[0];
          if (failure?.orphanedBinding !== undefined) {
            await componentBindingCompensations.release(
              failure.orphanedBinding,
              (bindingId, expectedRevision) =>
                componentRuntime.release(bindingId, expectedRevision),
            );
          }
          if (failure?.reason !== "handoff_failed") {
            void recordYichenDiagnostic({
              code: "component.projection_restore_deferred",
              componentId,
              instanceId: instance.instance_id,
              causeCode: `component.projection_restore.${failure?.reason ?? "operation_failed"}`,
            });
          }
          throw new Error("component projection restoration deferred");
        }
      }
      const activate = () => {
        assertOpeningContext();
        return awaitPreparation(
          componentRuntime.activate(
            instance.instance_id,
            instance.revision,
            defaultViewId,
            targetDesktopId,
            selectedViewportStyle.viewport_style_id,
          ),
        );
      };
      const binding =
        existingInstanceState === null
          ? await activate()
          : await runComponentProjectionTransition(
              componentId,
              instance.instance_id,
              activate,
              {
                executionDisposition: "continue",
                resourceDisposition: "transfer",
                reason:
                  existingInstanceState === "suspended"
                    ? "instance_thaw"
                    : "projection_expand",
              },
            );
      if (!openingContextCurrent()) {
        if (
          currentProjection?.kind !== "component_view" ||
          currentProjection.bindingId !== binding.binding_id
        ) {
          await compensateUnmaterializedBinding(binding, componentId);
        }
        throw new Error("remote.request_context_changed");
      }
      if (
        !latestState.current.windowManager.desktops.some(
          (desktop) => desktop.desktopId === targetDesktopId,
        )
      ) {
        await compensateUnmaterializedBinding(binding, componentId);
        throw new Error("component target desktop unavailable");
      }
      const projectionAction: WindowAction = {
        type: "window.component_projection_materialized",
        desktopId: targetDesktopId,
        binding,
        businessObjectRef: null,
      };
      const managerWithProjection = windowReducer(
        latestState.current.windowManager,
        projectionAction,
      );
      dispatchWindow(projectionAction);
      dispatch({ type: "command.finished", command: "component" });
      if (managerWithProjection.layoutMode !== "editing") {
        const savedRevision = await saveLayout(
          managerWithProjection,
          "组件视窗已打开，但布局尚未保存。请重新载入布局后再试。",
        );
        if (!openingProjectionCurrent()) return { status: "failed" };
        if (savedRevision === null) {
          void recordYichenDiagnostic({
            code: "component.projection_restore_deferred",
            componentId,
            instanceId: instance.instance_id,
            causeCode: "component.layout_save_failed",
          });
        } else {
          dispatchWindow({
            type: "layout.projection_save_succeeded",
            revision: savedRevision,
          });
        }
      }
      return { status: "opened", instanceId: binding.instance_id };
    } catch (cause) {
      if (!openingContextCurrent()) {
        dispatch({ type: "command.finished", command: "component" });
        return { status: "failed" };
      }
      const message =
        componentInstanceCapacityErrorText(cause) ??
        runtimeErrorText(cause, "无法打开组件");
      dispatch({
        type: "command.failed",
        command: "component",
        message,
      });
      return retainedInstanceId === null
        ? { status: "failed", message }
        : { status: "retained_unprojected", instanceId: retainedInstanceId };
    }
  }

  async function compensateUnmaterializedBinding(
    binding: ComponentViewBinding,
    componentId: string,
  ): Promise<void> {
    const released = await componentBindingCompensations.release(
      {
        bindingId: binding.binding_id,
        expectedRevision: binding.revision,
      },
      (bindingId, expectedRevision) =>
        componentRuntime.release(bindingId, expectedRevision),
    );
    if (!released) {
      void recordYichenDiagnostic({
        code: "component.projection_restore_deferred",
        componentId,
        instanceId: binding.instance_id,
        causeCode: "component.projection_restore.binding_compensation_failed",
      });
    }
  }

  function controlCatalogComponent(
    instanceId: string,
    expectedRevision: number,
    action: ComponentInstanceControlAction,
  ): Promise<boolean> {
    return windowLifecycleOperations.run(() =>
      controlCatalogComponentNow(instanceId, expectedRevision, action),
    );
  }

  async function controlCatalogComponentNow(
    instanceId: string,
    expectedRevision: number,
    action: ComponentInstanceControlAction,
  ): Promise<boolean> {
    if (state.busy.component || state.privateSystems.status !== "ready") {
      return false;
    }
    dispatch({ type: "command.started", command: "component" });
    const managedWindow = latestState.current.windowManager.windows.find(
      (
        window,
      ): window is Extract<DesktopWindowRecord, { kind: "component_view" }> =>
        window.kind === "component_view" && window.instanceId === instanceId,
    );
    try {
      const executeControl = () =>
        componentRuntime.control(instanceId, expectedRevision, action);
      const result =
        managedWindow === undefined
          ? await executeControl()
          : await runComponentProjectionTransition(
              managedWindow.componentId,
              instanceId,
              executeControl,
              {
                executionDisposition:
                  action === "resume" ? "continue" : "suspend",
                resourceDisposition:
                  action === "destroy"
                    ? "release"
                    : action === "resume"
                      ? "transfer"
                      : "retain_instance",
                reason:
                  action === "destroy"
                    ? "instance_destroy"
                    : action === "resume"
                      ? "instance_thaw"
                      : "instance_freeze",
              },
            );
      if (action === "suspend") {
        dispatchWindow({
          type: "window.instance_suspended",
          kind: "component_view",
          contextRef: instanceId,
        });
      } else if (action === "destroy") {
        disposeComponentInstanceResources(instanceId);
        dispatchWindow({
          type: "window.instance_removed",
          kind: "component_view",
          contextRef: instanceId,
        });
      }
      dispatch({ type: "command.finished", command: "component" });
      return result.instance.state !== "pending_destroy";
    } catch {
      if (managedWindow !== undefined && action !== "resume") {
        void runComponentProjectionTransition(
          managedWindow.componentId,
          instanceId,
          async () => undefined,
          {
            executionDisposition: "continue",
            resourceDisposition: "transfer",
            reason: "instance_thaw",
          },
        ).catch(() => undefined);
      }
      dispatch({
        type: "command.failed",
        command: "component",
        message: "组件实例操作失败，请刷新后重试",
      });
      return false;
    }
  }

  async function confirmExit(confirmation: ConfirmationBinding) {
    if (state.exitPlan === null || state.busy.exit || identityLogoutInFlight.current || exitConfirmationInFlight.current) {
      return;
    }
    exitConfirmationInFlight.current = true;
    dispatch({ type: "command.started", command: "exit" });
    let hold: { release(): void } | undefined;
    let accepted = false;
    try {
      hold = await exitRecovery.current.prepare(() => preparePersonalModuleExit());
      if (!exitRecovery.current.terminalPending) remoteComponentRuntime.closeAll();
      const result = await requestDesktopExit(confirmation, updateExitTarget);
      accepted = result.accepted;
      if (!result.accepted) {
        if (updateExitTarget !== null) {
          exitPlanActive.current = false;
          setUpdateExitTarget(null);
          dispatch({ type: "exit.cleared" });
        }
        dispatch({
          type: "command.failed",
          command: "exit",
          message: "退出请求未被接受",
        });
      }
    } catch (error) {
      if (exitRecovery.current.noteFailure(error)) setTerminalExitPending(true);
      exitPlanActive.current = false;
      setUpdateExitTarget(null);
      dispatch({ type: "exit.cleared" });
      dispatch({
        type: "command.failed",
        command: "exit",
        message: exitPreparationErrorText(error),
      });
    } finally {
      exitRecovery.current.finish(hold, accepted);
      exitConfirmationInFlight.current = false;
    }
  }

  return {
    state,
    phase: selectAppPhase(state),
    failureMessage: selectFailureMessage(state),
    retry: () => dispatch({ type: "retry" }),
    authenticate,
    recoverIdentityInitialization,
    createIdentity: (payload: IdentityCreateRequest) =>
      identityRuntime.create(payload),
    importIdentity: (payload: IdentityImportRequest) =>
      identityRuntime.import(payload),
    loginIdentity: (payload: IdentityLoginRequest) =>
      identityRuntime.login(payload),
    confirmIdentityBackup: () => identityRuntime.confirmBackup(),
    selectFormalPackage: () => identityRuntime.selectFormalPackage(),
    logout,
    changeMode,
    changeAutostart,
    changeClosePreference,
    closePreference,
    closePreferenceBusy,
    closePreferenceError,
    closePromptOpen,
    closeDecisionBusy,
    decideClose,
    requestCloseChoice,
    cancelClosePrompt: () => {
      if (!closeDecisionBusy) {
        setClosePromptOpen(false);
        setClosePreferenceError(null);
      }
    },
    changeVisualPreferences,
    saveLayout,
    openCatalogComponent,
    controlCatalogComponent,
    selectSystemTool,
    selectWorkspace,
    pendingWorkspace,
    updateWorkspaceDirectory,
    refreshWorkspaceProjection,
    dispatchSettings,
    reportActivitySelection: (
      surfaceId: string,
      selection: ActivityObjectRef | null,
    ) => dispatch({ type: "activity.selection_changed", surfaceId, selection }),
    dispatchWindow,
    dispatchAi,
    selectAiSession,
    aiSessionDirectoryEpoch,
    aiDraftAttachmentsLocked: lockedAiDraftAttachments.has(aiDraftAttachmentMutationKey(aiSessionId)),
    selectConversationProjection,
    selectedConversationProjection: selectedConversationProjection?.owner === projectionOwner ? selectedConversationProjection.session : null,
    registerVisibleAiConversation,
    beichenConversationRepairMode,
    beichenConversationRichMediaEnabled,
    beichenReadyDirectoryWorkspaceId,
    sendAiMessage,
    sendPlanningAnalysis,
    respondAiInteraction,
    sendAiVoice,
    loadOlderAiMessages,
    refreshAiAppearance,
    pickAiAttachments,
    pasteAiImage,
    dropAiAttachments,
    removeAiAttachment,
    saveAiAttachment,
    cancelAiMessage,
    loadBeichenFrontend,
    openSubpage,
    closeSubpage,
    prepareExit,
    prepareUpgrade,
    updateExitTarget,
    terminalExitPending,
    confirmExit,
    cancelExit: () => {
      exitPlanActive.current = false;
      setUpdateExitTarget(null);
      dispatch({ type: "exit.cleared" });
    },
  };
}

function requestDesktopExit(confirmation: ConfirmationBinding, update: AvailableUpdate | null) {
  return update === null
    ? desktopLifecycle.confirmExit(confirmation)
    : desktopUpdateRuntime.confirmExit(confirmation, update.build_id, update.offer_id);
}

function loadPrivateSystemSnapshot(
  personId: string,
  isCurrent: () => boolean,
  observeStartup: StartupReadObserver,
) {
  return Promise.all([
    readPrivateSystemStage("mode", () => runtimeMode.status(), observeStartup),
    readPrivateSystemStage("visual_preferences", () =>
      visualPreferencesStorage.load(personId),
      observeStartup,
    ),
    readPrivateSystemStage("workspace_snapshot", () =>
      loadWorkspaceScopedLayout({
        listWorkspaces: async () =>
          (await workspaceInterconnectRuntime.snapshot()).workspaces,
        loadWorkspacePage: (workspaceId) =>
          readPrivateSystemStage("workspace_page", () =>
            workspacePageRuntime.get(workspaceId),
            observeStartup,
          ),
        layoutIdForWorkspace: desktopLayoutIdForWorkspace,
        loadLayout: (layoutId) =>
          readPrivateSystemStage("layout", () => desktopLayout.load(layoutId), observeStartup),
        isCurrent,
        observeStartup,
      }),
    ),
  ] as const);
}

function loadBootstrapSnapshot(observeStartup: StartupReadObserver) {
  return Promise.all([
    observeStartupRead("desktop_core", () => desktopRuntime.bootstrapHealth(), observeStartup),
    observeStartupRead("identity", () => identityRuntime.status(), observeStartup),
  ] as const);
}

function fromHistoryMessage(value: {
  message_id: string;
  request_id: string;
  role: "user" | "assistant" | "system";
  text: string;
  created_at_unix_ms: number;
  blocks?: ReadonlyArray<{
    kind: string;
    text?: string;
    attachment_id?: string;
    item_id?: string;
    progress?: Readonly<{
      item_id?: string;
      kind?: string;
      state?: string;
      label?: string;
      detail?: string | null;
      subagent_task?: string | null;
      reasoning?: AiConversationReasoning | null;
    }>;
    subagent?: Readonly<{
      id?: string;
      tool_name?: string;
      task?: string | null;
      state?: string;
    }>;
  }>;
  attachments: ReadonlyArray<{
    attachment_id: string;
    display_name: string;
    media_kind: AiAttachmentMediaKind;
    mime_type: string | null;
    size_bytes: number;
    metadata?: ConversationAttachmentMetadataV1 | null;
  }>;
  progress: ReadonlyArray<{
    item_id: string;
    kind: AiConversationProgress["kind"];
    state: AiConversationProgress["state"];
    label: string;
    detail: string | null;
    subagent_task?: string | null;
    reasoning?: AiConversationReasoning | null;
  }>;
}): AiConversationMessage {
  const referencedAttachmentIds = new Set(
    value.blocks?.flatMap((block) =>
      block.kind === "attachment" && typeof block.attachment_id === "string"
        ? [block.attachment_id]
        : [],
    ) ?? [],
  );
  const attachments: AiConversationAttachment[] = value.attachments.map((attachment) => ({
    attachmentId: attachment.attachment_id,
    transferId: attachment.attachment_id,
    displayName: attachment.display_name,
    mediaKind: attachment.media_kind,
    mimeType: attachment.mime_type,
    sizeBytes: attachment.size_bytes,
    ...(attachment.metadata == null ? {} : { metadata: attachment.metadata }),
    temporary: false,
    nativeHistoryPreview: true as const,
    capabilities: attachment.media_kind !== "file" && referencedAttachmentIds.has(attachment.attachment_id)
      ? ["preview"]
      : [],
  }));
  const progress = value.progress.map((item) => ({
    id: item.item_id,
    kind: item.kind,
    state: item.state,
    label: item.label,
    detail: item.detail,
    subagentTask: item.subagent_task ?? null,
    reasoning: item.reasoning ?? null,
  }));
  const rawBlocks: AiConversationBlock[] =
    value.blocks !== undefined && value.blocks.length > 0
      ? value.blocks.flatMap((block): AiConversationBlock[] => {
          if (block.kind === "text" && typeof block.text === "string") {
            return [{ kind: "text" as const, text: block.text }];
          }
          if (block.kind === "attachment" && typeof block.attachment_id === "string") {
            const attachment = attachments.find((item) => item.attachmentId === block.attachment_id);
            return attachment === undefined ? [] : [{ kind: "attachment", attachment }];
          }
          if (block.kind === "progress" && block.progress !== undefined) {
            const item = block.progress;
            if (
              typeof item.item_id === "string" &&
              typeof item.kind === "string" &&
              typeof item.state === "string" &&
              typeof item.label === "string"
            ) {
              return [
                {
                  kind: "progress" as const,
                  progress: {
                    id: item.item_id,
                    kind: item.kind as AiConversationProgress["kind"],
                    state: item.state as AiConversationProgress["state"],
                    label: item.label,
                    detail: item.detail ?? null,
                    subagentTask: item.subagent_task ?? null,
                    reasoning: item.reasoning ?? null,
                  } satisfies AiConversationProgress,
                },
              ];
            }
          }
          if (block.kind === "subagent" && block.subagent !== undefined) {
            const subagent = block.subagent;
            return [
              {
                kind: "subagent" as const,
                subagent: {
                  id: subagent.id ?? "subagent",
                  toolName: subagent.tool_name ?? "",
                  task: subagent.task ?? null,
                  state:
                    subagent.state === "completed" ||
                    subagent.state === "failed"
                      ? subagent.state
                      : "running",
                },
              },
            ];
          }
          return [];
        })
      : [
          ...(value.text.length > 0
            ? [{ kind: "text" as const, text: value.text }]
            : []),
          ...progress.map(
            (item): Extract<AiConversationBlock, { kind: "progress" }> => ({
              kind: "progress",
              progress: item,
            }),
          ),
        ];
  const nativePublicBody = isWholeNativeHistoryBody(value.role, value.text, value.blocks?.length ?? 0, rawBlocks, progress);
  return {
    id: value.message_id,
    requestId: value.request_id,
    role: value.role,
    blocks: normalizeConversationBlocks(rawBlocks, progress),
    ...(nativePublicBody ? { nativePublicBody: true } : {}),
    createdAtUnixMs: value.created_at_unix_ms,
    attachments,
  };
}

function aiAttachmentPickerRequest(
  kind: AiAttachmentMediaKind,
): SystemFilePickerRequest {
  const filters = {
    file: [],
    image: [
      {
        name: "图片",
        extensions: ["bmp", "gif", "jpeg", "jpg", "png", "webp"],
      },
    ],
    audio: [
      {
        name: "音频",
        extensions: ["aac", "flac", "m4a", "mp3", "ogg", "opus", "wav"],
      },
    ],
    video: [
      {
        name: "视频",
        extensions: ["avi", "m4v", "mkv", "mov", "mp4", "webm"],
      },
    ],
  }[kind];
  return {
    request_id: `attachment-picker-${conversationRandomHex(8)}`,
    mode: "files",
    multiple: true,
    recursive: false,
    title: "选择要发送给北辰的内容",
    filters,
    purpose: "ai.conversation_attachment",
  };
}

function conversationRandomHex(byteLength: number): string {
  const bytes = globalThis.crypto.getRandomValues(new Uint8Array(byteLength));
  if (bytes.every((byte) => byte === 0)) {
    throw new Error("Secure random source returned an invalid identifier");
  }
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join(
    "",
  );
}

function handleRuntimeEvent(
  event: FrontendRuntimeEvent,
  dispatch: Dispatch<Parameters<typeof appReducer>[1]>,
  prepareExit: () => Promise<void>,
  openClosePrompt: () => void,
) {
  if (event.type === "runtime.ready") {
    dispatch({ type: "runtime.ready", health: event.health });
  } else if (event.type === "desktop.exit_requested") {
    if (event.source === "window_close") {
      openClosePrompt();
    } else {
      void prepareExit();
    }
  } else if (event.type === "beichen.conversation_update") {
    dispatch({
      type: "desktop.ai",
      action: {
        type: "ai.conversation_update",
        update: event.update,
        createdAtUnixMs: Date.now(),
      },
    });
  } else if (event.type === "beichen.conversation_terminal_delivery") {
    if (isVisionControlSentinelSession(event.delivery.session_id)) return;
    dispatch({
      type: "desktop.ai",
      action: {
        type: "ai.terminal_delivery_received",
        delivery: event.delivery,
      },
    });
  }
}
