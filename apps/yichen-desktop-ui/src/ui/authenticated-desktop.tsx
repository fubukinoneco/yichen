import {
  type CSSProperties,
  type ReactNode,
  useEffect,
  useMemo,
  useRef,
} from "react";

import type { IdentityAuthStatus } from "../../../../.tmp/yichen-contracts/index.js";
import { messageText, pendingNativeVoiceReplies } from "../ai/ai-floating-state.js";
import type { AppState } from "../app/app-state.js";
import type { useAppController } from "../app/use-app-controller.js";
import { buildActivityContextEnvelope } from "../app/activity-projection.js";
import { useAutomaticVoice } from "../speech/use-automatic-voice.js";
import { useAutomaticVoicePreferences } from "../speech/automatic-voice-preferences.js";
import { useAutomaticVoiceReplies } from "../speech/use-automatic-voice-replies.js";
import { voiceOwnership } from "../speech/voice-ownership.js";
import { createAiAvatarHostControl } from "../modules/ai-avatar/host-control.js";
import { Live2dHost } from "../modules/live2d/live2d-host.js";
import { createAuthenticatedServerRuntimeBundle } from "../platform/authenticated-server-runtime-bundle.js";
import {
  BeichenActivityStore,
  coarseBeichenActivity,
  useBeichenActivitySnapshot,
} from "../platform/beichen-activity-store.js";
import { createPlanningHostRuntime } from "../platform/planning-host-runtime.js";
import { useAuthenticatedDesktopStyleSheet } from "./authenticated-desktop-style.js";
import { DesktopShell } from "./desktop-shell.js";
import { DesktopStartupStatus } from "./desktop-startup-status.js";
import { resolveColorScheme, resolveColorTheme } from "../design/color-themes.js";
import { resolveGlobalVisualSurfaces } from "../design/visual-preferences.js";
import { ThemeMotion } from "../design/theme-motion.js";

type AppController = ReturnType<typeof useAppController>;
type PrivateSystems = Extract<
  AppState["privateSystems"],
  { status: "ready" }
>["value"];

export function AuthenticatedDesktop({
  authStatus,
  closeChoice,
  controller,
  exit,
  privateSystems,
  visualStyle,
}: Readonly<{
  authStatus: IdentityAuthStatus;
  closeChoice: ReactNode;
  controller: AppController;
  exit: ReactNode;
  privateSystems: PrivateSystems;
  visualStyle: CSSProperties;
}>) {
  useAuthenticatedDesktopStyleSheet();
  const { state } = controller;
  const { mode, autostart, visualPreferences, workspaces, workspacePage } =
    privateSystems;
  const serverRuntimeIdentityScope = JSON.stringify([
    authStatus.person_id ?? null,
    authStatus.device_id ?? null,
  ]);
  const avatarControlScope = JSON.stringify([
    authStatus.person_id ?? null,
    authStatus.personal_workspace_id ?? null,
    authStatus.device_id ?? null,
  ]);
  const currentAvatarControlScope = useRef(avatarControlScope);
  currentAvatarControlScope.current = avatarControlScope;
  useEffect(() => {
    if (
      authStatus.person_id == null ||
      authStatus.personal_workspace_id == null
    )
      return;
    const control = createAiAvatarHostControl({
      personId: authStatus.person_id,
      workspaceId: authStatus.personal_workspace_id,
      isCurrent: () => currentAvatarControlScope.current === avatarControlScope,
    });
    void control.ready.catch(() => {
      // Native AI control availability does not gate manual avatar settings.
    });
    return control.dispose;
  }, [
    avatarControlScope,
    authStatus.person_id,
    authStatus.personal_workspace_id,
  ]);
  const serverRuntimes = useMemo(
    () => createAuthenticatedServerRuntimeBundle(serverRuntimeIdentityScope),
    [serverRuntimeIdentityScope],
  );
  // biome-ignore lint/correctness/useExhaustiveDependencies: A new authenticated runtime must discard the previous host cache, even for the same owner.
  const activityStore = useMemo(
    () =>
      authStatus.person_id != null && authStatus.personal_workspace_id != null
        ? new BeichenActivityStore(
            authStatus.person_id,
            authStatus.personal_workspace_id,
          )
        : null,
    [
      authStatus.person_id,
      authStatus.personal_workspace_id,
      serverRuntimes.runtimeScope,
    ],
  );
  useEffect(() => () => activityStore?.dispose(), [activityStore]);
  const activitySnapshot = useBeichenActivitySnapshot(activityStore);
  const coarseActivity = coarseBeichenActivity(activitySnapshot);
  const personalPlanningRuntime = useMemo(
    () =>
      authStatus.person_id != null && authStatus.personal_workspace_id != null
        ? createPlanningHostRuntime(
            `${serverRuntimes.runtimeScope}:${authStatus.personal_workspace_id}`,
            authStatus.personal_workspace_id,
          )
        : null,
    [
      authStatus.person_id,
      authStatus.personal_workspace_id,
      serverRuntimes.runtimeScope,
    ],
  );
  useEffect(
    () => () => personalPlanningRuntime?.dispose(),
    [personalPlanningRuntime],
  );
  const live2dReply = useMemo(() => {
    const messages = state.aiFloating.messages;
    for (let index = messages.length - 1; index >= 0; index--) {
      const message = messages[index];
      if (message?.role === "assistant") return message;
    }
    return undefined;
  }, [state.aiFloating.messages]);
  const voicePersonId = authStatus.person_id ?? "unavailable";
  const voicePreferences = useAutomaticVoicePreferences(voicePersonId);
  const selected = controller.selectedConversationProjection;
  const nativeProjection = selected === null || (selected.authority === "native" &&
    selected.source_workspace_id === workspacePage.workspace_id && selected.conversation_id === state.aiFloating.activeSessionId);
  const nativeVoiceSessionId = nativeProjection ? state.aiFloating.activeSessionId : null;
  const voiceAvailable = authStatus.person_id != null && workspacePage.kind === "local_personal" &&
    mode.capability_policy.personal_beichen && controller.beichenConversationRichMediaEnabled && nativeProjection &&
    !state.busy.logout && state.exitPlan === null;
  const continuousVoice = voicePreferences.mode === "continuous";
  const voiceSubmissionBusy = state.aiFloating.activeRequestId !== null || state.aiFloating.pendingRequestIds.length > 0 ||
    state.aiFloating.pendingInteraction !== null;
  const nativeVoiceScope = JSON.stringify([avatarControlScope, workspacePage.workspace_id, nativeVoiceSessionId]);
  const duplexGroup = continuousVoice && nativeVoiceSessionId !== null ? `beichen:${nativeVoiceScope}` : undefined;
  const interruptions = useRef<{ group: string | undefined; targets: Map<string, string> }>({ group: duplexGroup, targets: new Map() });
  if (interruptions.current.group !== duplexGroup || (!voicePreferences.enabled && interruptions.current.targets.size > 0)) {
    interruptions.current = { group: duplexGroup, targets: new Map() };
  }
  useAutomaticVoice({
    personId: voicePersonId,
    identityScope: continuousVoice ? nativeVoiceScope : `wake:${avatarControlScope}`,
    assistantName: state.aiFloating.assistantName,
    paused: !voiceAvailable || (continuousVoice ? nativeVoiceSessionId === null : voiceSubmissionBusy),
    sendPaused: voiceSubmissionBusy,
    nativeSessionId: continuousVoice ? nativeVoiceSessionId : null,
    duplexGroup,
    playingReplyId: () => duplexGroup === undefined ? null : voiceOwnership.playingId(duplexGroup),
    onInterruptedRequest(requestId, playbackId) {
      const { group, targets } = interruptions.current;
      if (group !== duplexGroup) return;
      targets.set(requestId, playbackId);
      if (targets.size > 128) targets.delete(targets.keys().next().value!);
    },
    activityContext: buildActivityContextEnvelope({ surfaceKind: "desktop", surfaceId: "desktop:automatic_voice",
      title: "北辰中枢（AI）对话", component: null, scope: "desktop", moduleId: "system.desktop" }, authStatus, mode),
    send: controller.sendAiVoice,
  });
  const { messages, pendingAutoPlayAudioAttachmentIds } = state.aiFloating;
  const interruptTargets = interruptions.current.targets;
  const automaticReplies = useMemo(() => pendingNativeVoiceReplies({ messages, pendingAutoPlayAudioAttachmentIds }, interruptTargets),
    [messages, pendingAutoPlayAudioAttachmentIds, interruptTargets]);
  useAutomaticVoiceReplies({ identityScope: nativeVoiceScope,
    enabled: voicePreferences.enabled && voiceAvailable && nativeVoiceSessionId !== null,
    attachments: automaticReplies,
    ...(duplexGroup === undefined ? {} : { duplexGroup }),
    consume: (attachmentId) => controller.dispatchAi({ type: "ai.audio_autoplay_consumed", attachmentId }, nativeVoiceSessionId ?? undefined),
    failure: () => controller.dispatchAi({ type: "ai.request_failed", code: "beichen.voice_playback_failed" }, nativeVoiceSessionId ?? undefined),
    success: () => controller.dispatchAi({ type: "ai.voice_playback_recovered" }, nativeVoiceSessionId ?? undefined),
  });

  return (
    <main
      className="authenticated-shell ui-next desktop-ui-v2"
      data-authenticated="true"
      data-reduced-motion={visualPreferences.reduceMotion}
      data-theme={visualPreferences.theme ?? "default"}
      data-color-theme={resolveColorTheme(visualPreferences)}
      data-color-scheme={resolveColorScheme(visualPreferences)}
      data-wallpaper={resolveGlobalVisualSurfaces(visualPreferences).desktop.mode !== "color"}
      style={visualStyle}
    >
      <ThemeMotion enabled={visualPreferences.theme === "liuli" && !visualPreferences.reduceMotion} />
      <div style={{ display: "contents" }} inert={state.busy.exit || state.busy.logout || controller.updateExitTarget !== null} aria-busy={state.busy.exit || state.busy.logout}>
      <DesktopShell
        auth={authStatus}
        startupStatus={(openModelSettings) => authStatus.person_id == null ? null : (
          <DesktopStartupStatus
            key={serverRuntimes.runtimeScope + ":" + state.attempts.privateSystems}
            personId={authStatus.person_id}
            openModelSettings={openModelSettings}
            reduceMotion={visualPreferences.reduceMotion}
          />
        )}
        modeStatus={mode}
        autostart={autostart}
        closePreference={controller.closePreference}
        visualPreferences={visualPreferences}
        workspaces={workspaces}
        workspacePage={workspacePage}
        serverRuntimes={serverRuntimes}
        personalPlanningRuntime={personalPlanningRuntime}
        activeTool={state.activeSystemTool}
        modeBusy={state.busy.mode}
        workspaceBusy={state.busy.workspace && controller.pendingWorkspace === null}
        pendingWorkspace={controller.pendingWorkspace}
        autostartBusy={state.busy.autostart}
        closePreferenceBusy={controller.closePreferenceBusy}
        closePreferenceError={controller.closePreferenceError}
        logoutBusy={state.busy.logout}
        layoutBusy={state.busy.layout}
        externalBlockingLayerOpen={
          state.exitPlan !== null || controller.closePromptOpen
        }
        errors={state.commandErrors}
        onSelectTool={controller.selectSystemTool}
        onSelectWorkspace={(workspaceId, forceReload) =>
          controller.selectWorkspace(
            workspaceId,
            serverRuntimes.remoteCapability.connectionState,
            forceReload,
          )
        }
        onWorkspaceDirectoryChanged={controller.updateWorkspaceDirectory}
        onRefreshWorkspaceProjection={controller.refreshWorkspaceProjection}
        onChangeMode={controller.changeMode}
        onChangeAutostart={controller.changeAutostart}
        onChangeClosePreference={controller.changeClosePreference}
        onChangeVisualPreferences={controller.changeVisualPreferences}
        onLoadBeichenFrontend={controller.loadBeichenFrontend}
        {...(workspacePage.kind === "local_personal" ? { onBeginUpgrade: controller.prepareUpgrade } : {})}
        onLogout={controller.logout}
        onSaveLayout={controller.saveLayout}
        onOpenCatalogComponent={controller.openCatalogComponent}
        onControlCatalogComponent={controller.controlCatalogComponent}
        windowManager={state.windowManager}
        dispatchWindow={controller.dispatchWindow}
        activeSubpage={state.activeSubpage}
        settingsPopup={state.settingsPopup}
        activitySelection={state.activitySelection}
        aiConversation={{
          activityStore: activityStore ?? undefined,
          repairMode: controller.beichenConversationRepairMode,
          richMediaEnabled: controller.beichenConversationRichMediaEnabled,
          draftAttachmentsLocked: controller.aiDraftAttachmentsLocked,
          automaticVoiceEnabled: voicePreferences.enabled,
          continuousVoicePersonId: workspacePage.kind === "local_personal" && mode.capability_policy.personal_beichen
            ? authStatus.person_id ?? undefined : undefined,
          state: state.aiFloating,
          onSelectSession: controller.selectAiSession,
          selectedProjection: controller.selectedConversationProjection,
          onSelectProjection: controller.selectConversationProjection,
          sessionDirectoryEpoch: controller.aiSessionDirectoryEpoch,
          nativeDirectoryReadyWorkspaceId: controller.beichenReadyDirectoryWorkspaceId,
          dispatch: controller.dispatchAi,
          onRegisterVisibleConversation:
            controller.registerVisibleAiConversation,
          onSend: controller.sendAiMessage,
          onSendPlanningAnalysis: controller.sendPlanningAnalysis,
          onVoiceCaptured: controller.sendAiVoice,
          onRespondInteraction: controller.respondAiInteraction,
          onLoadOlderMessages: controller.loadOlderAiMessages,
          onRefreshAppearance: controller.refreshAiAppearance,
          onCancel: controller.cancelAiMessage,
          onPickAttachments: controller.pickAiAttachments,
          onPasteImage: controller.pasteAiImage,
          onDropPaths: controller.dropAiAttachments,
          onRemoveAttachment: controller.removeAiAttachment,
          onSaveAttachment: controller.saveAiAttachment,
        }}
        dispatchSettings={controller.dispatchSettings}
        onActivitySelectionChange={controller.reportActivitySelection}
        onOpenSubpage={controller.openSubpage}
        onCloseSubpage={controller.closeSubpage}
      />
      {authStatus.person_id === null ||
      authStatus.person_id === undefined ? null : (
        <Live2dHost
          personId={authStatus.person_id}
          activity={state.aiFloating}
          coarseActivity={
            activitySnapshot === null
              ? undefined
              : coarseActivity === null
                ? null
                : {
                    text: coarseActivity.text,
                    phase:
                      coarseActivity.phase === "working"
                        ? "tool"
                        : coarseActivity.phase === "speaking"
                          ? "processing"
                          : "thinking",
                  }
          }
          reply={live2dReply === undefined ? "" : messageText(live2dReply)}
          replyRequestId={live2dReply?.requestId ?? null}
        />
      )}
      </div>
      {exit}
      {closeChoice}
    </main>
  );
}
