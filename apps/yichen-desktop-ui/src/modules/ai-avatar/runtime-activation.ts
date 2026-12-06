import type {
  AiAvatarCommitPayload,
  AiAvatarEffectiveMode,
  AiAvatarSettings,
} from "./contracts.js";
import { resolveAiAvatarRuntimeSelection } from "./mode-capabilities.js";

export type AiAvatarRuntimeActivationPhase =
  | "inactive"
  | "transitioning"
  | "active"
  | "cleanup_failed";

export type AiAvatarRuntimeActivationSnapshot = Readonly<{
  personId: string;
  sequence: number;
  phase: AiAvatarRuntimeActivationPhase;
  effectiveMode: AiAvatarEffectiveMode;
  controlRevision: string | null;
}>;

export type AiAvatarRuntimeActivationToken = Readonly<{
  personId: string;
  sequence: number;
  controlRevision: string;
}>;

type AiAvatarControlSettings = Pick<
  AiAvatarSettings,
  "enabled" | "selectedMode" | "modeSettings"
>;

let nextActivationSequence = 0;
const activationByPerson = new Map<string, AiAvatarRuntimeActivationSnapshot>();
const activationListeners = new Set<(personId: string) => void>();

export function subscribeAiAvatarRuntimeActivation(
  listener: (personId: string) => void,
): () => void {
  activationListeners.add(listener);
  return () => {
    activationListeners.delete(listener);
  };
}

function notifyActivationChanged(personId: string): void {
  for (const listener of [...activationListeners]) {
    try {
      listener(personId);
    } catch {
      // Observers must not interrupt renderer ownership or cleanup.
    }
  }
}

export function aiAvatarRuntimeControlRevision(
  settings: AiAvatarControlSettings,
): string {
  const selectedSettings = settings.modeSettings[settings.selectedMode];
  return JSON.stringify({
    enabled: settings.enabled === true,
    selectedMode: settings.selectedMode,
    selectedSettings,
  });
}

export function beginAiAvatarRuntimeTransition(
  payload: AiAvatarCommitPayload,
): AiAvatarRuntimeActivationToken {
  const token = Object.freeze({
    personId: payload.personId,
    sequence: ++nextActivationSequence,
    controlRevision: aiAvatarRuntimeControlRevision(payload.settings),
  });
  activationByPerson.set(
    payload.personId,
    Object.freeze({
      personId: payload.personId,
      sequence: token.sequence,
      phase: "transitioning",
      effectiveMode: "off",
      controlRevision: null,
    }),
  );
  notifyActivationChanged(payload.personId);
  return token;
}

export function completeAiAvatarRuntimeTransition(
  token: AiAvatarRuntimeActivationToken,
  payload: AiAvatarCommitPayload,
): boolean {
  const current = activationByPerson.get(token.personId);
  const controlRevision = aiAvatarRuntimeControlRevision(payload.settings);
  if (
    current?.sequence !== token.sequence ||
    token.personId !== payload.personId ||
    token.controlRevision !== controlRevision
  ) {
    return false;
  }
  const effectiveMode = resolveAiAvatarRuntimeSelection(
    payload.settings,
  ).effectiveMode;
  activationByPerson.set(
    token.personId,
    Object.freeze({
      personId: token.personId,
      sequence: token.sequence,
      phase: effectiveMode === "off" ? "inactive" : "active",
      effectiveMode,
      controlRevision: effectiveMode === "off" ? null : controlRevision,
    }),
  );
  notifyActivationChanged(token.personId);
  return true;
}

export function failAiAvatarRuntimeTransition(
  token: AiAvatarRuntimeActivationToken,
  cleanupFailed: boolean,
): boolean {
  const current = activationByPerson.get(token.personId);
  if (current?.sequence !== token.sequence) return false;
  activationByPerson.set(
    token.personId,
    Object.freeze({
      personId: token.personId,
      sequence: token.sequence,
      phase: cleanupFailed ? "cleanup_failed" : "inactive",
      effectiveMode: "off",
      controlRevision: null,
    }),
  );
  notifyActivationChanged(token.personId);
  return true;
}

export function deactivateAiAvatarRuntime(
  personId: string,
): AiAvatarRuntimeActivationSnapshot {
  const snapshot = Object.freeze({
    personId,
    sequence: ++nextActivationSequence,
    phase: "inactive" as const,
    effectiveMode: "off" as const,
    controlRevision: null,
  });
  activationByPerson.set(personId, snapshot);
  notifyActivationChanged(personId);
  return snapshot;
}

export function readAiAvatarRuntimeActivation(
  personId: string,
): AiAvatarRuntimeActivationSnapshot | null {
  return activationByPerson.get(personId) ?? null;
}

export function releaseAiAvatarRuntimeActivation(
  personId: string,
  token?: AiAvatarRuntimeActivationToken,
): boolean {
  const current = activationByPerson.get(personId);
  if (
    current === undefined ||
    (token !== undefined && current.sequence !== token.sequence)
  ) {
    return false;
  }
  activationByPerson.delete(personId);
  notifyActivationChanged(personId);
  return true;
}

/**
 * Projects committed settings through the renderer's real session state.
 * Missing, transitioning, stale, failed, or mismatched sessions are always off.
 */
export function gateAiAvatarSettingsByRuntime<
  T extends AiAvatarControlSettings,
>(personId: string, settings: T): T {
  const snapshot = readAiAvatarRuntimeActivation(personId);
  const selection = resolveAiAvatarRuntimeSelection(settings);
  const ready =
    snapshot?.phase === "active" &&
    snapshot.effectiveMode === selection.effectiveMode &&
    snapshot.controlRevision === aiAvatarRuntimeControlRevision(settings);
  return ready ? settings : Object.freeze({ ...settings, enabled: false });
}
