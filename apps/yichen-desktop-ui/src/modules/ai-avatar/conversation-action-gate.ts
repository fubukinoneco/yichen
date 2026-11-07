import type { BeichenConversationUpdate } from "../../../../../.tmp/yichen-contracts/index.js";
import type {
  AiAvatarActionExecutors,
  AiAvatarCommittedSettingsReader,
} from "./prompt-contract.js";
import { dispatchAiAvatarActionCommand } from "./prompt-contract.js";

export const AI_AVATAR_ACTION_UPDATE_CODE = "ai_avatar.action" as const;

const MAX_ACTION_LENGTH = 512;
const MAX_TRACKED_REQUESTS = 32;
const MAX_INFLIGHT_DISPATCHES = 2;
const ACTION_DISPATCH_TIMEOUT_MS = 2_500;

type RequestState = {
  dispatched: boolean;
  lastSidecarSequence: number | null;
  terminal: boolean;
};

export function isAiAvatarActionUpdate(
  update: BeichenConversationUpdate,
): boolean {
  return (
    update.kind === "status" && update.code === AI_AVATAR_ACTION_UPDATE_CODE
  );
}

export type AiAvatarConversationUpdateRoute = Readonly<{
  acceptByActionGate: boolean;
  hideFromConversationUi: boolean;
  clearActiveRequest: boolean;
}>;

export function routeAiAvatarConversationUpdate(
  update: BeichenConversationUpdate,
  activeRequestId: string | null,
): AiAvatarConversationUpdateRoute {
  const matchesActiveRequest =
    activeRequestId !== null && update.request_id === activeRequestId;
  return {
    acceptByActionGate: matchesActiveRequest,
    hideFromConversationUi: isAiAvatarActionUpdate(update),
    clearActiveRequest:
      matchesActiveRequest &&
      (update.kind === "completed" ||
        update.kind === "failed" ||
        update.kind === "cancelled"),
  };
}

/**
 * Consumes only the sidecar's structured action event. Text deltas have already
 * been filtered at the Beichen output boundary and are never parsed here.
 */
export class AiAvatarConversationActionGate {
  private readonly requests = new Map<string, RequestState>();
  private readonly inflightDispatches = new Set<Promise<boolean>>();
  private generation = 0;

  constructor(
    private readonly readCommittedSettings: AiAvatarCommittedSettingsReader,
    private readonly executors: AiAvatarActionExecutors,
    private readonly dispatchTimeoutMs = ACTION_DISPATCH_TIMEOUT_MS,
  ) {}

  accept(update: BeichenConversationUpdate): Promise<boolean> {
    const generation = this.generation;
    return Promise.resolve()
      .then(() =>
        generation === this.generation ? this.consume(update) : false,
      )
      .catch(() => false);
  }

  reset(): void {
    this.generation += 1;
    this.requests.clear();
  }

  private async consume(update: BeichenConversationUpdate): Promise<boolean> {
    if (
      typeof update.request_id !== "string" ||
      update.request_id.length === 0 ||
      update.request_id.length > 256
    ) {
      return false;
    }

    let state = this.requests.get(update.request_id);
    if (state === undefined) {
      state = {
        dispatched: false,
        lastSidecarSequence: null,
        terminal: false,
      };
      this.requests.set(update.request_id, state);
      this.trimRequestStates();
    }

    if (state.terminal) return false;
    if (!this.acceptSequence(state, update.sidecar_sequence)) return false;
    if (
      update.kind === "completed" ||
      update.kind === "failed" ||
      update.kind === "cancelled"
    ) {
      state.terminal = true;
      return false;
    }
    if (update.kind === "started") return false;
    if (!isAiAvatarActionUpdate(update) || state.dispatched) return false;
    if (
      typeof update.text !== "string" ||
      update.text.length === 0 ||
      update.text.length > MAX_ACTION_LENGTH ||
      update.attachment !== null ||
      update.progress !== null
    ) {
      return false;
    }

    // Reserve the request's only action slot before invoking renderer code.
    // Failed or timed-out executors must not make replaying another command valid.
    state.dispatched = true;
    if (this.inflightDispatches.size >= MAX_INFLIGHT_DISPATCHES) return false;
    try {
      const operation = dispatchAiAvatarActionCommand(
        update.text,
        this.readCommittedSettings,
        this.executors,
      );
      this.inflightDispatches.add(operation);
      void operation.then(
        () => this.inflightDispatches.delete(operation),
        () => this.inflightDispatches.delete(operation),
      );
      return await this.withDispatchTimeout(operation);
    } catch {
      return false;
    }
  }

  private async withDispatchTimeout(
    operation: Promise<boolean>,
  ): Promise<boolean> {
    let timeout: ReturnType<typeof setTimeout> | undefined;
    try {
      return await Promise.race([
        operation,
        new Promise<false>((resolve) => {
          timeout = setTimeout(
            () => resolve(false),
            Math.max(1, this.dispatchTimeoutMs),
          );
        }),
      ]);
    } finally {
      if (timeout !== undefined) clearTimeout(timeout);
    }
  }

  private acceptSequence(
    state: RequestState,
    sequence: number | null,
  ): boolean {
    if (sequence === null) return true;
    if (
      !Number.isSafeInteger(sequence) ||
      sequence < 0 ||
      (state.lastSidecarSequence !== null &&
        sequence <= state.lastSidecarSequence)
    ) {
      return false;
    }
    state.lastSidecarSequence = sequence;
    return true;
  }

  private trimRequestStates(): void {
    while (this.requests.size > MAX_TRACKED_REQUESTS) {
      const oldest = this.requests.keys().next().value as string | undefined;
      if (oldest === undefined) return;
      this.requests.delete(oldest);
    }
  }
}
