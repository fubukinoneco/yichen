export const AI_AVATAR_RUNTIME_LOST_EVENT = "yichen:ai-avatar-runtime-lost";

export type AiAvatarRuntimeRendererMode = "live2d" | "desktop_pet" | "vrm3d";

export type AiAvatarRuntimeLostDetail = Readonly<{
  mode: AiAvatarRuntimeRendererMode;
  sessionOwner: string;
  generation: number;
  reason: string;
}>;

type RuntimeLostEventTarget = Pick<
  Window,
  "addEventListener" | "removeEventListener" | "dispatchEvent"
>;

function runtimeLostEventTarget(): RuntimeLostEventTarget | null {
  return typeof window === "undefined" ? null : window;
}

export function normalizeAiAvatarRuntimeLostDetail(
  value: unknown,
): AiAvatarRuntimeLostDetail | null {
  if (value === null || typeof value !== "object") return null;
  const candidate = value as Partial<AiAvatarRuntimeLostDetail>;
  if (
    !["live2d", "desktop_pet", "vrm3d"].includes(candidate.mode ?? "") ||
    typeof candidate.sessionOwner !== "string" ||
    candidate.sessionOwner.length === 0 ||
    candidate.sessionOwner.length > 160 ||
    !Number.isSafeInteger(candidate.generation) ||
    (candidate.generation ?? 0) <= 0 ||
    typeof candidate.reason !== "string" ||
    candidate.reason.length === 0 ||
    candidate.reason.length > 256
  ) {
    return null;
  }
  return Object.freeze({
    mode: candidate.mode as AiAvatarRuntimeRendererMode,
    sessionOwner: candidate.sessionOwner,
    generation: candidate.generation as number,
    reason: candidate.reason,
  });
}

export function reportAiAvatarRuntimeLost(
  detail: AiAvatarRuntimeLostDetail,
): boolean {
  const normalized = normalizeAiAvatarRuntimeLostDetail(detail);
  const target = runtimeLostEventTarget();
  if (normalized === null || target === null) return false;
  return target.dispatchEvent(
    new CustomEvent<AiAvatarRuntimeLostDetail>(AI_AVATAR_RUNTIME_LOST_EVENT, {
      detail: normalized,
    }),
  );
}

export function listenAiAvatarRuntimeLost(
  handler: (detail: AiAvatarRuntimeLostDetail) => void,
): () => void {
  const target = runtimeLostEventTarget();
  if (target === null) return () => undefined;
  const listener = (event: Event) => {
    const detail = normalizeAiAvatarRuntimeLostDetail(
      (event as CustomEvent<unknown>).detail,
    );
    if (detail !== null) handler(detail);
  };
  target.addEventListener(AI_AVATAR_RUNTIME_LOST_EVENT, listener);
  return () =>
    target.removeEventListener(AI_AVATAR_RUNTIME_LOST_EVENT, listener);
}

export function isActiveAiAvatarRuntimeLostDetail(
  detail: AiAvatarRuntimeLostDetail,
  active: Readonly<{
    mode: AiAvatarRuntimeRendererMode;
    sessionOwner: string;
    generation: number;
  }> | null,
  listenerWanted: boolean,
): boolean {
  return (
    listenerWanted &&
    active !== null &&
    detail.mode === active.mode &&
    detail.sessionOwner === active.sessionOwner &&
    detail.generation === active.generation
  );
}

export function isCurrentAiAvatarWindowClose(
  identity: Readonly<{ sessionOwner: string; generation: number }> | null,
  active: Readonly<{
    mode: AiAvatarRuntimeRendererMode;
    generation: number;
  }> | null,
  explicitRequest: boolean,
): boolean {
  if (
    identity === null ||
    active === null ||
    identity.sessionOwner.length === 0 ||
    identity.generation !== active.generation
  ) {
    return false;
  }
  return explicitRequest
    ? active.mode === "live2d" || active.mode === "desktop_pet"
    : active.mode === "live2d";
}
