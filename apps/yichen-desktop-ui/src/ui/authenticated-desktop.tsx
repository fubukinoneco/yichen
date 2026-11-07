import {
  type CSSProperties,
  type ReactNode,
  useEffect,
  useMemo,
  useRef,
} from "react";

import type { IdentityAuthStatus } from "../../../../.tmp/yichen-contracts/index.js";
import { messageText } from "../ai/ai-floating-state.js";
import type { AppState } from "../app/app-state.js";
import type { useAppController } from "../app/use-app-controller.js";
import { buildActivityContextEnvelope } from "../app/activity-projection.js";
import { useAutomaticVoice } from "../speech/use-automatic-voice.js";
import { useAutomaticVoicePreferences } from "../speech/automatic-voice-preferences.js";
import { useAutomaticVoiceReplies } from "../speech/use-automatic-voice-replies.js";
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
  const live2dReply = [...state.aiFloating.messages]
    .reverse()
    .find((message) => message.role === "assistant");
  const voicePersonId = authStatus.person_id ?? "unavailable";
  const voicePreferences = useAutomaticVoicePreferences(voicePersonId);
  useAutomaticVoice({
    personId: voicePersonId,
    identityScope: avatarControlScope,
    assistantName: state.aiFloating.assistantName,
    paused: authStatus.person_id == null || workspacePage.kind !== "local_personal" || !mode.capability_policy.personal_beichen ||
      !controller.beichenConversationRichMediaEnabled || state.busy.logout || state.exitPlan !== null ||
      state.aiFloating.activeRequestId !== null || state.aiFloating.pendingRequestIds.length > 0 ||
      state.aiFloating.pendingInteraction !== null,
    activityContext: buildActivityContextEnvelope({ surfaceKind: "desktop", surfaceId: "desktop:automatic_voice",
      title: "北辰对话", component: null, scope: "desktop", moduleId: "system.desktop" }, authStatus, mode),
    send: controller.sendAiVoice,
  });
  const automaticReplyId = state.aiFloating.pendingAutoPlayAudioAttachmentIds[0] ?? null;
  const automaticReply = automaticReplyId === null ? null : state.aiFloating.messages.flatMap((message) => message.attachments)
    .find((attachment) => attachment.attachmentId === automaticReplyId) ?? null;
  useAutomaticVoiceReplies({ identityScope: avatarControlScope,
    enabled: voicePreferences.enabled && workspacePage.kind === "local_personal" && mode.capability_policy.personal_beichen &&
      controller.beichenConversationRichMediaEnabled && !state.busy.logout && state.exitPlan === null,
    attachment: automaticReply,
    consume: (attachmentId) => controller.dispatchAi({ type: "ai.audio_autoplay_consumed", attachmentId }),
    failure: () => controller.dispatchAi({ type: "ai.request_failed", code: "beichen.voice_playback_failed" }),
  });

  return (
    <main
      className="authenticated-shell"
      data-authenticated="true"
      data-reduced-motion={visualPreferences.reduceMotion}
      data-theme={visualPreferences.theme ?? "default"}
      style={visualStyle}
    >
      <div style={{ display: "contents" }} inert={state.busy.exit || state.busy.logout} aria-busy={state.busy.exit || state.busy.logout}>
      <DesktopShell
        auth={authStatus}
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
        workspaceBusy={state.busy.workspace}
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
        onLogout={controller.logout}
        onExit={controller.requestCloseChoice}
        onPrepareMaintenanceExit={controller.prepareExit}
        onSaveLayout={controller.saveLayout}
        onOpenCatalogComponent={controller.openCatalogComponent}
        onControlCatalogComponent={controller.controlCatalogComponent}
        windowManager={state.windowManager}
        dispatchWindow={controller.dispatchWindow}
        activeSubpage={state.activeSubpage}
        activeSettingsSection={state.activeSettingsSection}
        activitySelection={state.activitySelection}
        aiConversation={{
          activityStore: activityStore ?? undefined,
          repairMode: controller.beichenConversationRepairMode,
          richMediaEnabled: controller.beichenConversationRichMediaEnabled,
          automaticVoiceEnabled: voicePreferences.enabled,
          state: state.aiFloating,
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
          onDropPaths: controller.dropAiAttachments,
          onRemoveAttachment: controller.removeAiAttachment,
          onSaveAttachment: controller.saveAiAttachment,
        }}
        onSelectSettingsSection={controller.selectSettingsSection}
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
