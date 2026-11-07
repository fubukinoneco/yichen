import type { AiAvatarEffectiveMode, AiAvatarSettings } from "./contracts.js";
import { aiAvatarRuntimeControlRevision } from "./runtime-activation.js";

type RendererMode = Exclude<AiAvatarEffectiveMode, "off">;

export type AiAvatarRuntimeLossRequest = Readonly<{
  mode: RendererMode;
  generation?: number;
}>;

export type AiAvatarRuntimeLossIdentity<TPayload> = Readonly<{
  mode: RendererMode;
  generation: number;
  payload: TPayload;
}>;

export type AiAvatarRuntimeLossCleanupResult = Readonly<{
  status: "applied" | "superseded" | "failed";
  cleanupRequired: boolean;
  error: string | null;
}>;

export type AiAvatarRuntimeLossPorts<TPayload> = Readonly<{
  readActive: () => AiAvatarRuntimeLossIdentity<TPayload> | null;
  failClosed: (identity: AiAvatarRuntimeLossIdentity<TPayload>) => void;
  forceDisable: (
    identity: AiAvatarRuntimeLossIdentity<TPayload>,
  ) => Promise<AiAvatarRuntimeLossCleanupResult>;
  markCleanupFailed: (identity: AiAvatarRuntimeLossIdentity<TPayload>) => void;
  persistDisabledIfCurrent: (
    identity: AiAvatarRuntimeLossIdentity<TPayload>,
  ) => void | Promise<void>;
}>;

export function shouldPersistAiAvatarRuntimeLossDisable(
  current: AiAvatarSettings,
  lost: AiAvatarSettings,
  currentActivationSequence: number,
  lostActivationSequence: number,
): boolean {
  return (
    current.enabled &&
    currentActivationSequence === lostActivationSequence &&
    aiAvatarRuntimeControlRevision(current) ===
      aiAvatarRuntimeControlRevision(lost)
  );
}

/**
 * Script-only fail-closed routing for renderer health loss. The controller
 * owns no renderer state; it only verifies one exact identity, immediately
 * closes the control gate, and deduplicates the bounded cleanup operation.
 */
export class AiAvatarRuntimeLossController {
  #inFlight: Promise<boolean> | null = null;

  handle<TPayload>(
    request: AiAvatarRuntimeLossRequest,
    ports: AiAvatarRuntimeLossPorts<TPayload>,
  ): Promise<boolean> {
    if (this.#inFlight !== null) return this.#inFlight;
    const identity = ports.readActive();
    if (
      identity === null ||
      identity.mode !== request.mode ||
      (request.generation !== undefined &&
        identity.generation !== request.generation)
    ) {
      return Promise.resolve(false);
    }

    let operation: Promise<boolean>;
    let startOperation: () => void = () => undefined;
    let rejectStart: (error: unknown) => void = () => undefined;
    const startGate = new Promise<void>((resolve, reject) => {
      startOperation = resolve;
      rejectStart = reject;
    });
    operation = startGate
      .then(async () => {
        let cleanup: AiAvatarRuntimeLossCleanupResult;
        try {
          cleanup = await ports.forceDisable(identity);
        } catch (error) {
          cleanup = {
            status: "failed",
            cleanupRequired: true,
            error:
              error instanceof Error && error.message !== ""
                ? error.message
                : "ai_avatar.runtime_force_disable_failed",
          };
        }
        if (cleanup.status === "failed") {
          ports.markCleanupFailed(identity);
        }
        await ports.persistDisabledIfCurrent(identity);
        if (cleanup.status === "failed") {
          throw new Error(
            cleanup.error ?? "ai_avatar.runtime_force_disable_failed",
          );
        }
        return cleanup.status === "applied";
      })
      .finally(() => {
        if (this.#inFlight === operation) this.#inFlight = null;
      });
    this.#inFlight = operation;
    try {
      ports.failClosed(identity);
      startOperation();
    } catch (error) {
      rejectStart(error);
    }
    return operation;
  }
}
