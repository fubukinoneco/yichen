import type { WorldRoomSession } from "./world-session.js";

/** A close guard must never wait for a network save inside the host's queue. */
export class RoomCloseConfirmation {
  #pending: {
    promise: Promise<boolean>;
    resolve: (confirmed: boolean) => void;
  } | null = null;
  #disposed = false;

  constructor(
    private readonly session: WorldRoomSession,
    private readonly onChange: (shown: boolean) => void,
  ) {}

  request(hasUnsavedWork: boolean): Promise<boolean> {
    if (this.#disposed || this.session.disposed) return Promise.resolve(false);
    if (this.#pending) return this.#pending.promise;
    if (!hasUnsavedWork) return Promise.resolve(true);
    let resolve!: (confirmed: boolean) => void;
    const promise = new Promise<boolean>((settle) => {
      resolve = settle;
    });
    this.#pending = { promise, resolve };
    this.onChange(true);
    return promise;
  }

  respond(discard: boolean): void {
    const pending = this.#pending;
    if (!pending) return;
    this.#pending = null;
    if (discard) {
      this.session.cancelTimer("save-changed-draft");
      this.session.cancelRequest("save-world");
    }
    this.onChange(false);
    pending.resolve(discard);
  }

  dispose(): void {
    this.#disposed = true;
    this.respond(false);
  }
}
