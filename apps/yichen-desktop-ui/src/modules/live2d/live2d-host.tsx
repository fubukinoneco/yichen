import { useCallback, useEffect, useRef } from "react";
import { publishDesktopPetSurfaceAction } from "../../platform/desktop-pet-surface-runtime.js";
import {
  applyAiAvatarBubbleWindows,
  closeAiAvatarBubbleWindows,
  listenAiAvatarWindowCloseRequest,
  listenLive2dBubbleLayoutDraft,
  listenLive2dClosedIdentity,
  listenLive2dOverlayStatus,
  listenLive2dSettingsUpdateRequest,
  publishLive2dControl,
} from "../../platform/live2d-runtime.js";
import {
  AI_AVATAR_SETTINGS_EVENT,
  type AiAvatarCommitPayload,
  type AiAvatarEffectiveMode,
  type AiAvatarRuntimeActivationToken,
  AiAvatarRuntimeCoordinator,
  AiAvatarRuntimeLossController,
  type AiAvatarSettingsEventDetail,
  beginAiAvatarRuntimeTransition,
  completeAiAvatarRuntimeTransition,
  createAiAvatarCommitPayload,
  createDesktopPetRendererAdapter,
  createLive2dRendererAdapter,
  createVrm3dRendererAdapter,
  type DesktopPetActionCue,
  deactivateAiAvatarRuntime,
  failAiAvatarRuntimeTransition,
  isCurrentAiAvatarWindowClose,
  listenAiAvatarRuntimeLost,
  loadAiAvatarSettings,
  publishActiveVrm3dAction,
  readAiAvatarRuntimeActivation,
  releaseAiAvatarRuntimeActivation,
  setActiveVrm3dMouth,
  shouldPersistAiAvatarRuntimeLossDisable,
  VRM3D_RUNTIME_LOST_EVENT,
  type Vrm3dRuntimeLostDetail,
} from "../ai-avatar/index.js";
import {
  commitAiAvatarAndLive2dSettings,
  deriveLive2dSettingsFromAiAvatar,
  publishLive2dBubbleLayoutDraftAndRestore,
  publishLive2dSettingsDraft,
} from "../ai-avatar/live2d-compatibility.js";
import { resolveLive2dActivityStatus } from "./activity-status.js";
import type { Live2dActivityProjection, Live2dControl } from "./contracts.js";
import { Live2dControlPump } from "./control-pump.js";
import {
  isLive2dReplyContinuation,
  isLive2dReplyFromCurrentRun,
  LIVE2D_REPLY_FLUSH_MS,
  live2dReplyOwnsActivityCue,
} from "./reply-coalescing.js";
import { loadLive2dSettings } from "./settings.js";

export const LIVE2D_STATUS_EVENT = "yichen:live2d-status";
const DESKTOP_PET_SPEECH_GRACE_MS = 650;
const VRM3D_SPEECH_GRACE_MS = 1_450;
let nextLive2dHostGeneration = 0;
let nextAiAvatarRuntimeGeneration = 0;

function allocateAiAvatarRuntimeGeneration(): number {
  nextAiAvatarRuntimeGeneration += 1;
  return nextAiAvatarRuntimeGeneration;
}

type Live2dHostOwner = Readonly<{
  instance: object;
  personId: string;
  generation: number;
  dispose: () => Promise<void>;
}>;

let activeLive2dHostOwner: Live2dHostOwner | null = null;

function reportStatus(error: unknown = null): void {
  window.dispatchEvent(
    new CustomEvent(LIVE2D_STATUS_EVENT, {
      detail:
        error === null
          ? { status: "ready" }
          : {
              status: "failed",
              message:
                error instanceof Error
                  ? error.message
                  : "live2d.window_operation_failed",
            },
    }),
  );
}

function desktopPetRendererRevision(payload: AiAvatarCommitPayload): string {
  return `${payload.settings.modeSettings.desktopPet.modelId ?? "none"}:codex-v2`;
}

function live2dRendererRevision(payload: AiAvatarCommitPayload): string {
  const settings = payload.settings.modeSettings.live2d;
  return `${settings.modelId}:idle-${settings.idleMotion ? "on" : "off"}:cubism-web-v1`;
}

function vrm3dRendererRevision(payload: AiAvatarCommitPayload): string {
  const settings = payload.settings.modeSettings.vrm3d;
  return [
    settings.modelId,
    settings.quality,
    settings.scale,
    `idle-${settings.idleMotion ? "on" : "off"}`,
    `mouth-${settings.fixedMouthAnimation ? "on" : "off"}`,
    `top-${payload.settings.alwaysOnTop ? "on" : "off"}`,
    "native-vrm-v1",
  ].join(":");
}

function runtimeRequest(payload: AiAvatarCommitPayload) {
  const rendererRevision =
    payload.runtime.effectiveMode === "live2d"
      ? live2dRendererRevision(payload)
      : payload.runtime.effectiveMode === "desktop_pet"
        ? desktopPetRendererRevision(payload)
        : payload.runtime.effectiveMode === "vrm3d"
          ? vrm3dRendererRevision(payload)
          : "off";
  return {
    runtime: payload.runtime,
    rendererRevision,
    payload,
  } as const;
}

function desktopPetCueForControl(
  control: Live2dControl,
  fixedMouthAnimation: boolean,
): DesktopPetActionCue | null {
  switch (control.kind) {
    case "reply":
      return fixedMouthAnimation ? "speaking" : "wave";
    case "status":
      return control.phase ?? "idle";
    case "cue":
      return control.cue;
    case "fixedMouth":
      return control.open && fixedMouthAnimation ? "speaking" : "idle";
    case "motion":
      return null;
  }
}

function vrm3dActionForControl(
  control: Live2dControl,
  fixedMouthAnimation: boolean,
): Parameters<typeof publishActiveVrm3dAction>[0] | null {
  switch (control.kind) {
    case "reply":
      return fixedMouthAnimation ? "vrm3d.reply" : "vrm3d.wave";
    case "status":
      return control.phase === null
        ? "vrm3d.idle"
        : control.phase === "tool"
          ? "vrm3d.nod"
          : "vrm3d.think";
    case "cue":
      if (control.cue === "reply") {
        return fixedMouthAnimation ? "vrm3d.reply" : "vrm3d.wave";
      }
      return control.cue === "tool" ? "vrm3d.nod" : "vrm3d.think";
    case "fixedMouth":
      return null;
    case "motion":
      return null;
  }
}

type Live2dHostProps = Readonly<{
  personId: string;
  reply: string;
  replyRequestId: string | null;
  activity?: Live2dActivityProjection;
  coarseActivity?: ReturnType<typeof resolveLive2dActivityStatus> | undefined;
}>;

export function Live2dHost({
  personId,
  reply,
  replyRequestId,
  activity,
  coarseActivity,
}: Live2dHostProps) {
  const enabled = useRef(false);
  const avatarMode = useRef<AiAvatarEffectiveMode>("off");
  const avatarTransitionGeneration = useRef(0);
  const avatarActivationToken = useRef<AiAvatarRuntimeActivationToken | null>(
    null,
  );
  const hostInstance = useRef<object | null>(null);
  if (hostInstance.current === null) hostInstance.current = Object.freeze({});
  const latestPayload = useRef<AiAvatarCommitPayload | null>(null);
  const runtimeCoordinator =
    useRef<AiAvatarRuntimeCoordinator<AiAvatarCommitPayload> | null>(null);
  if (runtimeCoordinator.current === null) {
    runtimeCoordinator.current =
      new AiAvatarRuntimeCoordinator<AiAvatarCommitPayload>({
        adapters: {
          live2d: createLive2dRendererAdapter((payload) =>
            deriveLive2dSettingsFromAiAvatar(
              payload.settings,
              loadLive2dSettings(payload.personId),
            ),
          ),
          desktop_pet: createDesktopPetRendererAdapter(undefined, {
            onBackgroundError: reportStatus,
          }),
          vrm3d: createVrm3dRendererAdapter(),
        },
        applySharedBubbles: async (payload, context) => {
          if (context.runtime.effectiveMode === "off") {
            await closeAiAvatarBubbleWindows();
            return;
          }
          await applyAiAvatarBubbleWindows(
            deriveLive2dSettingsFromAiAvatar(
              payload.settings,
              loadLive2dSettings(payload.personId),
            ),
            context.generation,
          );
        },
        forceCloseSharedBubbles: async () => {
          await closeAiAvatarBubbleWindows();
        },
        allocateGeneration: allocateAiAvatarRuntimeGeneration,
        operationTimeoutMs: 2_000,
        startTimeoutMs: 12_000,
        forceStopTimeoutMs: 3_000,
      });
  }
  const previousReply = useRef(reply);
  const pendingReply = useRef<{ text: string; animate: boolean } | null>(null);
  const flushTimer = useRef<number | null>(null);
  const desktopPetSpeechTimer = useRef<number | null>(null);
  const vrm3dSpeechTimer = useRef<number | null>(null);
  const runtimeLossController = useRef<AiAvatarRuntimeLossController | null>(
    null,
  );
  if (runtimeLossController.current === null) {
    runtimeLossController.current = new AiAvatarRuntimeLossController();
  }
  const hardHungControlHandler = useRef<() => void>(() => undefined);
  const previousRequestId = useRef<string | null>(null);
  const replyCueRequestId = useRef<string | null>(null);
  const activityStatus = coarseActivity === undefined ? resolveLive2dActivityStatus(activity) : coarseActivity;
  const windowReady = useRef<Promise<boolean>>(Promise.resolve(false));
  const controlEpoch = useRef(0);
  const statusControl = useRef({
    kind: "status" as const,
    phase: activityStatus?.phase ?? null,
    text: activityStatus?.text ?? null,
  });
  const controlPump = useRef<Live2dControlPump | null>(null);
  if (controlPump.current === null) {
    controlPump.current = new Live2dControlPump({
      timeoutMs: 750,
      hardHangTimeoutMs: 5_000,
      onHardHang: (_control, epoch) => {
        if (epoch === controlEpoch.current) {
          hardHungControlHandler.current();
        }
      },
      publish: async (control, epoch) => {
        if (
          epoch !== controlEpoch.current ||
          !enabled.current ||
          !(await windowReady.current) ||
          epoch !== controlEpoch.current ||
          !enabled.current
        ) {
          return;
        }
        const mode = avatarMode.current;
        if (mode !== "off") {
          await publishLive2dControl(control);
          if (
            epoch !== controlEpoch.current ||
            !enabled.current ||
            avatarMode.current !== mode
          ) {
            return;
          }
        }
        if (mode === "desktop_pet") {
          const fixedMouthAnimation =
            latestPayload.current?.settings.modeSettings.desktopPet
              .fixedMouthAnimation ?? true;
          const cue = desktopPetCueForControl(control, fixedMouthAnimation);
          if (cue !== null) {
            if (desktopPetSpeechTimer.current !== null) {
              clearTimeout(desktopPetSpeechTimer.current);
              desktopPetSpeechTimer.current = null;
            }
            await publishDesktopPetSurfaceAction(cue);
            if (
              cue === "speaking" &&
              epoch === controlEpoch.current &&
              enabled.current &&
              avatarMode.current === "desktop_pet"
            ) {
              desktopPetSpeechTimer.current = window.setTimeout(() => {
                desktopPetSpeechTimer.current = null;
                if (enabled.current && avatarMode.current === "desktop_pet") {
                  void publishDesktopPetSurfaceAction("idle").catch(
                    reportStatus,
                  );
                }
              }, DESKTOP_PET_SPEECH_GRACE_MS);
            }
          }
        }
        if (mode === "vrm3d") {
          const fixedMouthAnimation =
            latestPayload.current?.settings.modeSettings.vrm3d
              .fixedMouthAnimation ?? true;
          const mouthOpen =
            fixedMouthAnimation &&
            ((control.kind === "reply" && control.text.trim() !== "") ||
              (control.kind === "fixedMouth" && control.open));
          const action = vrm3dActionForControl(control, fixedMouthAnimation);
          if (vrm3dSpeechTimer.current !== null) {
            clearTimeout(vrm3dSpeechTimer.current);
            vrm3dSpeechTimer.current = null;
          }
          await setActiveVrm3dMouth(mouthOpen);
          if (action !== null) {
            await publishActiveVrm3dAction(action);
            if (
              mouthOpen &&
              epoch === controlEpoch.current &&
              enabled.current &&
              avatarMode.current === "vrm3d"
            ) {
              vrm3dSpeechTimer.current = window.setTimeout(() => {
                vrm3dSpeechTimer.current = null;
                if (enabled.current && avatarMode.current === "vrm3d") {
                  void setActiveVrm3dMouth(false).catch(reportStatus);
                  void publishActiveVrm3dAction("vrm3d.idle").catch(
                    reportStatus,
                  );
                }
              }, VRM3D_SPEECH_GRACE_MS);
            }
          }
        }
      },
    });
  }

  const publishWhenReady = useCallback(
    (control: Parameters<typeof publishLive2dControl>[0]) => {
      const epoch = controlEpoch.current;
      const pump = controlPump.current;
      if (pump === null) {
        return Promise.reject(new Error("live2d.control_pump_unavailable"));
      }
      return pump.enqueue(control, epoch).then(() => undefined);
    },
    [],
  );

  const applyAvatarRuntime = useCallback(
    (payload: AiAvatarCommitPayload): Promise<boolean> => {
      const activationToken = beginAiAvatarRuntimeTransition(payload);
      avatarActivationToken.current = activationToken;
      const generation = ++avatarTransitionGeneration.current;
      const nextMode = payload.runtime.effectiveMode;
      const nextEnabled = nextMode !== "off";
      latestPayload.current = payload;
      controlEpoch.current += 1;
      controlPump.current?.reset(controlEpoch.current);
      pendingReply.current = null;
      if (flushTimer.current !== null) {
        clearTimeout(flushTimer.current);
        flushTimer.current = null;
      }
      if (desktopPetSpeechTimer.current !== null) {
        clearTimeout(desktopPetSpeechTimer.current);
        desktopPetSpeechTimer.current = null;
      }
      if (vrm3dSpeechTimer.current !== null) {
        clearTimeout(vrm3dSpeechTimer.current);
        vrm3dSpeechTimer.current = null;
      }
      if (avatarMode.current === "vrm3d") {
        void setActiveVrm3dMouth(false).catch(reportStatus);
      }
      // Fail closed throughout a transition. Controls are re-enabled only
      // after the coordinator has established one current renderer.
      enabled.current = false;
      avatarMode.current = "off";
      const coordinator = runtimeCoordinator.current;
      if (coordinator === null) {
        failAiAvatarRuntimeTransition(activationToken, false);
        return Promise.reject(
          new Error("ai_avatar.runtime_coordinator_unavailable"),
        );
      }

      const transition = (async () => {
        try {
          const result =
            nextMode === "off"
              ? await coordinator.forceDisable(payload)
              : await coordinator.apply(runtimeRequest(payload));
          if (result.status === "failed") {
            failAiAvatarRuntimeTransition(
              activationToken,
              coordinator.snapshot().cleanupRequired,
            );
            throw new Error(
              result.errors[0] ?? "ai_avatar.runtime_transition_failed",
            );
          }
          if (
            result.status !== "applied" ||
            generation !== avatarTransitionGeneration.current ||
            !completeAiAvatarRuntimeTransition(activationToken, payload)
          ) {
            failAiAvatarRuntimeTransition(
              activationToken,
              coordinator.snapshot().cleanupRequired,
            );
            return false;
          }
          avatarMode.current = nextMode;
          enabled.current = nextEnabled;
          if (nextEnabled) reportStatus();
          return nextEnabled;
        } catch (error) {
          failAiAvatarRuntimeTransition(
            activationToken,
            coordinator.snapshot().cleanupRequired,
          );
          throw error;
        }
      })();
      windowReady.current = transition;
      return transition;
    },
    [],
  );

  const forceDisableLostRuntime = useCallback(
    (
      expectedMode: Exclude<AiAvatarEffectiveMode, "off">,
      expectedGeneration?: number,
    ): Promise<boolean> => {
      const controller = runtimeLossController.current;
      if (controller === null) {
        return Promise.resolve(false);
      }
      let lossCoordinator: AiAvatarRuntimeCoordinator<AiAvatarCommitPayload> | null =
        null;
      let lossActivationToken: AiAvatarRuntimeActivationToken | null = null;
      const operation = controller.handle(
        {
          mode: expectedMode,
          ...(expectedGeneration === undefined
            ? {}
            : { generation: expectedGeneration }),
        },
        {
          readActive: () => {
            const mode = avatarMode.current;
            const coordinator = runtimeCoordinator.current;
            const payload = latestPayload.current;
            if (
              !enabled.current ||
              mode === "off" ||
              coordinator === null ||
              payload === null
            ) {
              return null;
            }
            const snapshot = coordinator.snapshot();
            if (snapshot.activeMode !== mode) return null;
            lossCoordinator = coordinator;
            return {
              mode,
              generation: snapshot.latestGeneration,
              payload,
            };
          },
          failClosed: (identity) => {
            lossActivationToken = avatarActivationToken.current;
            if (lossActivationToken !== null) {
              failAiAvatarRuntimeTransition(lossActivationToken, false);
            }
            avatarTransitionGeneration.current += 1;
            controlEpoch.current += 1;
            controlPump.current?.reset(controlEpoch.current);
            pendingReply.current = null;
            if (flushTimer.current !== null) {
              clearTimeout(flushTimer.current);
              flushTimer.current = null;
            }
            if (desktopPetSpeechTimer.current !== null) {
              clearTimeout(desktopPetSpeechTimer.current);
              desktopPetSpeechTimer.current = null;
            }
            if (vrm3dSpeechTimer.current !== null) {
              clearTimeout(vrm3dSpeechTimer.current);
              vrm3dSpeechTimer.current = null;
            }
            if (identity.mode === "vrm3d") {
              void setActiveVrm3dMouth(false).catch(() => undefined);
            }
            enabled.current = false;
            avatarMode.current = "off";
          },
          forceDisable: async (identity) => {
            const coordinator = lossCoordinator;
            if (coordinator === null) {
              return {
                status: "failed" as const,
                cleanupRequired: true,
                error: "ai_avatar.runtime_coordinator_unavailable",
              };
            }
            const result = await coordinator.forceDisable(identity.payload);
            return {
              status: result.status,
              cleanupRequired: coordinator.snapshot().cleanupRequired,
              error:
                result.errors[0] ?? "ai_avatar.runtime_force_disable_failed",
            };
          },
          markCleanupFailed: () => {
            if (lossActivationToken !== null) {
              failAiAvatarRuntimeTransition(lossActivationToken, true);
            }
          },
          persistDisabledIfCurrent: (identity) => {
            try {
              const identityPersonId = identity.payload.personId;
              const saved = loadAiAvatarSettings(identityPersonId);
              if (
                shouldPersistAiAvatarRuntimeLossDisable(
                  saved,
                  identity.payload.settings,
                  readAiAvatarRuntimeActivation(identityPersonId)?.sequence ??
                    -1,
                  lossActivationToken?.sequence ?? -2,
                )
              ) {
                commitAiAvatarAndLive2dSettings(
                  identityPersonId,
                  { ...saved, enabled: false },
                  {
                    ...loadLive2dSettings(identityPersonId),
                    enabled: false,
                  },
                );
              }
            } catch (error) {
              reportStatus(error);
            }
          },
        },
      );
      windowReady.current = operation;
      return operation;
    },
    [],
  );
  hardHungControlHandler.current = () => {
    const mode = avatarMode.current;
    if (mode === "off") return;
    void forceDisableLostRuntime(mode).catch(reportStatus);
  };

  useEffect(() => {
    const handleRuntimeLost = (event: Event) => {
      const detail = (event as CustomEvent<Vrm3dRuntimeLostDetail>).detail;
      if (
        detail === undefined ||
        !Number.isSafeInteger(detail.generation) ||
        detail.generation < 0 ||
        detail.sessionOwner !== `vrm3d:${detail.generation}`
      ) {
        return;
      }
      void forceDisableLostRuntime("vrm3d", detail.generation).catch(
        reportStatus,
      );
    };
    window.addEventListener(VRM3D_RUNTIME_LOST_EVENT, handleRuntimeLost);
    return () =>
      window.removeEventListener(VRM3D_RUNTIME_LOST_EVENT, handleRuntimeLost);
  }, [forceDisableLostRuntime]);

  useEffect(
    () =>
      listenAiAvatarRuntimeLost((detail) => {
        if (detail.mode === "vrm3d") return;
        void forceDisableLostRuntime(detail.mode, detail.generation).catch(
          reportStatus,
        );
      }),
    [forceDisableLostRuntime],
  );

  useEffect(() => {
    const generation = ++nextLive2dHostGeneration;
    const instance = hostInstance.current;
    if (instance === null) return;
    let disposalPromise: Promise<void> | null = null;
    const dispose = (): Promise<void> => {
      if (disposalPromise !== null) return disposalPromise;
      const activationToken = avatarActivationToken.current;
      if (activationToken !== null) {
        failAiAvatarRuntimeTransition(activationToken, false);
      } else {
        deactivateAiAvatarRuntime(personId);
      }
      enabled.current = false;
      const payload =
        latestPayload.current ??
        createAiAvatarCommitPayload(personId, loadAiAvatarSettings(personId));
      const coordinator = runtimeCoordinator.current;
      disposalPromise = (async () => {
        if (coordinator === null) return;
        let disposed = await coordinator.dispose(payload);
        if (disposed.status === "failed") {
          disposed = await coordinator.dispose(payload);
        }
        if (disposed.status === "failed") {
          if (activationToken !== null) {
            failAiAvatarRuntimeTransition(activationToken, true);
          }
          throw new Error(
            disposed.errors[0] ?? "ai_avatar.runtime_dispose_failed",
          );
        }
        releaseAiAvatarRuntimeActivation(
          personId,
          activationToken ?? undefined,
        );
      })();
      return disposalPromise;
    };
    const previousOwner = activeLive2dHostOwner;
    const owner: Live2dHostOwner = Object.freeze({
      instance,
      personId,
      generation,
      dispose,
    });
    activeLive2dHostOwner = owner;
    controlEpoch.current += 1;
    controlPump.current?.reset(controlEpoch.current);
    const ownershipReady = (async () => {
      if (previousOwner !== null && previousOwner.instance !== owner.instance) {
        await previousOwner.dispose();
      }
    })();
    void ownershipReady
      .then(async () => {
        if (activeLive2dHostOwner !== owner) return;
        const initialPayload = createAiAvatarCommitPayload(
          personId,
          loadAiAvatarSettings(personId),
        );
        const ready = await applyAvatarRuntime(initialPayload);
        if (ready && enabled.current) {
          await publishWhenReady(statusControl.current);
        }
      })
      .catch(reportStatus);
    const listenAvatar = (event: Event) => {
      const change = (event as CustomEvent<AiAvatarSettingsEventDetail>).detail;
      if (change.personId !== personId) return;
      void ownershipReady
        .then(() =>
          activeLive2dHostOwner === owner
            ? applyAvatarRuntime(change)
            : Promise.resolve(false),
        )
        .then((ready) => {
          if (ready && enabled.current) {
            return publishWhenReady(statusControl.current);
          }
        })
        .catch(reportStatus);
    };
    window.addEventListener(
      AI_AVATAR_SETTINGS_EVENT,
      listenAvatar as EventListener,
    );
    return () => {
      window.removeEventListener(
        AI_AVATAR_SETTINGS_EVENT,
        listenAvatar as EventListener,
      );
      controlEpoch.current += 1;
      controlPump.current?.reset(controlEpoch.current);
      avatarTransitionGeneration.current += 1;
      enabled.current = false;
      void (async () => {
        // Yield once so a React StrictMode effect remount can claim a newer
        // generation instead of briefly closing its replacement window.
        await Promise.resolve();
        const currentOwner = activeLive2dHostOwner;
        if (
          currentOwner?.instance === owner.instance &&
          currentOwner.generation !== generation
        ) {
          if (currentOwner.personId !== owner.personId) {
            deactivateAiAvatarRuntime(owner.personId);
            releaseAiAvatarRuntimeActivation(owner.personId);
          }
          return;
        }
        if (activeLive2dHostOwner === owner) activeLive2dHostOwner = null;
        await dispose();
      })().catch(reportStatus);
    };
  }, [applyAvatarRuntime, personId, publishWhenReady]);

  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    const disableAvatar = (
      identity: Parameters<typeof isCurrentAiAvatarWindowClose>[0],
      explicitRequest: boolean,
    ) => {
      try {
        const snapshot = runtimeCoordinator.current?.snapshot() ?? null;
        const activeMode = avatarMode.current;
        if (
          !enabled.current ||
          activeMode === "off" ||
          !isCurrentAiAvatarWindowClose(
            identity,
            snapshot === null
              ? null
              : {
                  mode: activeMode,
                  generation: snapshot.latestGeneration,
                },
            explicitRequest,
          )
        ) {
          return;
        }
        const settings = loadLive2dSettings(personId);
        const avatar = loadAiAvatarSettings(personId);
        if (!avatar.enabled) {
          return;
        }
        commitAiAvatarAndLive2dSettings(
          personId,
          { ...avatar, enabled: false },
          { ...settings, enabled: false },
        );
      } catch (error) {
        reportStatus(error);
      }
    };
    for (const [listenClose, explicitRequest] of [
      [listenAiAvatarWindowCloseRequest, true],
      [listenLive2dClosedIdentity, false],
    ] as const) {
      void listenClose((identity) => disableAvatar(identity, explicitRequest))
        .then((remove) => {
          if (disposed) remove();
          else unlisteners.push(remove);
        })
        .catch(reportStatus);
    }
    return () => {
      disposed = true;
      for (const remove of unlisteners) remove();
    };
  }, [personId]);

  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    void listenLive2dSettingsUpdateRequest((settings) => {
      publishLive2dSettingsDraft(personId, settings);
    })
      .then((remove) => {
        if (disposed) remove();
        else unlisteners.push(remove);
      })
      .catch(reportStatus);
    void listenLive2dBubbleLayoutDraft(({ reply, status }) => {
      void publishLive2dBubbleLayoutDraftAndRestore(
        personId,
        { reply, status },
        loadAiAvatarSettings(personId),
        loadLive2dSettings(personId),
        () => {
          const payload = latestPayload.current;
          const coordinator = runtimeCoordinator.current;
          if (payload === null || coordinator === null || !enabled.current) {
            return Promise.resolve();
          }
          const restore = coordinator
            .apply(runtimeRequest(payload))
            .then((result) => {
              if (result.status === "failed") {
                throw new Error(
                  result.errors[0] ?? "ai_avatar.bubble_restore_failed",
                );
              }
              return result.status === "applied";
            });
          windowReady.current = restore;
          return restore;
        },
      ).catch(reportStatus);
    })
      .then((remove) => {
        if (disposed) remove();
        else unlisteners.push(remove);
      })
      .catch(reportStatus);
    return () => {
      disposed = true;
      for (const remove of unlisteners) remove();
    };
  }, [personId]);

  useEffect(() => {
    let disposed = false;
    let unlisten: () => void = () => undefined;
    void listenLive2dOverlayStatus((status) => {
      if (status.status === "ready") reportStatus();
      else
        reportStatus(new Error(status.message ?? "live2d.model_load_failed"));
    })
      .then((remove) => {
        if (disposed) remove();
        else unlisten = remove;
      })
      .catch(reportStatus);
    return () => {
      disposed = true;
      unlisten();
    };
  }, []);

  useEffect(() => {
    const previous = previousReply.current;
    const changed = reply !== previous;
    previousReply.current = reply;
    const belongsToCurrentRun = isLive2dReplyFromCurrentRun(
      replyRequestId,
      activity?.activeRequestId ?? null,
      previousRequestId.current,
    );
    if (
      changed &&
      belongsToCurrentRun &&
      enabled.current &&
      reply.trim() !== ""
    ) {
      const animate = !isLive2dReplyContinuation(previous, reply);
      if (animate) {
        replyCueRequestId.current = replyRequestId;
        statusControl.current = {
          kind: "status",
          phase: null,
          text: null,
        };
      }
      pendingReply.current = {
        text: reply,
        animate: animate || pendingReply.current?.animate === true,
      };
      if (flushTimer.current === null) {
        const flush = () => {
          flushTimer.current = null;
          const pending = pendingReply.current;
          pendingReply.current = null;
          if (pending !== null && enabled.current) {
            void (async () => {
              if (pending.animate) {
                await publishWhenReady({
                  kind: "status",
                  phase: null,
                  text: null,
                }).catch(reportStatus);
              }
              await publishWhenReady({ kind: "reply", ...pending });
            })().catch(reportStatus);
          }
        };
        if (animate) flush();
        else
          flushTimer.current = window.setTimeout(flush, LIVE2D_REPLY_FLUSH_MS);
      }
    }
  }, [activity?.activeRequestId, publishWhenReady, reply, replyRequestId]);

  useEffect(() => {
    const requestId = activity?.activeRequestId ?? null;
    if (
      replyCueRequestId.current !== null &&
      replyCueRequestId.current !== requestId
    ) {
      replyCueRequestId.current = null;
    }
    previousRequestId.current = requestId;
    const replyOwnsCue = live2dReplyOwnsActivityCue(
      replyCueRequestId.current,
      requestId,
    );
    statusControl.current = {
      kind: "status",
      phase: replyOwnsCue ? null : (activityStatus?.phase ?? null),
      text: replyOwnsCue ? null : (activityStatus?.text ?? null),
    };
    if (!enabled.current || replyOwnsCue) return;
    void publishWhenReady(statusControl.current).catch(reportStatus);
  }, [
    activity?.activeRequestId,
    activityStatus?.phase,
    activityStatus?.text,
    publishWhenReady,
  ]);

  useEffect(
    () => () => {
      if (flushTimer.current !== null) clearTimeout(flushTimer.current);
      if (desktopPetSpeechTimer.current !== null) {
        clearTimeout(desktopPetSpeechTimer.current);
      }
      if (vrm3dSpeechTimer.current !== null) {
        clearTimeout(vrm3dSpeechTimer.current);
      }
      void setActiveVrm3dMouth(false).catch(reportStatus);
    },
    [],
  );

  return null;
}
