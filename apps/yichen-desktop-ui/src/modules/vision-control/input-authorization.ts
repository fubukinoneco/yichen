import {
  beichenRuntime,
  type VisionInputScope,
  type VisionSessionResult,
} from "../../platform/beichen-runtime.js";

type VisionInputStatus = Readonly<{
  session: VisionSessionResult | null;
  pending: boolean;
  uncertain: boolean;
}>;

const emptyStatus: VisionInputStatus = {
  session: null,
  pending: false,
  uncertain: false,
};
let currentStatus = emptyStatus;
let revision = 0;
const listeners = new Set<() => void>();

function publishStatus(status: VisionInputStatus): void {
  if (currentStatus === status) return;
  currentStatus = status;
  for (const listener of listeners) listener();
}

export function subscribeVisionInputStatus(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function readVisionInputStatus(): VisionInputStatus {
  return currentStatus;
}

export function readInitialVisionInputStatus(): VisionInputStatus {
  return emptyStatus;
}

export function visionInputStatusRevision(): number {
  return revision;
}

export function clearVisionInputStatus(): void {
  revision += 1;
  publishStatus(emptyStatus);
}

export function acceptVisionInputStatus(
  readRevision: number,
  session: VisionSessionResult | null,
): void {
  if (readRevision !== revision || currentStatus.pending) return;
  publishStatus({
    session: session ?? currentStatus.session,
    pending: false,
    uncertain: session === null,
  });
}

export function visionInputScope(
  session: VisionSessionResult | null,
): VisionInputScope | null {
  if (
    session?.enabled !== true ||
    session.mode_name !== "vision_only" ||
    typeof session.observation_id !== "string" ||
    session.observation_id.length === 0 ||
    (session.target_kind !== "display" && session.target_kind !== "window") ||
    typeof session.target_id !== "string" ||
    session.target_id.length === 0 ||
    typeof session.input_grant_supported !== "boolean" ||
    typeof session.input_supported !== "boolean" ||
    typeof session.input_authorized !== "boolean" ||
    typeof session.input_active !== "boolean"
  )
    return null;
  return {
    observation_id: session.observation_id,
    target_kind: session.target_kind,
    target_id: session.target_id,
  };
}

function sessionHasScope(
  session: VisionSessionResult | null,
  scope: VisionInputScope,
): boolean {
  const current = visionInputScope(session);
  return (
    current !== null &&
    current.observation_id === scope.observation_id &&
    current.target_kind === scope.target_kind &&
    current.target_id === scope.target_id
  );
}

export async function updateVisionInputAuthorization(
  scope: VisionInputScope,
  enabled: boolean,
): Promise<"confirmed" | "unchanged" | "superseded" | "uncertain"> {
  const before = currentStatus;
  if (
    before.pending ||
    !sessionHasScope(before.session, scope) ||
    (enabled &&
      (before.uncertain || before.session?.input_grant_supported !== true))
  )
    return "superseded";

  const requestRevision = ++revision;
  publishStatus({ ...before, pending: true });
  let result: VisionSessionResult | null;
  try {
    result = await beichenRuntime.setVisionInputAuthorized(scope, enabled);
  } catch {
    result = null;
  }
  if (revision !== requestRevision) return "superseded";
  if (!sessionHasScope(result, scope) || result?.input_authorized !== enabled) {
    result = await beichenRuntime.readVisionSession().catch(() => null);
  }
  if (revision !== requestRevision) return "superseded";
  revision += 1;
  publishStatus({
    session: result ?? before.session,
    pending: false,
    uncertain: result === null,
  });
  if (result === null) return "uncertain";
  if (!sessionHasScope(result, scope)) return "superseded";
  return result.input_authorized === enabled ? "confirmed" : "unchanged";
}
