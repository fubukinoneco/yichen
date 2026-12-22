import type { WorkspacePixelRoomMapBinding } from "../../../../.tmp/yichen-contracts/WorkspacePixelRoomMapBinding.js";
import type { ServerPixelRoomRuntimePorts } from "./server-pixel-room-runtime-port.js";
import { remoteConnectionFailed } from "./remote-capability-runtime.js";
import { createServerWorldRuntime } from "./server-pixel-room-world-runtime.js";
import { SessionPixelRoomViews, type PixelViewAccess, type PixelViewLease } from "./session-pixel-room-views.js";

type Selection = Readonly<{ workspaceId: string; binding: WorkspacePixelRoomMapBinding | null }>;

export class ServerPixelRoomViews {
  readonly #views: SessionPixelRoomViews<Selection>;
  #opening = 0;
  #selectedAt = 0;
  #selectedScope: string | null = null;

  constructor(readonly ports: ServerPixelRoomRuntimePorts) {
    this.#views = new SessionPixelRoomViews(
      (selection, access) => createServerWorldRuntime(selection.workspaceId, ports, selection.binding, access),
      (selection) => this.#scope(selection),
      async (selection, signal) => {
        const current = await this.#capture(selection.workspaceId, signal);
        if (selection.binding === null || this.#scope(current) !== this.#scope(selection))
          throw new Error("remote.request_context_changed");
      },
      remoteConnectionFailed,
    );
  }

  async open(workspaceId: string, viewId: string, signal: AbortSignal, access: PixelViewAccess = "edit"): Promise<PixelViewLease> {
    const opening = ++this.#opening;
    const selection = await this.#capture(workspaceId, signal);
    const scope = this.#scope(selection);
    if (opening < this.#selectedAt && scope !== this.#selectedScope) throw new Error("remote.request_context_changed");
    if (opening >= this.#selectedAt) {
      this.#selectedAt = opening;
      this.#selectedScope = scope;
      this.#views.select([selection]);
    }
    return this.#views.open(selection, viewId, signal, access);
  }

  async #capture(workspaceId: string, signal: AbortSignal): Promise<Selection> {
    const binding = await this.ports.boundMaps?.capture(workspaceId, signal) ?? null;
    signal.throwIfAborted();
    return { workspaceId, binding: binding === null ? null : structuredClone(binding) };
  }

  #scope(selection: Selection): string {
    return JSON.stringify([this.ports.runtimeKey, selection.workspaceId, selection.binding]);
  }

  dispose(): void { this.#selectedAt = ++this.#opening; this.#selectedScope = null; this.#views.dispose(); }
}

// The authenticated runtime owns this bounded, memory-only cache, not the room window.
const views = new WeakMap<ServerPixelRoomRuntimePorts, ServerPixelRoomViews>();
export function serverPixelRoomViews(ports: ServerPixelRoomRuntimePorts): ServerPixelRoomViews {
  let current = views.get(ports);
  if (current === undefined) { current = new ServerPixelRoomViews(ports); views.set(ports, current); }
  return current;
}
