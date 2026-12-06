export type AiAvatarSurfaceRenderIdentity = Readonly<{
  sessionOwner: string;
  generation: number;
}>;

export type AiAvatarSurfaceRenderStatus = AiAvatarSurfaceRenderIdentity &
  Readonly<{
    status: "ready" | "failed";
    message?: string;
  }>;

type PendingSurface = Readonly<{
  promise: Promise<void>;
  resolve: () => void;
  reject: (reason: Error) => void;
}>;

const MAX_PENDING_SURFACES = 8;

function identityKey(identity: AiAvatarSurfaceRenderIdentity): string {
  return `${identity.sessionOwner}\u0000${identity.generation}`;
}

export class AiAvatarSurfaceReadyGate {
  readonly #pending = new Map<string, PendingSurface>();

  wait(identity: AiAvatarSurfaceRenderIdentity): Promise<void> {
    const key = identityKey(identity);
    this.cancel(identity, "ai_avatar.surface_render_superseded");
    let resolve: () => void = () => undefined;
    let reject: (reason: Error) => void = () => undefined;
    const promise = new Promise<void>((accept, fail) => {
      resolve = accept;
      reject = fail;
    });
    // Cancellation can happen before an adapter reaches its await (for
    // example, a native apply fails synchronously). Keep that path handled
    // while still returning the original rejecting promise to the caller.
    void promise.catch(() => undefined);
    if (this.#pending.size >= MAX_PENDING_SURFACES) {
      const oldestKey = this.#pending.keys().next().value;
      if (typeof oldestKey === "string") {
        const oldest = this.#pending.get(oldestKey);
        this.#pending.delete(oldestKey);
        oldest?.reject(new Error("ai_avatar.surface_render_capacity_reached"));
      }
    }
    this.#pending.set(key, { promise, resolve, reject });
    return promise;
  }

  accept(status: AiAvatarSurfaceRenderStatus): boolean {
    const key = identityKey(status);
    const pending = this.#pending.get(key);
    if (pending === undefined) return false;
    this.#pending.delete(key);
    if (status.status === "ready") pending.resolve();
    else
      pending.reject(
        new Error(status.message ?? "ai_avatar.surface_render_failed"),
      );
    return true;
  }

  cancel(
    identity: AiAvatarSurfaceRenderIdentity,
    message = "ai_avatar.surface_render_cancelled",
  ): void {
    const key = identityKey(identity);
    const pending = this.#pending.get(key);
    if (pending === undefined) return;
    this.#pending.delete(key);
    pending.reject(new Error(message));
  }

  rejectAll(message = "ai_avatar.surface_window_closed"): void {
    const pending = [...this.#pending.values()];
    this.#pending.clear();
    for (const waiter of pending) waiter.reject(new Error(message));
  }

  pendingCount(): number {
    return this.#pending.size;
  }
}
